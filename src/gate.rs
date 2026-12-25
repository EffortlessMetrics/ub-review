//! Gate verdict surface: the `gate_outcome.json` writer-side contract and
//! its enforcement. `build_gate_outcome` derives the deterministic verdict
//! (model output never feeds it); `cmd_gate_check` is the single source of
//! truth that turns a recorded non-`pass` conclusion into a non-zero exit.
//! Extracted from main.rs as pure code motion (cleanup train PR 2); spec
//! 0003 owns the field contract and the verifier audits the artifact.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::artifacts::{GATE_OUTCOME_SCHEMA, PROOF_RECEIPT_SCHEMA};
use crate::cli::GateCheckArgs;
use crate::config::Config;
use crate::gate_truth::{
    GateModelCoverage, GateSensorCoverage, GateTruthInput, build_gate_truth,
    gate_reason_kind_is_evidence_unavailable,
};
use crate::{
    ModelEvidenceIssue, Plan, ProofReceipt, ProofRequest, ReviewTerminalState, RevisionRef,
    RunArgs, RunCompletion, RunMode, SensorEvidenceIssue, SensorPlan, ToolGateOutcomeEntry,
    proof_command_status, proof_receipt_has_contradictory_completion, sensor_issue_is_required,
};

/// Minimal read view of `review/gate_outcome.json` for enforcement. The full
/// `GateOutcome` struct is write-only; enforcement needs only the conclusion
/// and the blocking reason ids.
#[derive(Debug, Deserialize)]
pub(crate) struct GateCheckOutcome {
    #[serde(default)]
    pub(crate) schema: Option<String>,
    #[serde(default)]
    pub(crate) conclusion: Option<String>,
    #[serde(default)]
    pub(crate) reasons: Vec<GateCheckReason>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GateCheckReason {
    #[serde(default)]
    pub(crate) id: String,
    /// What actually failed. The writer always emits this; enforcement used to
    /// discard it, so a failing check printed a bare sensor name and the
    /// operator had to open the artifact to learn anything.
    #[serde(default)]
    pub(crate) detail: String,
    /// Operator action, present for operational failures.
    #[serde(default)]
    pub(crate) next_action: Option<String>,
    #[serde(default)]
    pub(crate) receipt: String,
}

/// Collapse a gate-artifact string into a single safe log line.
///
/// GitHub Actions parses any line beginning with `::` as a workflow command,
/// so a reason field containing a newline followed by `::set-output` (or
/// `::add-mask`, `::error`) would inject one. These fields are not fully
/// trusted: a `detail` can quote repository configuration, and a tool gate can
/// surface text that originated in the reviewed branch. Fold every line break
/// into a space so one field can only ever produce one line, and bound the
/// length so a pathological artifact cannot flood the log.
fn gate_reason_log_text(value: &str) -> String {
    let folded = value
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    crate::truncate_chars(&folded, GATE_REASON_LOG_MAX_CHARS)
}

const GATE_REASON_LOG_MAX_CHARS: usize = 500;
const GATE_REASON_LOG_MAX_REASONS: usize = 8;

fn gate_reasons_for_log(reasons: &[GateCheckReason]) -> impl Iterator<Item = &GateCheckReason> {
    reasons
        .iter()
        .filter(|reason| !reason.id.trim().is_empty())
        .take(GATE_REASON_LOG_MAX_REASONS)
}

fn gate_reason_log_omitted_count(reasons: &[GateCheckReason]) -> usize {
    reasons
        .iter()
        .filter(|reason| !reason.id.trim().is_empty())
        .count()
        .saturating_sub(GATE_REASON_LOG_MAX_REASONS)
}

fn gate_reason_id_summary(reasons: &[GateCheckReason]) -> String {
    let ids = gate_reasons_for_log(reasons)
        .map(|reason| gate_reason_log_text(&reason.id))
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return "none".to_owned();
    }
    let omitted = gate_reason_log_omitted_count(reasons);
    let suffix = (omitted > 0).then(|| format!(", ... +{omitted} more"));
    let suffix_chars = suffix.as_ref().map_or(0, |value| value.chars().count());
    let mut summary = crate::truncate_chars(
        &ids.join(", "),
        GATE_REASON_LOG_MAX_CHARS.saturating_sub(suffix_chars),
    );
    if let Some(suffix) = suffix {
        summary.push_str(&suffix);
    }
    summary
}

/// Print bounded detail for the first blocking reasons, so a failing gate is
/// actionable from the log without allowing a pathological artifact to flood
/// the step. The full lossless list remains in `review/gate_outcome.json`.
fn print_gate_reason_detail(reasons: &[GateCheckReason]) {
    for reason in gate_reasons_for_log(reasons) {
        let id = gate_reason_log_text(&reason.id);
        let detail = gate_reason_log_text(&reason.detail);
        if detail.is_empty() {
            println!("  {id}");
        } else {
            println!("  {id}: {detail}");
        }
        let receipt = gate_reason_log_text(&reason.receipt);
        if !receipt.is_empty() {
            println!("    receipt: {receipt}");
        }
        let next_action = reason
            .next_action
            .as_deref()
            .map(gate_reason_log_text)
            .unwrap_or_default();
        if !next_action.is_empty() {
            println!("    next: {next_action}");
        }
    }
    let omitted = gate_reason_log_omitted_count(reasons);
    if omitted > 0 {
        println!(
            "  ... {omitted} additional blocking reason(s) omitted; inspect review/gate_outcome.json"
        );
    }
}

/// Single source of truth for gate enforcement: resolves `fail-on-gate` with
/// the same `FailOnGate::resolved` semantics `run` uses, then turns a recorded
/// non-`pass` conclusion into a non-zero exit. The action's "Enforce gate outcome"
/// step calls this instead of re-implementing the resolution in bash.
///
/// Enforcement fails closed: only a conclusion of exactly `pass` in an
/// artifact with the expected schema keeps the check green. A missing key, a
/// null, casing drift (`Fail`), or any other unrecognized verdict is treated
/// as a failure naming the unexpected value, so a corrupted or
/// future-incompatible artifact can never silently pass the gate.
pub(crate) fn cmd_gate_check(args: GateCheckArgs) -> Result<()> {
    let mut args = args;
    // #719: honor the user-facing review-mode preset. Only the {mode,
    // fail-on-gate} legs matter here — review_forward was already applied
    // during `run` and baked into the recorded gate_outcome.json.
    if let Some(preset) = args.review_mode {
        let resolved = preset.resolve();
        let preset_name = preset.key();
        if args.mode != resolved.mode {
            eprintln!(
                "warning: --review-mode {preset_name} overrides --mode {} -> {}",
                args.mode.key(),
                resolved.mode.key()
            );
            args.mode = resolved.mode;
        }
        if args.fail_on_gate != resolved.fail_on_gate {
            eprintln!(
                "warning: --review-mode {preset_name} overrides --fail-on-gate {} -> {}",
                args.fail_on_gate.key(),
                resolved.fail_on_gate.key()
            );
            args.fail_on_gate = resolved.fail_on_gate;
        }
    }
    let path = &args.gate_outcome;
    if !args.fail_on_gate.resolved(args.mode) {
        // Informational only: with enforcement off nothing fails, but a
        // schema drift in a readable artifact is still worth a log line.
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(outcome) = serde_json::from_str::<GateCheckOutcome>(&text)
            && outcome.schema.as_deref() != Some(GATE_OUTCOME_SCHEMA)
        {
            println!(
                "note: {} schema is `{}` (expected `{GATE_OUTCOME_SCHEMA}`)",
                path.display(),
                outcome.schema.as_deref().unwrap_or("missing")
            );
        }
        println!(
            "gate enforcement is off (fail-on-gate={}, mode={}); not enforcing {}",
            args.fail_on_gate.key(),
            args.mode.key(),
            path.display()
        );
        return Ok(());
    }
    if !path.exists() {
        bail!("gate enforcement is on but {} is missing", path.display());
    }
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let outcome: GateCheckOutcome =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let schema = outcome.schema.as_deref().unwrap_or("missing");
    if schema != GATE_OUTCOME_SCHEMA {
        let message = format!(
            "gate enforcement is on but {} has unexpected schema `{schema}` (expected \
             `{GATE_OUTCOME_SCHEMA}`); failing closed",
            path.display()
        );
        println!("::error::{message}");
        bail!("{message}");
    }
    match outcome.conclusion.as_deref() {
        Some("pass") => {
            println!(
                "gate conclusion is `pass` in {}; check stays green",
                path.display()
            );
            Ok(())
        }
        Some("fail") => {
            let reason_ids = gate_reason_id_summary(&outcome.reasons);
            let message = format!(
                "ub-review gate failed (blocking reasons: {reason_ids}); receipts are in {}",
                path.display()
            );
            print_gate_reason_detail(&outcome.reasons);
            // GitHub Actions error annotation; the bail below sets the exit code.
            println!("::error::{message}");
            bail!("{message}");
        }
        Some("inconclusive") => {
            let reason_ids = gate_reason_id_summary(&outcome.reasons);
            let message = format!(
                "ub-review gate is inconclusive (required evidence unavailable: {reason_ids}); \
                 receipts are in {}; check the artifact tree for what was missing",
                path.display()
            );
            print_gate_reason_detail(&outcome.reasons);
            println!("::error::{message}");
            bail!("{message}");
        }
        other => {
            let value = other
                .map(|value| format!("`{value}`"))
                .unwrap_or_else(|| "missing".to_owned());
            let message = format!(
                "gate enforcement is on but {} records unrecognized conclusion {value} \
                 (expected exactly `pass`, `fail`, or `inconclusive`); failing closed",
                path.display()
            );
            println!("::error::{message}");
            bail!("{message}");
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct GateOutcome {
    pub(crate) schema: String,
    /// Legacy single verdict, unchanged in meaning and the only field
    /// `gate-check` enforces: `pass | fail | inconclusive`. #839 added the
    /// separated `analysis_result` / `publication_result` / `gate_result`
    /// alongside it rather than redefining it, so a consumer pinned by SHA
    /// keeps the verdict it already branches on.
    pub(crate) conclusion: String,
    pub(crate) terminal_status: String,
    /// What the investigation established: `clean | findings | limited |
    /// not_proven` (#839).
    pub(crate) analysis_result: String,
    /// Whether reviewer-facing value reached the PR surface: `posted |
    /// not_needed | failed | not_proven` (#839).
    pub(crate) publication_result: String,
    /// The truthful check verdict: `pass | finding | not_proven` (#839). May
    /// be `not_proven` while `conclusion` is `pass`, which is exactly the
    /// masking this separation removes; enforcement still follows
    /// `conclusion`, so an advisory workflow stays non-blocking.
    pub(crate) gate_result: String,
    /// The same receipt-derived result before publication uncertainty. Post
    /// finalization uses it without recomputing or changing code enforcement.
    pub(crate) code_gate_result: String,
    pub(crate) delivery_result: &'static str,
    pub(crate) delivery_attempt: &'static str,
    pub(crate) delivery_reason: &'static str,
    /// Immutable run intent and raw payload or skip bytes. Retained on retries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prepared_delivery: Option<PreparedDelivery>,
    pub(crate) reasons: Vec<GateReason>,
    pub(crate) required_proof: GateRequiredProofCounts,
    pub(crate) tool_gates: GateToolGateCounts,
    pub(crate) evidence_gaps_blocking: usize,
    pub(crate) evidence_gaps_advisory: usize,
    pub(crate) sensor_coverage: GateSensorCoverage,
    pub(crate) model_coverage: GateModelCoverage,
    pub(crate) not_proven_reasons: Vec<String>,
    /// Immutable revision reference (A1.3): the admitted revision this
    /// outcome adjudicates. Legacy `base`/`head` labels elsewhere stay
    /// display-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) revision: Option<crate::RevisionRef>,
    /// Retained planner-required proof obligations (#4271). The broker's
    /// `review/proof_portfolio.json` denominator (required portfolio tasks,
    /// i.e. planner/broker obligations) is distinct from the gate-required
    /// `[[proof.required]]` policy-request denominator counted in
    /// `required_proof`; without this section a deferred required portfolio
    /// task vanished from the gate summary entirely. Additive alongside the
    /// existing fields, so the artifact schema constant stays
    /// `ub-review.gate_outcome.v1` and SHA-pinned consumers keep their
    /// verdict fields. Never produces a blocking reason: enforcement still
    /// follows `conclusion` alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) planner_required_proofs: Option<PlannerRequiredProofAccounting>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PreparedDelivery {
    pub(crate) kind: &'static str,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct GateReason {
    pub(crate) kind: String,
    pub(crate) id: String,
    pub(crate) detail: String,
    pub(crate) receipt: String,
    /// Operator action for operational gate failures. Omitted for ordinary
    /// code/policy findings so existing reason shapes stay compact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_action: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(crate) struct GateRequiredProofCounts {
    pub(crate) matched: usize,
    pub(crate) passed: usize,
    pub(crate) failed: usize,
    pub(crate) skipped: usize,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(crate) struct GateToolGateCounts {
    pub(crate) evaluated: usize,
    pub(crate) passed: usize,
    pub(crate) failed: usize,
}

/// Minimal read view of one broker portfolio-task decision from
/// `review/proof_portfolio.json`. Unknown artifact fields are ignored and
/// every field defaults, so an absent or older portfolio file degrades to an
/// empty snapshot rather than a gate failure. Only `required` decisions
/// enter the planner-required denominator; optional deferrals stay visible
/// solely in the portfolio artifact.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct PlannerPortfolioTask {
    #[serde(default)]
    pub(crate) task_id: String,
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) reason: String,
    #[serde(default)]
    pub(crate) required: bool,
    #[serde(default)]
    pub(crate) request_ids: Vec<String>,
    #[serde(default)]
    pub(crate) receipt_ids: Vec<String>,
}

/// Minimal read view of the broker-final `review/proof_portfolio.json` for
/// gate accounting: the decision records that name each portfolio task's
/// required flag, deferral status, and request/receipt identities.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct PlannerPortfolioSnapshot {
    #[serde(default)]
    pub(crate) decisions: Vec<PlannerPortfolioTask>,
}

/// Read the broker-final portfolio artifact from the run output directory.
/// Absence or parse failure yields `None`, matching the `Option` on
/// `GateOutcomeInput::planner_portfolio`: a missing portfolio never fails
/// the gate, it only leaves the accounting section out of the artifact.
pub(crate) fn read_planner_portfolio_snapshot(out: &Path) -> Option<PlannerPortfolioSnapshot> {
    let text = fs::read_to_string(out.join("review/proof_portfolio.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// One required planner proof obligation that ended the run without a
/// satisfying receipt. Every identity field is verbatim from the portfolio
/// decision; `receipt_ids` retains its (possibly empty) array and
/// `receipts_present` records that no run receipt satisfied the task.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct DeferredPlannerProof {
    pub(crate) task_id: String,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) reason: String,
    pub(crate) request_ids: Vec<String>,
    pub(crate) receipt_ids: Vec<String>,
    pub(crate) receipts_present: bool,
}

/// Retained accounting over the planner-required portfolio-task denominator
/// (#4271). `gate_required_requests` copies `required_proof.matched` so both
/// named denominators appear side by side in one artifact.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct PlannerRequiredProofAccounting {
    pub(crate) denominator: String,
    pub(crate) gate_required_requests: usize,
    pub(crate) total: usize,
    pub(crate) proven: usize,
    pub(crate) unproven: usize,
    pub(crate) unproven_tasks: Vec<DeferredPlannerProof>,
}

/// Names the planner-required portfolio-task denominator and states it is
/// distinct from the gate-required `[[proof.required]]` policy-request
/// denominator counted in `required_proof`.
pub(crate) const PLANNER_REQUIRED_PROOF_DENOMINATOR: &str = "required planner proof portfolio tasks from review/proof_portfolio.json (planner/broker obligations; distinct from the gate-required [[proof.required]] policy-request denominator counted in required_proof)";

/// Index eligible requests once. A task may share any request with a
/// successful receipt, but a digest alone cannot distinguish a forged
/// reviewed commit or a changed candidate/merge interpretation (#1457).
fn proven_request_ids<'a>(
    receipts: &'a [ProofReceipt],
    admitted: Option<&RevisionRef>,
) -> BTreeSet<&'a str> {
    let Some(revision) = admitted.filter(|r| r.validate().is_ok()) else {
        return BTreeSet::new();
    };
    receipts
        .iter()
        .filter(|receipt| {
            receipt.schema == PROOF_RECEIPT_SCHEMA
                && receipt.revision.as_ref() == Some(revision)
                && receipt.test_patch_mode == "base-plus-tests"
                && required_proof_receipt_class(receipt) == RequiredProofClass::Passed
        })
        .flat_map(|receipt| &receipt.request_ids)
        .map(String::as_str)
        .filter(|id| !id.trim().is_empty())
        .collect()
}

/// Preserve broker decision order and the distinction between required
/// portfolio tasks and the configured gate policy's request denominator.
pub(crate) fn build_planner_required_proof_accounting(
    portfolio: &PlannerPortfolioSnapshot,
    proof_receipts: &[ProofReceipt],
    gate_required_requests: usize,
    admitted_revision: Option<&RevisionRef>,
) -> PlannerRequiredProofAccounting {
    let eligible = proven_request_ids(proof_receipts, admitted_revision);
    let mut proven = 0_usize;
    let mut unproven_tasks = Vec::new();
    let mut total = 0_usize;
    for task in portfolio.decisions.iter().filter(|task| task.required) {
        total += 1;
        let satisfied = task
            .request_ids
            .iter()
            .any(|id| eligible.contains(id.as_str()));
        if satisfied {
            proven += 1;
        } else {
            unproven_tasks.push(DeferredPlannerProof {
                task_id: task.task_id.clone(),
                kind: task.kind.clone(),
                status: task.status.clone(),
                reason: task.reason.clone(),
                request_ids: task.request_ids.clone(),
                receipt_ids: task.receipt_ids.clone(),
                receipts_present: false,
            });
        }
    }
    PlannerRequiredProofAccounting {
        denominator: PLANNER_REQUIRED_PROOF_DENOMINATOR.to_owned(),
        gate_required_requests,
        total,
        proven,
        unproven: unproven_tasks.len(),
        unproven_tasks,
    }
}

pub(crate) fn run_gate_failure_message(completion: &RunCompletion) -> Option<String> {
    if !completion.fail_on_gate || completion.gate_conclusion == "pass" {
        return None;
    }
    let receipt = completion.run_dir.join("review/gate_outcome.json");
    let (conclusion, detail) = if completion.gate_conclusion == "fail" {
        (
            Cow::Borrowed("is `fail`"),
            "blocking evidence is recorded in",
        )
    } else if completion.gate_conclusion == "inconclusive" {
        (
            Cow::Borrowed("is `inconclusive`"),
            "required evidence was unavailable; retry or repair the run using",
        )
    } else {
        let mut conclusion = String::from("`");
        conclusion.push_str(&completion.gate_conclusion);
        conclusion.push_str("` is unrecognized");
        (
            Cow::Owned(conclusion),
            "failing closed; inspect or regenerate",
        )
    };
    let message = format!(
        "gate conclusion {conclusion}; {detail} {}",
        receipt.display()
    );
    Some(message)
}

pub(crate) const REQUIRED_PROOF_POLICY_LANE: &str = "intelligent-ci-policy";

pub(crate) struct GateOutcomeInput<'a> {
    pub(crate) args: &'a RunArgs,
    pub(crate) config: &'a Config,
    pub(crate) plan: &'a Plan,
    pub(crate) terminal_state: &'a ReviewTerminalState,
    pub(crate) proof_requests: &'a [ProofRequest],
    pub(crate) proof_receipts: &'a [ProofReceipt],
    pub(crate) tool_gate_outcomes: &'a [ToolGateOutcomeEntry],
    pub(crate) missing_or_failed_sensor_evidence: &'a [SensorEvidenceIssue],
    pub(crate) missing_or_failed_model_evidence: &'a [ModelEvidenceIssue],
    /// Reporter authority for review-forward gating (Order 11 / #857). Absent
    /// when the reporter did not run; Unusable when a turn exists but is not a
    /// valid current-head deciding artifact.
    pub(crate) reporter_gate: crate::ReporterGateInput,
    /// Broker-final portfolio snapshot read from
    /// `review/proof_portfolio.json` before gate construction (#4271).
    /// `None` when the artifact is absent or unparseable; the gate then
    /// omits the planner-required section without failing.
    pub(crate) planner_portfolio: Option<PlannerPortfolioSnapshot>,
    /// This is also the reference emitted on the gate itself. No planner
    /// receipt can earn credit in the absence of an admitted revision.
    pub(crate) admitted_revision: Option<&'a RevisionRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequiredProofClass {
    Passed,
    Failed,
    Skipped,
}

/// Derive the deterministic gate verdict from the terminal state, required
/// [[proof.required]] receipts, and required-sensor evidence gaps. Model output
/// never feeds this verdict directly: only policy-configured required proof
/// requests count, never model-flagged ones, and every fail reason points at an
/// existing receipt artifact.
pub(crate) fn build_gate_outcome(input: GateOutcomeInput<'_>) -> GateOutcome {
    let mut reasons = Vec::new();
    let blocking_policy = &input.config.gate.blocking;

    // Malformed policy sections recorded at config load are always blocking:
    // a config the repo wrote but the gate could not honor must never decay
    // into a silent default (roadmap #24). The exit decision still follows
    // `fail-on-gate`, so review-byok with enforcement off records the reason
    // without exiting non-zero.
    for error in &input.config.policy_errors {
        reasons.push(GateReason {
            kind: "policy".to_owned(),
            id: error.section.clone(),
            detail: error.detail.clone(),
            receipt: "effective-config.json".to_owned(),
            next_action: None,
        });
    }

    let mut required_proof = GateRequiredProofCounts::default();
    for request in input
        .proof_requests
        .iter()
        .filter(|request| proof_request_is_gate_required(request))
    {
        required_proof.matched += 1;
        let receipt = input.proof_receipts.iter().find(|receipt| {
            receipt
                .request_ids
                .iter()
                .any(|request_id| request_id == &request.id)
        });
        let Some(receipt) = receipt else {
            required_proof.skipped += 1;
            if blocking_policy.required_proof_unproven {
                reasons.push(GateReason {
                    kind: "blocking-finding".to_owned(),
                    id: required_proof_reason_id(request),
                    detail: format!(
                        "required proof `{}` produced no receipt; repo policy \
                         [gate.blocking] required_proof_unproven marks unproven required \
                         proof blocking",
                        required_proof_reason_id(request)
                    ),
                    receipt: "review/proof_requests.json".to_owned(),
                    next_action: None,
                });
            }
            continue;
        };
        match required_proof_receipt_class(receipt) {
            RequiredProofClass::Passed => required_proof.passed += 1,
            RequiredProofClass::Skipped => {
                required_proof.skipped += 1;
                if blocking_policy.required_proof_unproven {
                    reasons.push(GateReason {
                        kind: "blocking-finding".to_owned(),
                        id: required_proof_reason_id(request),
                        detail: format!(
                            "required proof `{}` was not proven (result `{}`); repo policy \
                             [gate.blocking] required_proof_unproven marks unproven required \
                             proof blocking",
                            required_proof_reason_id(request),
                            receipt.result
                        ),
                        receipt: format!("review/proof_receipts.json#{}", receipt.id),
                        next_action: None,
                    });
                }
            }
            RequiredProofClass::Failed => {
                // One reason per failed required request, keyed by its policy
                // identifier, so `required_proof.failed` and the blocking
                // reasons always count the same per-request way.
                required_proof.failed += 1;
                reasons.push(GateReason {
                    kind: "required-proof".to_owned(),
                    id: required_proof_reason_id(request),
                    detail: required_proof_failure_detail(request, receipt),
                    receipt: format!("review/proof_receipts.json#{}", receipt.id),
                    next_action: None,
                });
            }
        }
    }

    // A tool-gate outcome entry exists only when repo config sets a
    // [tools.<id>.gate] policy; that explicit opt-in is what makes a failed
    // threshold blocking. A `failed` outcome means the threshold was actually
    // evaluated against a gate-decision receipt and actually exceeded; a
    // sensor crash or timeout is classified as `missing_evidence` upstream
    // because no threshold verdict exists. Tools without configured gates
    // never produce entries, so non-required tools without gate policies can
    // never redden the gate. `missing_evidence` and `not_evaluated` outcomes
    // stay non-blocking unless repo policy opts required tools in via
    // [gate.blocking] tool_gate_missing_evidence.
    let mut tool_gates = GateToolGateCounts::default();
    for entry in input.tool_gate_outcomes {
        if entry.evaluated {
            tool_gates.evaluated += 1;
        }
        match entry.outcome.as_str() {
            "passed" => tool_gates.passed += 1,
            "failed" => {
                tool_gates.failed += 1;
                reasons.push(GateReason {
                    kind: "tool-gate".to_owned(),
                    id: entry.tool.clone(),
                    detail: entry.reason.clone(),
                    receipt: format!("review/tool-gate-outcomes.json#{}", entry.tool),
                    next_action: Some(tool_gate_failure_next_action(entry)),
                });
            }
            "missing_evidence" if entry.required && blocking_policy.tool_gate_missing_evidence => {
                reasons.push(GateReason {
                    kind: "blocking-finding".to_owned(),
                    id: entry.tool.clone(),
                    detail: format!(
                        "required tool gate evidence is missing ({}); repo policy \
                         [gate.blocking] tool_gate_missing_evidence marks this blocking",
                        entry.reason
                    ),
                    receipt: format!("review/tool-gate-outcomes.json#{}", entry.tool),
                    next_action: None,
                });
            }
            _ => {}
        }
    }

    let enforce_required_sensors = matches!(input.args.mode, RunMode::IntelligentCi);
    let mut evidence_gaps_blocking = 0;
    let mut evidence_gaps_advisory = input.missing_or_failed_model_evidence.len();
    for issue in input.missing_or_failed_sensor_evidence {
        if enforce_required_sensors && sensor_issue_is_required(input.plan, issue) {
            // A required sensor that RAN and DEMONSTRATED a failure (e.g.
            // cargo-clippy exiting 101 with a real lint) is a
            // demonstrated defect, not missing evidence. It gets a
            // `sensor-finding` reason that contributes to a `fail` conclusion.
            // Only statuses that mean "we could not check" (missing,
            // receipt-absent, artifact-gap, timed_out, detail_unavailable,
            // ...) stay evidence-unavailable -> inconclusive.
            if sensor_issue_is_demonstrated_finding(issue) {
                reasons.push(sensor_finding_reason(issue));
                continue;
            }
            evidence_gaps_blocking += 1;
            let required_sensor = input
                .plan
                .sensors
                .iter()
                .find(|sensor| sensor.id == issue.sensor && sensor.required);
            if let (true, Some(sensor)) = (issue.status == "timed_out", required_sensor) {
                reasons.push(required_tool_timeout_reason(sensor, issue));
            } else {
                reasons.push(required_sensor_gap_reason(issue));
            }
        } else {
            evidence_gaps_advisory += 1;
        }
    }

    // Order 11 (#678) + #857: review-forward gate policy. When the repo
    // explicitly opts in via [gate].review_forward = true, the resolved
    // current-head reporter turn may affect the gate. ChangesRequested and
    // Uncertain produce a gate reason with the exact selected turn receipt.
    // Stale/malformed reporter evidence is fail-closed as explicit
    // reporter-evidence (never silent absence). Only Clear passes; None,
    // Absent, and Uncertain are inconclusive. When review_forward is false
    // (the default), reporter output has zero effect.
    if input.config.gate.review_forward {
        match &input.reporter_gate {
            crate::ReporterGateInput::Absent => {
                reasons.push(GateReason {
                    kind: "reporter-evidence".to_owned(),
                    id: "reporter-absent".to_owned(),
                    detail: "no reporter decision exists for this invocation; [gate].review_forward is enabled".to_owned(),
                    receipt: crate::finalized_outcome::shadow::REPORTER.to_owned(),
                    next_action: Some("re-run the review so the reporter produces a current-head decision".to_owned()),
                });
            }
            crate::ReporterGateInput::Verdict { verdict, receipt } => match verdict {
                crate::ReporterVerdict::ChangesRequested => {
                    reasons.push(GateReason {
                        kind: "reporter-verdict".to_owned(),
                        id: "reporter-changes-requested".to_owned(),
                        detail: "the reporter model verdict is `changes_requested`; \
                             [gate].review_forward is enabled"
                            .to_owned(),
                        receipt: receipt.clone(),
                        next_action: Some(
                            "address the reporter's concerns, then re-run".to_owned(),
                        ),
                    });
                }
                crate::ReporterVerdict::Uncertain => {
                    reasons.push(GateReason {
                        // Uncertain means the reporter could not establish a
                        // decision, not that it demonstrated a code defect.
                        kind: "reporter-evidence".to_owned(),
                        id: "reporter-uncertain".to_owned(),
                        detail: "the reporter model verdict is `uncertain`; \
                             [gate].review_forward is enabled"
                            .to_owned(),
                        receipt: receipt.clone(),
                        next_action: Some(
                            "investigate the reporter's uncertainty, then re-run".to_owned(),
                        ),
                    });
                }
                crate::ReporterVerdict::Clear => {}
                crate::ReporterVerdict::None => {
                    reasons.push(GateReason {
                        kind: "reporter-evidence".to_owned(),
                        id: "reporter-verdict-missing".to_owned(),
                        detail: "the current reporter turn has no explicit verdict; [gate].review_forward is enabled".to_owned(),
                        receipt: receipt.clone(),
                        next_action: Some("re-run the review so the reporter produces an explicit verdict".to_owned()),
                    });
                }
            },
            crate::ReporterGateInput::Unusable {
                kind,
                detail,
                receipt,
            } => {
                reasons.push(GateReason {
                    kind: "reporter-evidence".to_owned(),
                    id: kind.clone(),
                    detail: format!("{detail}; [gate].review_forward is enabled"),
                    receipt: receipt.clone(),
                    next_action: Some(
                        "re-run the review so the reporter decides on the current head".to_owned(),
                    ),
                });
            }
        }
    }

    // The gate fails if and only if deterministic blocking reasons exist.
    // A `failed-to-review` terminal status without blocking reasons is the
    // model-availability case (missing provider keys or a provider outage);
    // per ADR 0002 that degrades the review but never fails the gate, and the
    // gap stays visible through `evidence_gaps_advisory`. Genuine internal
    // failures abort the run with a non-zero exit through `anyhow` before
    // gate construction, so they never reach this point.
    let conclusion = if reasons.is_empty() {
        "pass"
    } else if reasons.iter().all(|r| {
        // If ALL reasons are evidence-unavailable (not a demonstrated defect),
        // the gate is inconclusive rather than fail. This distinguishes
        // "we couldn't check" from "we checked and found a bug".
        // Evidence-unavailable reason kinds: required-sensor gaps, required-tool
        // timeouts, missing required sensor evidence, and stale/malformed
        // reporter turns (a deciding artifact that is unusable, not a
        // demonstrated code defect). Defect reason kinds: required-proof
        // failures, tool-gate threshold exceeded, blocking findings, and
        // sensor-finding (a required sensor that ran and demonstrated a
        // failure, e.g. cargo-clippy exit 101). The list is owned by
        // `gate_reason_kind_is_evidence_unavailable` (#839) so this
        // classification and the separated results can never drift.
        gate_reason_kind_is_evidence_unavailable(r.kind.as_str())
    }) {
        "inconclusive"
    } else {
        "fail"
    };

    // #4271: retain the planner-required portfolio denominator next to the
    // gate-required policy-request denominator. Proven-ness is the run
    // receipts' request-id intersection with each required portfolio task;
    // this never adds a blocking reason, so advisory posture is unchanged.
    let planner_required_proofs = input.planner_portfolio.as_ref().map(|portfolio| {
        build_planner_required_proof_accounting(
            portfolio,
            input.proof_receipts,
            required_proof.matched,
            input.admitted_revision,
        )
    });

    // #839: the separated results are derived from the same receipts, next to
    // the legacy conclusion. They may disagree with it — a `pass` conclusion
    // with a `not_proven` gate_result is the whole point — but they never move
    // it, so enforcement posture is unchanged.
    let truth = build_gate_truth(GateTruthInput {
        plan: input.plan,
        terminal_state: input.terminal_state,
        sensor_issues: input.missing_or_failed_sensor_evidence,
        model_issues: input.missing_or_failed_model_evidence,
        reasons: &reasons,
        required_proof,
        planner_required_proofs: planner_required_proofs.as_ref(),
        conclusion,
    });

    let (delivery_result, delivery_reason) =
        if input.terminal_state.review_payload_status == "prepared" {
            ("prepared", "post_confirmation_unavailable")
        } else {
            match truth.publication_result.as_str() {
                "not_needed" => ("not_needed", "public_value_not_needed"),
                "failed" => ("failed", "public_value_withheld"),
                _ => ("unknown", "post_confirmation_unavailable"),
            }
        };
    GateOutcome {
        schema: GATE_OUTCOME_SCHEMA.to_owned(),
        conclusion: conclusion.to_owned(),
        terminal_status: input.terminal_state.status.clone(),
        analysis_result: truth.analysis_result,
        publication_result: truth.publication_result,
        gate_result: truth.gate_result,
        code_gate_result: truth.code_gate_result,
        delivery_result,
        delivery_attempt: "not_attempted",
        delivery_reason,
        prepared_delivery: None,
        reasons,
        required_proof,
        planner_required_proofs,
        tool_gates,
        evidence_gaps_blocking,
        evidence_gaps_advisory,
        sensor_coverage: truth.sensor_coverage,
        model_coverage: truth.model_coverage,
        not_proven_reasons: truth.not_proven_reasons,
        revision: input.admitted_revision.cloned(),
    }
}

/// Only policy-configured [[proof.required]] requests count toward the gate.
/// Model lanes can also mark proof requests as required, but model output must
/// never feed the gate verdict directly.
pub(crate) fn proof_request_is_gate_required(request: &ProofRequest) -> bool {
    request.required && request.lane == REQUIRED_PROOF_POLICY_LANE
}

pub(crate) fn required_proof_receipt_class(receipt: &ProofReceipt) -> RequiredProofClass {
    // Keep the legacy Required-timeout policy, even when an aggregate falsely
    // claims completion. This is a failed requirement, not code-failure proof.
    if receipt.commands.iter().any(|command| {
        matches!(command.side.as_str(), "head" | "base-plus-tests")
            && (command.timed_out || command.status == "timed_out")
    }) {
        return RequiredProofClass::Failed;
    }
    if proof_receipt_has_contradictory_completion(receipt) {
        // Invalid completion metadata must not weaken Required enforcement.
        return RequiredProofClass::Failed;
    }

    match receipt.result.as_str() {
        "head_passed" | "discriminating" => RequiredProofClass::Passed,
        "head_failed" | "timed_out" => RequiredProofClass::Failed,
        // Missing receipts, `skipped_budget`, `skipped_profile`,
        // `non_discriminating`, `base_patch_failed`, and
        // `terminated_without_exit_code` stay non-blocking by default: a dry
        // run must not redden the gate. Repos opt skipped required proof into
        // blocking via [gate.blocking] required_proof_unproven = true.
        _ => RequiredProofClass::Skipped,
    }
}

/// Blocking reasons are keyed by the policy/request identifier (for example
/// `cargo-check`), so a red check names the failed requirement rather than an
/// internal request id.
pub(crate) fn required_proof_reason_id(request: &ProofRequest) -> String {
    request
        .requested_by
        .iter()
        .find_map(|requester| requester.strip_prefix("proof-policy:"))
        .map(str::to_owned)
        .unwrap_or_else(|| request.id.clone())
}

/// Failure details lead with the request's policy identifier so two required
/// requests resolved by one shared receipt still produce distinct,
/// per-requirement details.
pub(crate) fn required_proof_failure_detail(
    request: &ProofRequest,
    receipt: &ProofReceipt,
) -> String {
    let command_detail = receipt
        .commands
        .iter()
        .find(|command| command.side == "head")
        .or_else(|| receipt.commands.first())
        .map(|command| format!("`{}` {}", command.command, proof_command_status(command)))
        .unwrap_or_else(|| receipt.reason.clone());
    let detail = format!(
        "required proof `{}`: {command_detail}",
        required_proof_reason_id(request)
    );
    if receipt.result == "timed_out" && !detail.contains("timed") {
        format!("{detail} (proof timed out)")
    } else {
        detail
    }
}

/// A `receipt-absent` issue means the sensor never wrote its status receipt,
/// so the reason points at the terminal state instead of a nonexistent file.
pub(crate) fn required_sensor_gap_receipt(issue: &SensorEvidenceIssue) -> String {
    if issue.status == "receipt-absent" {
        "review/terminal_state.json".to_owned()
    } else {
        format!("sensors/{}/ub-review-sensor-status.json", issue.sensor)
    }
}

pub(crate) fn required_sensor_gap_reason(issue: &SensorEvidenceIssue) -> GateReason {
    GateReason {
        kind: "required-sensor".to_owned(),
        id: issue.sensor.clone(),
        detail: format!(
            "required sensor evidence gap (status `{}`): {}",
            issue.status, issue.reason
        ),
        receipt: required_sensor_gap_receipt(issue),
        next_action: (issue.status == "failed").then(|| format!(
            "inspect sensors/{}/ub-review-sensor-status.json and sensors/{}/stderr.txt; \
             resolve the analysis or execution failure, then re-run; no passing verdict was produced",
            issue.sensor, issue.sensor
        )),
    }
}

/// A required sensor ran and demonstrated a failure (e.g. cargo-clippy exiting
/// 101 with a real lint). This is a demonstrated defect,
/// not missing evidence: the gate should `fail`, not stay `inconclusive`. The
/// reason kind `sensor-finding` is deliberately not in the evidence-unavailable
/// set, so it contributes to a `fail` conclusion.
pub(crate) fn sensor_finding_reason(issue: &SensorEvidenceIssue) -> GateReason {
    GateReason {
        kind: "sensor-finding".to_owned(),
        id: issue.sensor.clone(),
        detail: format!(
            "required sensor demonstrated a failure (status `{}`): {}",
            issue.status, issue.reason
        ),
        receipt: required_sensor_gap_receipt(issue),
        next_action: Some(format!(
            "address the `{}` sensor failure, then re-run",
            issue.sensor
        )),
    }
}

/// A failed process is not necessarily a demonstrated finding: a spawn error,
/// signal, timeout or legacy receipt without native completion cannot establish
/// one. RIPR's badge invocation does not enable fail-on-nonzero; its findings
/// come from successful badge receipts evaluated by the configured tool gate.
/// A nonzero RIPR exit (including scope refusal) supplies unavailable analysis.
pub(crate) fn sensor_issue_is_demonstrated_finding(issue: &SensorEvidenceIssue) -> bool {
    issue.status == "failed"
        && !issue.timed_out
        && issue.exit_code.is_some_and(|code| code != 0)
        && issue.sensor != "ripr"
}

pub(crate) fn tool_gate_failure_next_action(entry: &ToolGateOutcomeEntry) -> String {
    let outcome_receipt = format!("review/tool-gate-outcomes.json#{}", entry.tool);
    let detail_artifact = entry
        .source_artifacts
        .iter()
        .find(|artifact| artifact.contains("exposure-gaps.json"))
        .or_else(|| {
            entry
                .source_artifacts
                .iter()
                .find(|artifact| artifact.contains("gate-decision.json"))
        });
    let inspect = match detail_artifact {
        Some(artifact) => format!("inspect {outcome_receipt} and {artifact}"),
        None => format!("inspect {outcome_receipt} source_artifacts"),
    };
    match entry.policy.max_new_unsuppressed {
        Some(max) => format!(
            "{inspect}; fix or suppress the reported findings until new_unsuppressed <= {max}"
        ),
        None => format!("{inspect}; fix or suppress the failed tool-gate findings"),
    }
}

pub(crate) fn required_tool_timeout_reason(
    sensor: &SensorPlan,
    issue: &SensorEvidenceIssue,
) -> GateReason {
    let mut detail = format!(
        "required tool `{}` timed out (timeout_sec {}): {}",
        issue.sensor, sensor.timeout_sec, issue.reason
    );
    if let Some(max) = sensor
        .gate
        .as_ref()
        .and_then(|gate| gate.max_new_unsuppressed)
    {
        detail.push_str(&format!(
            "; configured threshold [tools.{}.gate] max_new_unsuppressed={max} \
             was never evaluated",
            issue.sensor
        ));
    }
    GateReason {
        kind: "required-tool-timeout".to_owned(),
        id: issue.sensor.clone(),
        detail,
        receipt: required_sensor_gap_receipt(issue),
        next_action: Some("rerun with extended lease or split the PR".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::Result;

    use super::{
        PlannerPortfolioSnapshot, PlannerPortfolioTask, build_planner_required_proof_accounting,
    };
    use crate::tests::{
        sensor_plan, test_plan, test_proof_receipt, test_run_args, test_terminal_state,
    };
    use crate::*;

    /// Enforcement used to deserialize only `id`, so a failing gate printed a
    /// bare sensor name while the artifact held the actual cause and the fix.
    #[test]
    fn gate_check_reason_carries_detail_and_next_action() -> Result<()> {
        let outcome: GateCheckOutcome = serde_json::from_str(
            r#"{
      "schema": "ub-review.gate_outcome.v1",
      "conclusion": "fail",
      "reasons": [{
          "kind": "tool-gate",
          "id": "ripr",
          "detail": "new_unsuppressed=4 exceeds configured maximum 0",
          "receipt": "review/tool-gate-outcomes.json#ripr",
          "next_action": "inspect sensors/ripr/exposure-gaps.json"
      }]
  }"#,
        )?;
        let reason = outcome
            .reasons
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one blocking reason"))?;
        assert_eq!(reason.id, "ripr");
        assert_eq!(
            reason.detail,
            "new_unsuppressed=4 exceeds configured maximum 0"
        );
        assert_eq!(reason.receipt, "review/tool-gate-outcomes.json#ripr");
        assert_eq!(
            reason.next_action.as_deref(),
            Some("inspect sensors/ripr/exposure-gaps.json")
        );
        Ok(())
    }

    /// A reason with no detail must still print without panicking or emitting
    /// a dangling separator.
    #[test]
    fn gate_check_reason_tolerates_missing_detail() -> Result<()> {
        let outcome: GateCheckOutcome =
            serde_json::from_str(r#"{"conclusion":"fail","reasons":[{"id":"policy"},{"id":""}]}"#)?;
        assert_eq!(outcome.reasons.len(), 2);
        super::print_gate_reason_detail(&outcome.reasons);
        Ok(())
    }

    /// A reason field can quote repository configuration, so it is not fully
    /// trusted. GitHub Actions treats any line starting with `::` as a
    /// workflow command; an embedded newline would let one inject a command.
    #[test]
    fn gate_reason_log_text_cannot_inject_a_workflow_command() {
        let hostile = "boom\n::add-mask::secret\r\n::error::spoofed";
        let folded = super::gate_reason_log_text(hostile);
        assert!(!folded.contains('\n') && !folded.contains('\r'));
        assert_eq!(folded, "boom ::add-mask::secret ::error::spoofed");

        let flood = "x".repeat(10_000);
        let capped = super::gate_reason_log_text(&flood);
        assert_eq!(
            capped,
            format!("{}...", "x".repeat(super::GATE_REASON_LOG_MAX_CHARS - 3))
        );
        assert_eq!(capped.chars().count(), super::GATE_REASON_LOG_MAX_CHARS);

        let short = "y".repeat(super::GATE_REASON_LOG_MAX_CHARS - 1);
        assert_eq!(super::gate_reason_log_text(&short), short);
    }

    #[test]
    fn gate_reason_diagnostics_bound_count_and_summary() {
        let reasons = (0..20)
            .map(|index| GateCheckReason {
                id: format!("reason-{index}"),
                detail: format!("detail-{index}"),
                next_action: None,
                receipt: format!("receipt-{index}"),
            })
            .collect::<Vec<_>>();
        let selected = super::gate_reasons_for_log(&reasons)
            .map(|reason| reason.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), super::GATE_REASON_LOG_MAX_REASONS);
        assert_eq!(selected.first().copied(), Some("reason-0"));
        assert_eq!(selected.last().copied(), Some("reason-7"));
        assert_eq!(super::gate_reason_log_omitted_count(&reasons), 12);
        assert_eq!(
            super::gate_reason_id_summary(&reasons),
            "reason-0, reason-1, reason-2, reason-3, reason-4, reason-5, reason-6, reason-7, ... +12 more"
        );

        let long_reasons = (0..9)
            .map(|index| GateCheckReason {
                id: format!("{}-{index}", "x".repeat(600)),
                detail: String::new(),
                next_action: None,
                receipt: String::new(),
            })
            .collect::<Vec<_>>();
        let long_summary = super::gate_reason_id_summary(&long_reasons);
        assert!(long_summary.ends_with(", ... +1 more"), "{long_summary}");
        assert_eq!(
            long_summary.chars().count(),
            super::GATE_REASON_LOG_MAX_CHARS
        );
        super::print_gate_reason_detail(&reasons);
    }

    fn required_policy_proof_request(id: &str) -> ProofRequest {
        ProofRequest {
            schema: "ub-review.proof_request.v1".to_owned(),
            id: id.to_owned(),
            lane: "intelligent-ci-policy".to_owned(),
            requested_by: vec![
                "intelligent-ci-policy".to_owned(),
                "proof-policy:cargo-check".to_owned(),
            ],
            command: "cargo check --workspace --locked".to_owned(),
            reason: "Required Rust workspace check for intelligent CI.".to_owned(),
            cost: "focused-build".to_owned(),
            timeout_sec: 300,
            required: true,
            status: "requested".to_owned(),
        }
    }

    #[test]
    fn run_gate_failure_message_enforces_exact_pass_matrix() {
        let run_dir = Path::new("target/ub-review");
        let receipt = run_dir.join("review/gate_outcome.json");
        let advisory_pass = RunCompletion {
            gate_conclusion: "pass".to_owned(),
            fail_on_gate: false,
            run_dir: run_dir.to_path_buf(),
        };
        let advisory_fail = RunCompletion {
            gate_conclusion: "fail".to_owned(),
            fail_on_gate: false,
            run_dir: run_dir.to_path_buf(),
        };
        let advisory_inconclusive = RunCompletion {
            gate_conclusion: "inconclusive".to_owned(),
            fail_on_gate: false,
            run_dir: run_dir.to_path_buf(),
        };
        let advisory_unknown = RunCompletion {
            gate_conclusion: "unknown".to_owned(),
            fail_on_gate: false,
            run_dir: run_dir.to_path_buf(),
        };
        let enforced_pass = RunCompletion {
            gate_conclusion: "pass".to_owned(),
            fail_on_gate: true,
            run_dir: run_dir.to_path_buf(),
        };
        let enforced_fail = RunCompletion {
            gate_conclusion: "fail".to_owned(),
            fail_on_gate: true,
            run_dir: run_dir.to_path_buf(),
        };
        let enforced_inconclusive = RunCompletion {
            gate_conclusion: "inconclusive".to_owned(),
            fail_on_gate: true,
            run_dir: run_dir.to_path_buf(),
        };
        let enforced_unknown = RunCompletion {
            gate_conclusion: "unknown".to_owned(),
            fail_on_gate: true,
            run_dir: run_dir.to_path_buf(),
        };
        let enforced_empty = RunCompletion {
            gate_conclusion: String::new(),
            fail_on_gate: true,
            run_dir: run_dir.to_path_buf(),
        };

        assert_eq!(
            run_gate_failure_message(&advisory_pass),
            None,
            "advisory exact-pass completion must succeed"
        );
        assert_eq!(
            run_gate_failure_message(&advisory_fail),
            None,
            "advisory fail completion must succeed"
        );
        assert_eq!(
            run_gate_failure_message(&advisory_inconclusive),
            None,
            "advisory inconclusive completion must succeed"
        );
        assert_eq!(
            run_gate_failure_message(&advisory_unknown),
            None,
            "advisory unknown completion must succeed"
        );
        assert_eq!(
            run_gate_failure_message(&enforced_pass),
            None,
            "enforced exact-pass completion must succeed"
        );
        assert_eq!(
            run_gate_failure_message(&enforced_fail),
            Some(format!(
                "gate conclusion is `fail`; blocking evidence is recorded in {}",
                receipt.display()
            )),
            "enforced fail completion must block with the receipt path"
        );
        assert_eq!(
            run_gate_failure_message(&enforced_inconclusive),
            Some(format!(
                "gate conclusion is `inconclusive`; required evidence was unavailable; retry or repair the run using {}",
                receipt.display()
            )),
            "enforced inconclusive completion must block with the receipt path"
        );
        assert_eq!(
            run_gate_failure_message(&enforced_unknown),
            Some(format!(
                "gate conclusion `unknown` is unrecognized; failing closed; inspect or regenerate {}",
                receipt.display()
            )),
            "enforced unknown completion must fail closed with the receipt path"
        );
        assert_eq!(
            run_gate_failure_message(&enforced_empty),
            Some(format!(
                "gate conclusion `` is unrecognized; failing closed; inspect or regenerate {}",
                receipt.display()
            )),
            "enforced empty completion must fail closed with the receipt path"
        );
    }

    #[test]
    fn gate_outcome_maps_terminal_states_deterministically() {
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        // Without deterministic blocking reasons every terminal status passes,
        // including `failed-to-review` (the model-availability case).
        for status in [
            "sufficient",
            "artifact-only",
            "needs-reviewer-attention",
            "failed-to-review",
        ] {
            let terminal_state = test_terminal_state(status);
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &Config::default(),
                tool_gate_outcomes: &[],
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: &[],
                proof_receipts: &[],
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });

            assert_eq!(gate.schema, "ub-review.gate_outcome.v1");
            assert_eq!(gate.conclusion, "pass", "terminal status {status}");
            assert_eq!(gate.terminal_status, status);
            assert_eq!(gate.tool_gates.evaluated, 0);
            assert!(gate.reasons.is_empty(), "terminal status {status}");
        }
    }

    #[test]
    fn gate_outcome_passes_on_model_unavailability() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut terminal_state = test_terminal_state("failed-to-review");
        terminal_state.usable_model_lanes = 0;
        terminal_state.model_lanes = 0;
        terminal_state.proof_receipts = 0;
        let model_issues = vec![ModelEvidenceIssue {
            lane: "tests-oracle".to_owned(),
            provider: "minimax".to_owned(),
            model: "MiniMax-M3".to_owned(),
            endpoint_kind: "anthropic-messages".to_owned(),
            status: "missing_key".to_owned(),
            reason: "no provider key configured".to_owned(),
        }];

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &model_issues,
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "pass");
        assert_eq!(gate.terminal_status, "failed-to-review");
        assert!(gate.reasons.is_empty());
        assert_eq!(gate.evidence_gaps_blocking, 0);
        assert_eq!(gate.evidence_gaps_advisory, 1);
        // #839: model unavailability still keeps enforcement non-blocking (the
        // `conclusion` above is unchanged), but the reported results must not
        // claim a review happened.
        assert_eq!(gate.analysis_result, "not_proven");
        assert_eq!(gate.publication_result, "not_proven");
        assert_eq!(gate.gate_result, "not_proven");
        assert!(!gate.not_proven_reasons.is_empty());
        assert_eq!(gate.model_coverage.lanes_usable, 0);
    }

    #[test]
    fn gate_outcome_fails_on_required_proof_failure_with_receipt() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let request = required_policy_proof_request("proof-0000-cargocheck");
        let mut receipt = test_proof_receipt("head_failed", "failed");
        receipt.request_ids = vec![request.id.clone()];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: std::slice::from_ref(&request),
            proof_receipts: std::slice::from_ref(&receipt),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.required_proof.matched, 1);
        assert_eq!(gate.required_proof.failed, 1);
        assert_eq!(gate.required_proof.passed, 0);
        assert_eq!(gate.required_proof.skipped, 0);
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "required-proof");
        assert_eq!(gate.reasons[0].id, "cargo-check");
        assert_eq!(
            gate.reasons[0].receipt,
            format!("review/proof_receipts.json#{}", receipt.id)
        );
        assert!(!gate.reasons[0].detail.is_empty());
    }

    #[test]
    fn skipped_unresolved_retains_required_unproven_policy() {
        for blocking in [false, true] {
            let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
            args.mode = RunMode::IntelligentCi;
            let mut config = Config::default();
            config.gate.blocking.required_proof_unproven = blocking;
            let request = required_policy_proof_request("proof-unresolved");
            let mut receipt = test_proof_receipt("skipped_unresolved", "skipped");
            receipt.request_ids = vec![request.id.clone()];
            receipt.commands[0].exit_code = None;
            receipt.commands[0].duration_ms = 0;
            receipt.commands[0].timeout_sec = 0;
            let plan = test_plan(Vec::new());
            let terminal_state = test_terminal_state("sufficient");
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &config,
                tool_gate_outcomes: &[],
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: std::slice::from_ref(&request),
                proof_receipts: &[receipt],
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });
            assert_eq!(gate.required_proof.matched, 1);
            assert_eq!(gate.required_proof.passed, 0);
            assert_eq!(gate.required_proof.failed, 0);
            assert_eq!(gate.required_proof.skipped, 1);
            // Opting unproven Required work into blocking preserves the
            // existing policy's finding verdict; it is still not an
            // observed proof failure or a satisfied requirement.
            assert_eq!(
                gate.gate_result,
                if blocking { "finding" } else { "not_proven" }
            );
            assert_eq!(gate.conclusion, if blocking { "fail" } else { "pass" });
            assert_eq!(gate.reasons.len(), usize::from(blocking));
            assert!(
                gate.not_proven_reasons
                    .iter()
                    .any(|reason| reason.starts_with("required-proof:"))
            );
            if blocking {
                assert_eq!(gate.reasons[0].id, "cargo-check");
                assert!(gate.reasons[0].detail.contains("skipped_unresolved"));
                assert!(gate.reasons[0].detail.contains("not proven"));
            }
        }
    }

    #[test]
    fn gate_outcome_fails_on_required_proof_timeout_with_receipt() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let request = required_policy_proof_request("proof-0000-cargocheck");
        let mut receipt = test_proof_receipt("timed_out", "timed_out");
        receipt.request_ids = vec![request.id.clone()];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: std::slice::from_ref(&request),
            proof_receipts: std::slice::from_ref(&receipt),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.required_proof.matched, 1);
        assert_eq!(gate.required_proof.failed, 1);
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "required-proof");
        assert_eq!(gate.reasons[0].id, "cargo-check");
        assert_eq!(
            gate.reasons[0].receipt,
            format!("review/proof_receipts.json#{}", receipt.id)
        );
        assert!(
            gate.reasons[0].detail.contains("timed"),
            "timeout detail: {}",
            gate.reasons[0].detail
        );
    }

    #[test]
    fn gate_outcome_emits_one_reason_per_failed_required_request() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let check_request = required_policy_proof_request("proof-0000-cargocheck");
        let mut clippy_request = required_policy_proof_request("proof-0001-cargoclippy");
        clippy_request.requested_by = vec![
            "intelligent-ci-policy".to_owned(),
            "proof-policy:cargo-clippy".to_owned(),
        ];
        let mut receipt = test_proof_receipt("head_failed", "failed");
        receipt.request_ids = vec![check_request.id.clone(), clippy_request.id.clone()];
        let requests = vec![check_request, clippy_request];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &requests,
            proof_receipts: std::slice::from_ref(&receipt),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.required_proof.matched, 2);
        assert_eq!(gate.required_proof.failed, 2);
        assert_eq!(gate.reasons.len(), gate.required_proof.failed);
        let ids = gate
            .reasons
            .iter()
            .map(|reason| reason.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["cargo-check", "cargo-clippy"]);
        for reason in &gate.reasons {
            assert_eq!(
                reason.receipt,
                format!("review/proof_receipts.json#{}", receipt.id)
            );
            assert!(
                reason.detail.contains(&format!("`{}`", reason.id)),
                "detail must name its own policy id: {}",
                reason.detail
            );
        }
        // Two requests resolved by one shared receipt must still carry
        // distinct, per-requirement details.
        assert_ne!(gate.reasons[0].detail, gate.reasons[1].detail);
    }

    #[test]
    fn gate_outcome_counts_passed_and_skipped_required_proof_without_failing() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let passed_request = required_policy_proof_request("proof-0000-passed");
        let budget_request = required_policy_proof_request("proof-0001-budget");
        let unproven_request = required_policy_proof_request("proof-0002-unproven");
        let mut passed_receipt = test_proof_receipt("head_passed", "passed");
        passed_receipt.id = "proof-receipt-passed".to_owned();
        passed_receipt.request_ids = vec![passed_request.id.clone()];
        let mut budget_receipt = test_proof_receipt("skipped_budget", "skipped");
        budget_receipt.id = "proof-receipt-budget".to_owned();
        budget_receipt.request_ids = vec![budget_request.id.clone()];
        let requests = vec![passed_request, budget_request, unproven_request];
        let receipts = vec![passed_receipt, budget_receipt];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &requests,
            proof_receipts: &receipts,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "pass");
        assert_eq!(gate.required_proof.matched, 3);
        assert_eq!(gate.required_proof.passed, 1);
        assert_eq!(gate.required_proof.failed, 0);
        assert_eq!(gate.required_proof.skipped, 2);
        assert!(gate.reasons.is_empty());
    }

    #[test]
    fn gate_outcome_ignores_model_flagged_required_proof() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut request = required_policy_proof_request("proof-0000-model");
        request.lane = "tests-oracle".to_owned();
        request.requested_by = vec!["tests-oracle".to_owned()];
        let mut receipt = test_proof_receipt("head_failed", "failed");
        receipt.request_ids = vec![request.id.clone()];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: std::slice::from_ref(&request),
            proof_receipts: std::slice::from_ref(&receipt),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "pass");
        assert_eq!(gate.required_proof.matched, 0);
        assert!(gate.reasons.is_empty());
    }

    #[test]
    fn gate_outcome_fails_on_required_sensor_gap_with_receipt() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_actionlint = sensor_plan("actionlint", "actionlint", false);
        required_actionlint.required = true;
        let plan = test_plan(vec![required_actionlint]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "actionlint".to_owned(),
            status: "skipped".to_owned(),
            reason: "disabled by config".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("failed-to-review");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "inconclusive");
        assert_eq!(gate.evidence_gaps_blocking, 1);
        assert_eq!(gate.evidence_gaps_advisory, 0);
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "required-sensor");
        assert_eq!(gate.reasons[0].id, "actionlint");
        assert_eq!(
            gate.reasons[0].receipt,
            "sensors/actionlint/ub-review-sensor-status.json"
        );

        args.mode = RunMode::ReviewByok;
        let terminal_state = test_terminal_state("sufficient");
        let review_byok_gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(review_byok_gate.conclusion, "pass");
        assert_eq!(review_byok_gate.evidence_gaps_blocking, 0);
        assert_eq!(review_byok_gate.evidence_gaps_advisory, 1);
        assert!(review_byok_gate.reasons.is_empty());
    }

    #[test]
    fn gate_outcome_inconclusive_when_only_evidence_unavailable() {
        // A gate with ONLY evidence-unavailable reasons should be inconclusive,
        // not fail. This distinguishes "we couldn't check" from "we checked
        // and found a bug" (Order 6 of epic #655).
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_sensor = sensor_plan("tokmd", "tokmd", false);
        required_sensor.required = true;
        let plan = test_plan(vec![required_sensor]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "tokmd".to_owned(),
            status: "timed_out".to_owned(),
            reason: "sensor timed out".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("failed-to-review");
        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(
            gate.conclusion, "inconclusive",
            "evidence-unavailable-only gate should be inconclusive, not fail"
        );
    }

    #[test]
    fn gate_outcome_points_receipt_absent_sensor_gap_at_terminal_state() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_actionlint = sensor_plan("actionlint", "actionlint", false);
        required_actionlint.required = true;
        let plan = test_plan(vec![required_actionlint]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "actionlint".to_owned(),
            status: "receipt-absent".to_owned(),
            reason: "sensor wrote no status receipt".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("failed-to-review");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "inconclusive");
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "required-sensor");
        assert_eq!(gate.reasons[0].id, "actionlint");
        assert_eq!(gate.reasons[0].receipt, "review/terminal_state.json");
    }

    #[test]
    fn gate_outcome_timed_out_required_tool_gets_structured_timeout_reason() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_ripr = sensor_plan("ripr", "ripr", true);
        required_ripr.required = true;
        required_ripr.timeout_sec = 240;
        required_ripr.gate = Some(crate::config::ToolGatePolicy {
            scope: None,
            max_new_unsuppressed: Some(0),
        });
        let plan = test_plan(vec![required_ripr]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "ripr".to_owned(),
            status: "timed_out".to_owned(),
            reason: "sensor timed out".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "inconclusive");
        assert_eq!(gate.evidence_gaps_blocking, 1);
        assert_eq!(gate.reasons.len(), 1);
        let reason = &gate.reasons[0];
        assert_eq!(reason.kind, "required-tool-timeout");
        assert_eq!(reason.id, "ripr");
        assert_eq!(
            reason.detail,
            "required tool `ripr` timed out (timeout_sec 240): sensor timed out; \
             configured threshold [tools.ripr.gate] max_new_unsuppressed=0 \
             was never evaluated"
        );
        assert_eq!(reason.receipt, "sensors/ripr/ub-review-sensor-status.json");
        assert_eq!(
            reason.next_action.as_deref(),
            Some("rerun with extended lease or split the PR")
        );
    }

    #[test]
    fn gate_outcome_timed_out_tool_without_gate_policy_omits_threshold_clause() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_actionlint = sensor_plan("actionlint", "actionlint", true);
        required_actionlint.required = true;
        required_actionlint.timeout_sec = 60;
        let plan = test_plan(vec![required_actionlint]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "actionlint".to_owned(),
            status: "timed_out".to_owned(),
            reason: "sensor timed out".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.reasons.len(), 1);
        let reason = &gate.reasons[0];
        assert_eq!(reason.kind, "required-tool-timeout");
        assert_eq!(
            reason.detail,
            "required tool `actionlint` timed out (timeout_sec 60): sensor timed out"
        );
        assert_eq!(
            reason.next_action.as_deref(),
            Some("rerun with extended lease or split the PR")
        );
    }

    #[test]
    fn gate_outcome_non_timeout_required_gap_keeps_generic_kind() -> Result<()> {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_actionlint = sensor_plan("actionlint", "actionlint", false);
        required_actionlint.required = true;
        let plan = test_plan(vec![required_actionlint]);
        // A `missing` status is a genuine evidence gap (sensor did not produce
        // a verdict), so it must keep the evidence-unavailable `required-sensor`
        // kind. (`failed` is now a demonstrated finding — see the sibling test
        // gate_outcome_required_sensor_failure_is_fail.)
        let issues = vec![SensorEvidenceIssue {
            sensor: "actionlint".to_owned(),
            status: "missing".to_owned(),
            reason: "exit 1".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("failed-to-review");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.reasons.len(), 1);
        let direct_reason = required_sensor_gap_reason(&issues[0]);
        let reason = &gate.reasons[0];
        assert_eq!(reason.kind, direct_reason.kind);
        assert_eq!(reason.id, direct_reason.id);
        assert_eq!(reason.kind, "required-sensor");
        assert_eq!(
            reason.detail,
            "required sensor evidence gap (status `missing`): exit 1"
        );
        assert_eq!(reason.detail, direct_reason.detail);
        assert_eq!(
            reason.receipt,
            "sensors/actionlint/ub-review-sensor-status.json"
        );
        assert_eq!(reason.receipt, direct_reason.receipt);
        assert_eq!(reason.next_action, direct_reason.next_action);
        let serialized = serde_json::to_value(reason)?;
        assert!(serialized.get("next_action").is_none());
        assert_eq!(gate.conclusion, "inconclusive");
        Ok(())
    }

    /// Order 2: a required sensor that RAN and DEMONSTRATED a failure
    /// (status `failed`, e.g. cargo-clippy exiting 101 with a real lint) is a
    /// demonstrated defect. The gate must `fail`, not stay `inconclusive`.
    /// This is the regression for the gate failure on PR #675, where clippy
    /// ran, found a lint, and the gate said `inconclusive`.
    #[test]
    fn gate_outcome_required_sensor_failure_is_fail() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_clippy = sensor_plan("cargo-clippy", "cargo-clippy", false);
        required_clippy.required = true;
        let plan = test_plan(vec![required_clippy]);
        let issues = vec![SensorEvidenceIssue {
            sensor: "cargo-clippy".to_owned(),
            status: "failed".to_owned(),
            reason: "clippy::expect_used (exit 101)".to_owned(),
            exit_code: Some(101),
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.reasons.len(), 1);
        let reason = &gate.reasons[0];
        assert_eq!(
            reason.kind, "sensor-finding",
            "a demonstrated sensor failure is a finding, not an evidence gap"
        );
        assert_eq!(reason.id, "cargo-clippy");
        assert_eq!(
            gate.conclusion, "fail",
            "a demonstrated sensor finding must fail the gate, not be inconclusive"
        );
        assert!(reason.next_action.is_some());
    }

    #[test]
    fn native_sensor_receipts_distinguish_unavailable_analysis_from_findings() -> Result<()> {
        let cases = [
            ("ripr", "failed", Some(2), false, false),
            ("ripr", "failed", Some(1), false, false),
            ("cargo-clippy", "failed", None, false, false),
            ("cargo-clippy", "failed", Some(0), false, false),
            ("cargo-clippy", "failed", Some(101), true, false),
            ("cargo-clippy", "failed", Some(101), false, true),
            ("zizmor", "missing", None, false, false),
            ("cargo-test", "timed_out", None, true, false),
        ];
        for (id, status, exit_code, timed_out, finding) in cases {
            for legacy in [false, true] {
                if legacy && (exit_code.is_some() || timed_out) {
                    continue;
                }
                for required in [true, false] {
                    for mode in [RunMode::IntelligentCi, RunMode::ReviewByok] {
                        let temp = tempfile::tempdir()?;
                        let mut sensor = sensor_plan(id, id, true);
                        sensor.required = required;
                        write_sensor_status(
                            temp.path(),
                            &sensor,
                            SensorStatusWrite {
                                status,
                                argv: &[id.to_owned()],
                                duration_ms: 12,
                                reason: "native completion fixture; inspect retained stderr",
                                exit_code,
                                timed_out,
                            },
                        )?;
                        let receipt_path = temp
                            .path()
                            .join(format!("sensors/{id}/ub-review-sensor-status.json"));
                        if legacy {
                            let mut value: serde_json::Value =
                                serde_json::from_slice(&fs::read(&receipt_path)?)?;
                            let object = value.as_object_mut().context("sensor receipt object")?;
                            object.remove("exit_code");
                            object.remove("timed_out");
                            fs::write(&receipt_path, serde_json::to_vec(&value)?)?;
                        }
                        let original_receipt = fs::read(&receipt_path)?;
                        let tool_gate_outcomes = if id == "ripr" {
                            let policy = crate::ToolGatePolicy {
                                scope: Some("on-diff".to_owned()),
                                max_new_unsuppressed: Some(0),
                            };
                            sensor.gate = Some(policy.clone());
                            let tool = crate::ToolPolicy {
                                id: id.to_owned(),
                                ..crate::ToolPolicy::default()
                            };
                            vec![crate::tool_gate_outcome_entry(
                                temp.path(),
                                &tool,
                                policy,
                                Some(&gated_tool_status_entry(id, required, status)),
                            )]
                        } else {
                            Vec::new()
                        };
                        // One real successful receipt prevents whole-instrument
                        // blackout from masking lost Required evidence.
                        let healthy = sensor_plan("healthy", "healthy", true);
                        write_sensor_status(
                            temp.path(),
                            &healthy,
                            SensorStatusWrite {
                                status: "ok",
                                argv: &["healthy".to_owned()],
                                duration_ms: 1,
                                reason: "completed control",
                                exit_code: Some(0),
                                timed_out: false,
                            },
                        )?;
                        let plan = test_plan(vec![sensor, healthy]);
                        let issues = collect_sensor_evidence_issues(temp.path(), &plan);
                        assert_eq!(issues.len(), 1);
                        assert_eq!(issues[0].status, status, "preserve raw process status");
                        assert_eq!(issues[0].exit_code, exit_code);
                        assert_eq!(issues[0].timed_out, timed_out);
                        assert_eq!(fs::read(&receipt_path)?, original_receipt);
                        let mut args = test_run_args(temp.path().to_path_buf());
                        args.mode = mode;
                        let terminal_state = test_terminal_state("sufficient");
                        let gate = build_gate_outcome(GateOutcomeInput {
                            args: &args,
                            config: &Config::default(),
                            plan: &plan,
                            terminal_state: &terminal_state,
                            proof_requests: &[],
                            proof_receipts: &[],
                            tool_gate_outcomes: &tool_gate_outcomes,
                            missing_or_failed_sensor_evidence: &issues,
                            missing_or_failed_model_evidence: &[],
                            reporter_gate: crate::ReporterGateInput::Absent,
                            planner_portfolio: None,
                            admitted_revision: None,
                        });
                        let blocking = required && matches!(mode, RunMode::IntelligentCi);
                        let expected = if !blocking {
                            "pass"
                        } else if finding {
                            "fail"
                        } else {
                            "inconclusive"
                        };
                        assert_eq!(
                            gate.conclusion, expected,
                            "{id}/{status}/{exit_code:?}/{timed_out}/{required}/{mode:?}"
                        );
                        assert_eq!(
                            gate.reasons.iter().any(|r| r.kind == "sensor-finding"),
                            blocking && finding
                        );
                        assert_eq!(gate.analysis_result == "findings", required && finding);
                        if required && !finding {
                            assert_eq!(gate.analysis_result, "not_proven");
                            assert_eq!(gate.gate_result, "not_proven");
                            assert!(
                                gate.not_proven_reasons
                                    .iter()
                                    .any(|reason| reason.starts_with("required-sensor-coverage:"))
                            );
                            if blocking && status == "failed" {
                                let artifact = serde_json::to_value(&gate)?;
                                assert_eq!(
                                    artifact["reasons"][0]["next_action"],
                                    format!(
                                        "inspect sensors/{id}/ub-review-sensor-status.json and sensors/{id}/stderr.txt; \
                                         resolve the analysis or execution failure, then re-run; no passing verdict was produced"
                                    )
                                );
                            }
                        } else if !required {
                            assert_eq!(gate.analysis_result, "limited");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Mixed: one demonstrated sensor finding + one evidence gap. The finding
    /// makes the gate `fail` (not all reasons are evidence-unavailable).
    #[test]
    fn gate_outcome_sensor_finding_overrides_inconclusive_when_mixed() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut clippy = sensor_plan("cargo-clippy", "cargo-clippy", false);
        clippy.required = true;
        let mut audit = sensor_plan("cargo-audit", "cargo-audit", false);
        audit.required = true;
        let plan = test_plan(vec![clippy, audit]);
        let issues = vec![
            SensorEvidenceIssue {
                sensor: "cargo-audit".to_owned(),
                status: "missing".to_owned(),
                reason: "sensor not installed".to_owned(),
                exit_code: None,
                timed_out: false,
            },
            SensorEvidenceIssue {
                sensor: "cargo-clippy".to_owned(),
                status: "failed".to_owned(),
                reason: "clippy lint (exit 101)".to_owned(),
                exit_code: Some(101),
                timed_out: false,
            },
        ];
        let terminal_state = test_terminal_state("needs-reviewer-attention");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        // Two reasons: one evidence-gap (missing), one finding (failed).
        assert_eq!(gate.reasons.len(), 2);
        assert_eq!(
            gate.conclusion, "fail",
            "a demonstrated finding among mixed reasons must fail the gate"
        );
        assert!(
            gate.reasons
                .iter()
                .any(|r| r.kind == "sensor-finding" && r.id == "cargo-clippy")
        );
        assert!(
            gate.reasons
                .iter()
                .any(|r| r.kind == "required-sensor" && r.id == "cargo-audit")
        );
    }

    #[test]
    fn gate_outcome_keeps_missing_model_evidence_advisory() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(vec![sensor_plan("ripr", "ripr", true)]);
        let sensor_issues = vec![SensorEvidenceIssue {
            sensor: "ripr".to_owned(),
            status: "missing".to_owned(),
            reason: "command not found".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let model_issues = vec![ModelEvidenceIssue {
            lane: "tests-oracle".to_owned(),
            provider: "minimax".to_owned(),
            model: "MiniMax-M3".to_owned(),
            endpoint_kind: "anthropic-messages".to_owned(),
            status: "missing_key".to_owned(),
            reason: "no provider key configured".to_owned(),
        }];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            missing_or_failed_sensor_evidence: &sensor_issues,
            missing_or_failed_model_evidence: &model_issues,
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "pass");
        assert_eq!(gate.evidence_gaps_blocking, 0);
        assert_eq!(gate.evidence_gaps_advisory, 2);
        assert!(gate.reasons.is_empty());
    }

    #[test]
    fn gate_outcome_fail_reasons_always_carry_receipts() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut required_actionlint = sensor_plan("actionlint", "actionlint", false);
        required_actionlint.required = true;
        let plan = test_plan(vec![required_actionlint]);
        let request = required_policy_proof_request("proof-0000-cargocheck");
        let mut receipt = test_proof_receipt("head_failed", "failed");
        receipt.request_ids = vec![request.id.clone()];
        let issues = vec![SensorEvidenceIssue {
            sensor: "actionlint".to_owned(),
            status: "failed".to_owned(),
            reason: "exit 1".to_owned(),
            exit_code: None,
            timed_out: false,
        }];
        let terminal_state = test_terminal_state("failed-to-review");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: std::slice::from_ref(&request),
            proof_receipts: std::slice::from_ref(&receipt),
            missing_or_failed_sensor_evidence: &issues,
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.reasons.len(), 2);
        for reason in &gate.reasons {
            assert!(!reason.receipt.trim().is_empty(), "reason {}", reason.id);
        }
        assert!(
            gate.reasons.iter().all(|reason| reason.kind != "internal"),
            "specific reasons must replace the internal fallback"
        );
    }

    fn tool_gate_entry(
        tool: &str,
        outcome: &str,
        evaluated: bool,
        required: bool,
    ) -> ToolGateOutcomeEntry {
        ToolGateOutcomeEntry {
            schema: "ub-review.tool_gate_outcome.v1",
            tool: tool.to_owned(),
            policy: crate::ToolGatePolicy {
                scope: Some("on-diff".to_owned()),
                max_new_unsuppressed: Some(0),
            },
            required,
            planned_run: outcome != "not_evaluated",
            sensor_status: "ok".to_owned(),
            sensor_reason: "tool gate fixture".to_owned(),
            sensor_receipt_path: format!("sensors/{tool}/ub-review-sensor-status.json"),
            status_source: "tool-status.json",
            outcome: outcome.to_owned(),
            evaluated,
            reason: match outcome {
                "failed" => "new_unsuppressed=3 exceeds configured maximum 0".to_owned(),
                "passed" => "new_unsuppressed=0 is within configured maximum 0".to_owned(),
                other => format!("tool gate fixture outcome `{other}`"),
            },
            metrics: ToolGateOutcomeMetrics {
                new_unsuppressed: evaluated.then_some(if outcome == "failed" { 3 } else { 0 }),
            },
            source_artifacts: vec![
                format!("sensors/{tool}/ub-review-sensor-status.json"),
                "tool-status.json".to_owned(),
            ],
            packet_policy: "gate-only",
            gate_policy: "trust-affecting",
        }
    }

    #[test]
    fn gate_outcome_counts_tool_gates_and_fails_on_threshold_failure() {
        // review-byok on purpose: a configured [tools.*.gate] threshold is
        // repo policy, so the recorded verdict is mode-independent and only
        // the exit decision follows fail-on-gate.
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let entries = vec![
            tool_gate_entry("ripr", "passed", true, true),
            tool_gate_entry("unsafe-review", "failed", true, false),
            tool_gate_entry("semgrep", "not_evaluated", false, false),
        ];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &entries,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.tool_gates.evaluated, 2);
        assert_eq!(gate.tool_gates.passed, 1);
        assert_eq!(gate.tool_gates.failed, 1);
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "tool-gate");
        assert_eq!(gate.reasons[0].id, "unsafe-review");
        assert_eq!(
            gate.reasons[0].receipt,
            "review/tool-gate-outcomes.json#unsafe-review"
        );
        assert!(
            gate.reasons[0]
                .detail
                .contains("exceeds configured maximum"),
            "detail: {}",
            gate.reasons[0].detail
        );
        assert!(
            gate.reasons[0]
                .next_action
                .as_deref()
                .is_some_and(|action| action.contains("new_unsuppressed <= 0")),
            "next_action: {:?}",
            gate.reasons[0].next_action
        );
    }

    #[test]
    fn gate_outcome_keeps_unevaluated_tool_gates_non_blocking_by_default() {
        // Non-required tools whose triggers never matched, and gates without
        // evidence, must not redden the gate unless repo policy opts in.
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let entries = vec![
            tool_gate_entry("semgrep", "not_evaluated", false, false),
            tool_gate_entry("ripr", "missing_evidence", false, false),
            tool_gate_entry("unsafe-review", "missing_evidence", false, true),
        ];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &entries,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "pass");
        assert_eq!(gate.tool_gates.evaluated, 0);
        assert_eq!(gate.tool_gates.passed, 0);
        assert_eq!(gate.tool_gates.failed, 0);
        assert!(gate.reasons.is_empty());
    }

    #[test]
    fn gate_outcome_blocks_missing_tool_gate_evidence_only_when_policy_opts_in() {
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let mut config = Config::default();
        config.gate.blocking.tool_gate_missing_evidence = true;
        let entries = vec![
            tool_gate_entry("ripr", "missing_evidence", false, true),
            tool_gate_entry("semgrep", "missing_evidence", false, false),
        ];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &entries,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        // Only the required tool blocks; the non-required gap stays advisory
        // even with the policy flag on.
        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "blocking-finding");
        assert_eq!(gate.reasons[0].id, "ripr");
        assert_eq!(
            gate.reasons[0].receipt,
            "review/tool-gate-outcomes.json#ripr"
        );
    }

    fn gated_tool_status_entry(tool: &str, required: bool, status: &str) -> crate::ToolStatusEntry {
        crate::ToolStatusEntry {
            id: tool.to_owned(),
            class: ToolClass::Static,
            command: tool.to_owned(),
            required_if: crate::Trigger::Diff,
            required,
            required_reason: "tool gate fixture".to_owned(),
            runtime_profile: "gh-runner".to_owned(),
            planned_run: true,
            timeout_sec: 120,
            artifact_budget_mb: 64,
            requires_lease: false,
            phase: crate::SensorPhase::Fast,
            status: status.to_owned(),
            reason: format!("sensor fixture status `{status}`"),
            exit_code: Some(if status == "ok" { 0 } else { 101 }),
            timed_out: status == "timed_out",
            gate: Some(crate::ToolGatePolicy {
                scope: Some("on-diff".to_owned()),
                max_new_unsuppressed: Some(0),
            }),
            artifact_paths: vec![format!("sensors/{tool}/ub-review-sensor-status.json")],
        }
    }

    #[test]
    fn tool_gate_outcome_classifies_sensor_crash_as_missing_evidence() -> Result<()> {
        // A sensor that crashed or timed out never evaluated the threshold:
        // the outcome is missing evidence, never an evaluated `failed`.
        let temp = tempfile::tempdir()?;
        let tool = crate::ToolPolicy {
            id: "ripr".to_owned(),
            ..crate::ToolPolicy::default()
        };
        let policy = crate::ToolGatePolicy {
            scope: Some("on-diff".to_owned()),
            max_new_unsuppressed: Some(0),
        };
        for status in ["failed", "timed_out"] {
            let status_entry = gated_tool_status_entry("ripr", false, status);
            let outcome = crate::tool_gate_outcome_entry(
                temp.path(),
                &tool,
                policy.clone(),
                Some(&status_entry),
            );
            assert_eq!(
                outcome.outcome, "missing_evidence",
                "sensor status {status}"
            );
            assert!(!outcome.evaluated, "sensor status {status}");
            assert_eq!(outcome.metrics.new_unsuppressed, None);
            assert!(
                outcome.reason.contains("could not be evaluated"),
                "reason must say the threshold was never evaluated: {}",
                outcome.reason
            );
            assert!(
                outcome.reason.contains(status),
                "reason must name the sensor status: {}",
                outcome.reason
            );
        }
        Ok(())
    }

    #[test]
    fn gate_outcome_keeps_sensor_crash_advisory_unless_required_and_opted_in() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let tool = crate::ToolPolicy {
            id: "ripr".to_owned(),
            ..crate::ToolPolicy::default()
        };
        let policy = crate::ToolGatePolicy {
            scope: Some("on-diff".to_owned()),
            max_new_unsuppressed: Some(0),
        };
        let terminal_state = test_terminal_state("sufficient");
        let mut opted_in = Config::default();
        opted_in.gate.blocking.tool_gate_missing_evidence = true;

        // A crashed sensor on a gated NON-required tool never blocks, with
        // or without the missing-evidence opt-in.
        let non_required_status = gated_tool_status_entry("ripr", false, "failed");
        let non_required_entry = crate::tool_gate_outcome_entry(
            temp.path(),
            &tool,
            policy.clone(),
            Some(&non_required_status),
        );
        for config in [&Config::default(), &opted_in] {
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config,
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: &[],
                proof_receipts: &[],
                tool_gate_outcomes: std::slice::from_ref(&non_required_entry),
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });
            assert_eq!(gate.conclusion, "pass");
            assert_eq!(gate.tool_gates.failed, 0);
            assert!(gate.reasons.is_empty());
        }

        // A crashed sensor on a gated REQUIRED tool blocks only through the
        // [gate.blocking] tool_gate_missing_evidence opt-in.
        let required_status = gated_tool_status_entry("ripr", true, "timed_out");
        let required_entry = crate::tool_gate_outcome_entry(
            temp.path(),
            &tool,
            policy.clone(),
            Some(&required_status),
        );
        let default_gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: std::slice::from_ref(&required_entry),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(default_gate.conclusion, "pass");
        assert!(default_gate.reasons.is_empty());
        let opted_in_gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &opted_in,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: std::slice::from_ref(&required_entry),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(opted_in_gate.conclusion, "fail");
        assert_eq!(opted_in_gate.reasons.len(), 1);
        assert_eq!(opted_in_gate.reasons[0].kind, "blocking-finding");
        assert_eq!(opted_in_gate.reasons[0].id, "ripr");
        assert_eq!(
            opted_in_gate.reasons[0].receipt,
            "review/tool-gate-outcomes.json#ripr"
        );
        Ok(())
    }

    #[test]
    fn gate_outcome_blocks_evaluated_exceeded_threshold_with_receipt() -> Result<()> {
        // An ok sensor whose gate-decision receipt exceeds the configured
        // threshold is the one unconditionally-blocking tool-gate case.
        let temp = tempfile::tempdir()?;
        fs::create_dir_all(temp.path().join("sensors/ripr"))?;
        fs::write(
            temp.path().join("sensors/ripr/gate-decision.json"),
            br#"{"new_unsuppressed":3}"#,
        )?;
        let tool = crate::ToolPolicy {
            id: "ripr".to_owned(),
            ..crate::ToolPolicy::default()
        };
        let policy = crate::ToolGatePolicy {
            scope: Some("on-diff".to_owned()),
            max_new_unsuppressed: Some(0),
        };
        let status_entry = gated_tool_status_entry("ripr", false, "ok");
        let entry = crate::tool_gate_outcome_entry(temp.path(), &tool, policy, Some(&status_entry));
        assert_eq!(entry.outcome, "failed");
        assert!(entry.evaluated);
        assert_eq!(entry.metrics.new_unsuppressed, Some(3));

        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let terminal_state = test_terminal_state("sufficient");
        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: std::slice::from_ref(&entry),
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.tool_gates.failed, 1);
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "tool-gate");
        assert_eq!(
            gate.reasons[0].receipt,
            "review/tool-gate-outcomes.json#ripr"
        );
        let next_action = gate.reasons[0].next_action.as_deref().unwrap_or("");
        assert!(
            next_action.contains("sensors/ripr/exposure-gaps.json"),
            "next_action: {next_action}"
        );
        assert!(
            next_action.contains("new_unsuppressed <= 0"),
            "next_action: {next_action}"
        );
        Ok(())
    }

    #[test]
    fn serialized_gate_distinguishes_required_detective_and_advisory_tool_evidence() -> Result<()> {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let mut terminal = test_terminal_state("sufficient");
        terminal.model_mode = "off".to_owned();
        terminal.model_lanes = 0;
        terminal.usable_model_lanes = 0;

        let cases = [
            (
                "required",
                true,
                true,
                true,
                None,
                Some("missing_evidence"),
                "inconclusive",
                "not_proven",
                Some(("required-sensor", "review/terminal_state.json")),
            ),
            (
                "detective selected",
                false,
                true,
                true,
                Some("ok"),
                Some("failed"),
                "fail",
                "finding",
                Some(("tool-gate", "review/tool-gate-outcomes.json#ripr")),
            ),
            (
                "detective unselected",
                false,
                false,
                true,
                Some("ok"),
                Some("not_evaluated"),
                "pass",
                "pass",
                None,
            ),
            (
                "advisory",
                false,
                true,
                false,
                Some("ok"),
                None,
                "pass",
                "pass",
                None,
            ),
        ];
        for (
            case,
            required,
            selected,
            gated,
            status,
            outcome,
            conclusion,
            result,
            expected_reason,
        ) in cases
        {
            let temp = tempfile::tempdir()?;
            let gate_policy = gated.then(|| ToolGatePolicy {
                scope: Some("on-diff".to_owned()),
                max_new_unsuppressed: Some(0),
            });
            let mut sensor = sensor_plan("ripr", "ripr", selected);
            sensor.required = required;
            sensor.gate = gate_policy.clone();
            if let Some(status) = status {
                write_sensor_status(
                    temp.path(),
                    &sensor,
                    SensorStatusWrite {
                        status,
                        argv: &[],
                        duration_ms: 0,
                        reason: "fixture",
                        exit_code: (status == "ok").then_some(0),
                        timed_out: false,
                    },
                )?;
                // The unselected case carries stale success and threshold
                // receipts. All completed receipts use the same over-limit count.
                fs::write(
                    temp.path().join("sensors/ripr/gate-decision.json"),
                    br#"{"new_unsuppressed":3}"#,
                )?;
            }
            let mut plan = test_plan(vec![sensor]);
            plan.lanes.clear();
            let mut config = Config::default();
            config.tools.clear();
            config.tools.insert(
                "ripr".to_owned(),
                ToolPolicy {
                    id: "ripr".to_owned(),
                    gate: gate_policy,
                    ..ToolPolicy::default()
                },
            );
            let tool_gates = write_tool_status_artifacts(
                temp.path(),
                &config,
                config.selected_profile()?,
                &plan,
            )?;
            let sensor_issues = collect_sensor_evidence_issues(temp.path(), &plan);
            let gate = serde_json::to_value(build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &config,
                plan: &plan,
                terminal_state: &terminal,
                proof_requests: &[],
                proof_receipts: &[],
                tool_gate_outcomes: &tool_gates.outcomes,
                missing_or_failed_sensor_evidence: &sensor_issues,
                missing_or_failed_model_evidence: &[],
                reporter_gate: ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            }))?;

            assert_eq!(gate["conclusion"], conclusion, "{case}");
            assert_eq!(gate["gate_result"], result, "{case}");
            assert_eq!(
                gate["sensor_coverage"]["required_total"],
                usize::from(required),
                "{case}"
            );
            assert_eq!(
                gate["evidence_gaps_blocking"],
                usize::from(required),
                "{case}"
            );
            assert_eq!(
                gate["tool_gates"]["evaluated"],
                usize::from(outcome == Some("failed")),
                "{case}"
            );
            assert_eq!(
                tool_gates
                    .outcomes
                    .first()
                    .map(|entry| entry.outcome.as_str()),
                outcome,
                "{case}"
            );
            assert_eq!(
                gate["reasons"].as_array().map(Vec::len),
                Some(usize::from(expected_reason.is_some())),
                "{case}"
            );
            if let Some((kind, receipt)) = expected_reason {
                assert_eq!(gate["reasons"][0]["kind"], kind, "{case}");
                assert_eq!(gate["reasons"][0]["id"], "ripr", "{case}");
                assert_eq!(gate["reasons"][0]["receipt"], receipt, "{case}");
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_impact_mode_fails_gate_with_effective_config_receipt() -> anyhow::Result<()> {
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let config = Config::from_toml_with_policy_receipts("[impact]\nmode = \"acitve\"\n")?;
        anyhow::ensure!(config.impact.resolved_mode() == "shadow");
        anyhow::ensure!(config.policy_errors.len() == 1);
        let policy_error = config
            .policy_errors
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing invalid impact mode receipt"))?;
        anyhow::ensure!(policy_error.section == "impact.mode");
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        anyhow::ensure!(gate.conclusion == "fail");
        anyhow::ensure!(gate.reasons.len() == 1);
        let reason = gate
            .reasons
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing invalid impact mode gate reason"))?;
        anyhow::ensure!(reason.kind == "policy");
        anyhow::ensure!(reason.id == "impact.mode");
        anyhow::ensure!(reason.detail.contains("acitve"));
        anyhow::ensure!(reason.receipt == "effective-config.json");
        Ok(())
    }

    /// Rejected provider payloads must fail the gate without leaking into the
    /// serialized gate reasons the run publishes (#1427).
    #[test]
    fn invalid_provider_shape_fails_gate_without_serializing_payload() -> anyhow::Result<()> {
        let canary = "sk-SYNTHETIC-PRIVATE-CANARY";
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let config = Config::from_toml_with_policy_receipts(&format!(
            "[providers]\npolicy = \"{canary}\"\nminimax = [{{ private_payload = \"{canary}\" }}]\n"
        ))?;
        anyhow::ensure!(config.policy_errors.len() == 2);
        anyhow::ensure!(
            config
                .policy_errors
                .iter()
                .all(|error| !error.detail.contains(canary))
        );
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        // The policy failure itself is not weakened: both receipts block.
        anyhow::ensure!(gate.conclusion == "fail");
        anyhow::ensure!(gate.reasons.len() == 2);
        anyhow::ensure!(gate.reasons.iter().all(|reason| reason.kind == "policy"
            && reason.id.starts_with("providers")
            && reason.receipt == "effective-config.json"));
        anyhow::ensure!(!serde_json::to_string(&gate)?.contains(canary));
        Ok(())
    }

    fn check_loaded_tool_gate_fallback(id: &str) -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        // Built-in RIPR has no default gate; repository configuration opts
        // into its threshold. An empty override is still distinct from None.
        let fallback = None;
        // Expected gates are literal consumer contracts, not derived from the
        // sanitizer or from another loaded configuration.
        let cases = [
            (
                "unsupported scope",
                Some("scope = 'repo-wide'"),
                fallback,
                vec![".scope"],
            ),
            (
                "bad scope and threshold",
                Some("scope = 'repo-wide'\nmax_new_unsuppressed = 'bad'"),
                fallback,
                vec!["", ".scope"],
            ),
            (
                "bad scope and unknown key",
                Some("scope = 'repo-wide'\nunknown = true"),
                fallback,
                vec!["", ".scope"],
            ),
            (
                "invalid types",
                Some("scope = 7\nmax_new_unsuppressed = 'bad'"),
                fallback,
                vec!["", ""],
            ),
            (
                "valid threshold",
                Some("scope = 'repo-wide'\nmax_new_unsuppressed = 4"),
                Some((None, Some(4))),
                vec![".scope"],
            ),
            (
                "valid scope",
                Some("scope = 'on-diff'\nmax_new_unsuppressed = 'bad'"),
                Some((Some("on-diff"), None)),
                vec![""],
            ),
            ("explicit empty", Some(""), Some((None, None)), vec![]),
            ("omitted", None, fallback, vec![]),
            (
                "zero with unknown sibling",
                Some("scope = 'on-diff'\nmax_new_unsuppressed = 0\nunknown = true"),
                Some((Some("on-diff"), Some(0))),
                vec![""],
            ),
            (
                "nonzero with unknown sibling",
                Some("max_new_unsuppressed = 5\nunknown = true"),
                Some((None, Some(5))),
                vec![""],
            ),
        ];
        for (name, fields, expected_gate, error_suffixes) in cases {
            let mut text = format!("[tools.{id}]\nenabled = true\n");
            if let Some(fields) = fields {
                text.push_str(&format!("[tools.{id}.gate]\n{fields}\n"));
            }
            std::fs::write(&path, text)?;
            let config = Config::load_or_default(&path, Some("gh-runner"))?;
            let policy = config
                .tools
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("missing {id}"))?;
            if id == "ripr" {
                assert_eq!(policy.id, "ripr");
                assert_eq!(policy.command, "ripr");
                assert_eq!(policy.timeout_sec, 240);
                assert_eq!(policy.weight, 3);
            }
            assert_eq!(
                policy
                    .gate
                    .as_ref()
                    .map(|gate| (gate.scope.as_deref(), gate.max_new_unsuppressed)),
                expected_gate,
                "{id}: {name}"
            );
            let expected_sections = error_suffixes
                .iter()
                .map(|suffix| format!("tools.{id}.gate{suffix}"))
                .collect::<Vec<_>>();
            let mut actual_sections = config
                .policy_errors
                .iter()
                .map(|error| error.section.clone())
                .collect::<Vec<_>>();
            actual_sections.sort();
            assert_eq!(actual_sections, expected_sections, "{id}: {name}");

            let args = test_run_args(temp.path().join("out"));
            let plan = test_plan(Vec::new());
            let terminal_state = test_terminal_state("sufficient");
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &config,
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: &[],
                proof_receipts: &[],
                tool_gate_outcomes: &[],
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });
            let invalid = !expected_sections.is_empty();
            assert_eq!(gate.revision, None, "{id}: {name}");
            // Keep this a policy-only control: unrelated advisory evidence
            // must not silently enter the fixture while its verdict stays put.
            assert_eq!(gate.evidence_gaps_blocking, 0, "{id}: {name}");
            assert_eq!(gate.evidence_gaps_advisory, 0, "{id}: {name}");
            assert_eq!(gate.tool_gates.evaluated, 0, "{id}: {name}");
            assert_eq!(gate.tool_gates.passed, 0, "{id}: {name}");
            assert_eq!(gate.tool_gates.failed, 0, "{id}: {name}");
            assert!(gate.planner_required_proofs.is_none(), "{id}: {name}");
            assert_eq!(
                gate.conclusion,
                if invalid { "fail" } else { "pass" },
                "{id}: {name}"
            );
            assert_eq!(gate.reasons.len(), expected_sections.len(), "{id}: {name}");
            for (reason, error) in gate.reasons.iter().zip(&config.policy_errors) {
                assert_eq!(reason.kind, "policy");
                assert_eq!(reason.id, error.section);
                assert_eq!(reason.detail, error.detail);
                assert_eq!(reason.receipt, "effective-config.json");
            }
            let completion = RunCompletion {
                gate_conclusion: gate.conclusion,
                fail_on_gate: true,
                run_dir: temp.path().join("out"),
            };
            assert_eq!(
                run_gate_failure_message(&completion).is_some(),
                invalid,
                "{id}: {name}"
            );
        }
        Ok(())
    }

    #[test]
    fn loaded_tool_gate_fallback_custom() -> Result<()> {
        check_loaded_tool_gate_fallback("custom")
    }

    #[test]
    fn loaded_tool_gate_fallback_ripr() -> Result<()> {
        check_loaded_tool_gate_fallback("ripr")
    }

    #[test]
    fn invalid_sensor_phase_fails_gate_with_policy_diagnostic() -> anyhow::Result<()> {
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        for value in ["\"phase-sentinel\"", "{ token = \"phase-sentinel\" }"] {
            let config = Config::from_toml_with_policy_receipts(&format!(
                "[tools.cargo-fmt]\nclass = \"build\"\nphase = {value}\n",
            ))?;
            let terminal_state = test_terminal_state("sufficient");
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &config,
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: &[],
                proof_receipts: &[],
                tool_gate_outcomes: &[],
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });
            anyhow::ensure!(config.policy_errors.len() == 1);
            anyhow::ensure!(gate.conclusion == "fail");
            anyhow::ensure!(gate.reasons.len() == 1);
            let reason = &gate.reasons[0];
            anyhow::ensure!(reason.kind == "policy");
            anyhow::ensure!(reason.id == "tools.cargo-fmt.phase");
            anyhow::ensure!(reason.detail == config.policy_errors[0].detail);
            anyhow::ensure!(reason.detail.contains("expected `fast` or `late`"));
            anyhow::ensure!(!reason.detail.contains("phase-sentinel"));
            anyhow::ensure!(reason.receipt == "effective-config.json");
        }
        Ok(())
    }

    #[test]
    fn gate_outcome_blocks_unproven_required_proof_only_when_policy_opts_in() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut config = Config::default();
        config.gate.blocking.required_proof_unproven = true;
        let missing_receipt_request = required_policy_proof_request("proof-0000-cargocheck");
        let mut skipped_request = required_policy_proof_request("proof-0001-cargoclippy");
        skipped_request.requested_by = vec![
            "intelligent-ci-policy".to_owned(),
            "proof-policy:cargo-clippy".to_owned(),
        ];
        let mut skipped_receipt = test_proof_receipt("skipped_budget", "skipped");
        skipped_receipt.id = "proof-receipt-budget".to_owned();
        skipped_receipt.request_ids = vec![skipped_request.id.clone()];
        let requests = vec![missing_receipt_request, skipped_request];
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &requests,
            proof_receipts: std::slice::from_ref(&skipped_receipt),
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.required_proof.matched, 2);
        assert_eq!(gate.required_proof.skipped, 2);
        assert_eq!(gate.required_proof.failed, 0);
        assert_eq!(gate.reasons.len(), 2);
        for reason in &gate.reasons {
            assert_eq!(reason.kind, "blocking-finding");
        }
        assert_eq!(gate.reasons[0].id, "cargo-check");
        assert_eq!(gate.reasons[0].receipt, "review/proof_requests.json");
        assert_eq!(gate.reasons[1].id, "cargo-clippy");
        assert_eq!(
            gate.reasons[1].receipt,
            "review/proof_receipts.json#proof-receipt-budget"
        );
    }

    #[test]
    fn review_forward_uses_exact_reporter_receipt_and_verdict() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut config = Config::default();
        config.gate.review_forward = true;
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Verdict {
                verdict: crate::ReporterVerdict::ChangesRequested,
                receipt: "review/threads/reporter/turn-001.json".to_owned(),
            },
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(gate.conclusion, "fail");
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "reporter-verdict");
        assert_eq!(gate.reasons[0].id, "reporter-changes-requested");
        assert_eq!(
            gate.reasons[0].receipt,
            "review/threads/reporter/turn-001.json"
        );
    }

    #[test]
    fn reporter_verdicts_respect_review_forward_and_evidence_semantics() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let terminal_state = test_terminal_state("sufficient");
        let receipt = "review/threads/reporter/turn-001.json";

        for (review_forward, verdict, expected_conclusion, expected_reason) in [
            (
                false,
                crate::ReporterVerdict::ChangesRequested,
                "pass",
                None,
            ),
            (true, crate::ReporterVerdict::Clear, "pass", None),
            (
                true,
                crate::ReporterVerdict::Uncertain,
                "inconclusive",
                Some(("reporter-evidence", "reporter-uncertain")),
            ),
            (
                true,
                crate::ReporterVerdict::None,
                "inconclusive",
                Some(("reporter-evidence", "reporter-verdict-missing")),
            ),
        ] {
            let mut config = Config::default();
            config.gate.review_forward = review_forward;
            let gate = build_gate_outcome(GateOutcomeInput {
                args: &args,
                config: &config,
                plan: &plan,
                terminal_state: &terminal_state,
                proof_requests: &[],
                proof_receipts: &[],
                tool_gate_outcomes: &[],
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Verdict {
                    verdict,
                    receipt: receipt.to_owned(),
                },
                planner_portfolio: None,
                admitted_revision: None,
            });
            assert_eq!(gate.conclusion, expected_conclusion);
            match expected_reason {
                Some((kind, id)) => {
                    assert_eq!(gate.reasons.len(), 1);
                    assert_eq!(gate.reasons[0].kind, kind);
                    assert_eq!(gate.reasons[0].id, id);
                    assert_eq!(gate.reasons[0].receipt, receipt);
                }
                None => assert!(gate.reasons.is_empty()),
            }
        }

        let mut config = Config::default();
        config.gate.review_forward = true;
        let absent = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(absent.conclusion, "inconclusive");
        assert_eq!(absent.reasons.len(), 1);
        assert_eq!(absent.reasons[0].id, "reporter-absent");
    }

    #[test]
    fn review_forward_stale_reporter_is_inconclusive_not_silent() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut config = Config::default();
        config.gate.review_forward = true;
        let terminal_state = test_terminal_state("sufficient");

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Unusable {
                kind: "reporter-stale-head".to_owned(),
                detail: "latest reporter turn is bound to head `old`, not current head `new`"
                    .to_owned(),
                receipt: "review/threads/reporter/turn-001.json".to_owned(),
            },
            planner_portfolio: None,
            admitted_revision: None,
        });
        assert_eq!(gate.conclusion, "inconclusive");
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "reporter-evidence");
        assert_eq!(gate.reasons[0].id, "reporter-stale-head");
        assert_eq!(
            gate.reasons[0].receipt,
            "review/threads/reporter/turn-001.json"
        );
    }

    #[test]
    fn review_forward_coordination_failure_is_exact_inconclusive() {
        let mut args = test_run_args(Path::new("target/ub-review").to_path_buf());
        args.mode = RunMode::IntelligentCi;
        let plan = test_plan(Vec::new());
        let mut config = Config::default();
        config.gate.review_forward = true;
        let terminal_state = test_terminal_state("sufficient");
        let receipt = "review/threads/reporter/thread.json";

        let gate = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &config,
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts: &[],
            tool_gate_outcomes: &[],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Unusable {
                kind: "reporter-malformed".to_owned(),
                detail: "reporter coordination failed before authority commit".to_owned(),
                receipt: receipt.to_owned(),
            },
            planner_portfolio: None,
            admitted_revision: None,
        });

        assert_eq!(gate.conclusion, "inconclusive");
        assert_eq!(gate.reasons.len(), 1);
        assert_eq!(gate.reasons[0].kind, "reporter-evidence");
        assert_eq!(gate.reasons[0].id, "reporter-malformed");
        assert_eq!(gate.reasons[0].receipt, receipt);
    }
    /// The lane-#4271 portfolio decision shape: one required task deferred
    /// by safe wind-down, verbatim from the run 34767347247 artifact.
    fn deferred_required_portfolio_task(required: bool) -> PlannerPortfolioTask {
        PlannerPortfolioTask {
            task_id: "proof-red-green-b27777653387".to_owned(),
            kind: "focused-red-green".to_owned(),
            status: "deferred_by_safe_wind_down".to_owned(),
            reason: "required floor could not fit inside the remaining safe proof budget"
                .to_owned(),
            required,
            request_ids: vec![
                "proof-intent-c763f38728d999cd".to_owned(),
                "proof-intent-48940c2f9ea4a58c".to_owned(),
            ],
            receipt_ids: Vec::new(),
        }
    }

    fn planner_revision() -> RevisionRef {
        RevisionRef {
            digest: "a".repeat(64),
            semantics: "merge_result".to_owned(),
            reviewed_commit: "b".repeat(40),
        }
    }

    /// A run receipt sharing the required task's request id. The caller
    /// stamps the revision and patch mode to select the eligibility leg.
    fn planner_task_receipt(result: &str, command_status: &str) -> ProofReceipt {
        let mut receipt = test_proof_receipt(result, command_status);
        receipt.request_ids = vec!["proof-intent-48940c2f9ea4a58c".to_owned()];
        receipt
    }

    fn planner_gate(
        portfolio: Option<PlannerPortfolioSnapshot>,
        proof_receipts: &[ProofReceipt],
        admitted_revision: Option<&RevisionRef>,
    ) -> GateOutcome {
        let args = test_run_args(Path::new("target/ub-review").to_path_buf());
        let plan = test_plan(Vec::new());
        let terminal_state = test_terminal_state("sufficient");
        let outcome = build_gate_outcome(GateOutcomeInput {
            args: &args,
            config: &Config::default(),
            tool_gate_outcomes: &[],
            plan: &plan,
            terminal_state: &terminal_state,
            proof_requests: &[],
            proof_receipts,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            reporter_gate: crate::ReporterGateInput::Absent,
            planner_portfolio: portfolio,
            admitted_revision,
        });
        assert_eq!(outcome.revision.as_ref(), admitted_revision);
        outcome
    }

    fn required_portfolio() -> PlannerPortfolioSnapshot {
        PlannerPortfolioSnapshot {
            decisions: vec![deferred_required_portfolio_task(true)],
        }
    }

    /// F1 required-over-budget: the deferred required obligation is
    /// retained with its verbatim reason and receipt absence, the truth
    /// records it, and enforcement stays advisory (`pass`, no blocking
    /// reasons) under default policy.
    #[test]
    fn deferred_required_planner_proof_is_retained_advisory() -> Result<()> {
        let gate = planner_gate(Some(required_portfolio()), &[], Some(&planner_revision()));
        let accounting = gate
            .planner_required_proofs
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("expected planner_required_proofs"))?;
        assert_eq!(accounting.total, 1);
        assert_eq!(accounting.proven, 0);
        assert_eq!(accounting.unproven, 1);
        assert_eq!(accounting.gate_required_requests, 0);
        assert!(
            accounting.denominator.contains("distinct"),
            "{}",
            accounting.denominator
        );
        let unproven = accounting
            .unproven_tasks
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one unproven task"))?;
        assert_eq!(unproven.task_id, "proof-red-green-b27777653387");
        assert_eq!(unproven.kind, "focused-red-green");
        assert_eq!(unproven.status, "deferred_by_safe_wind_down");
        assert_eq!(
            unproven.reason,
            "required floor could not fit inside the remaining safe proof budget"
        );
        assert_eq!(
            unproven.request_ids,
            vec![
                "proof-intent-c763f38728d999cd".to_owned(),
                "proof-intent-48940c2f9ea4a58c".to_owned(),
            ]
        );
        assert!(unproven.receipt_ids.is_empty());
        assert!(!unproven.receipts_present);
        assert!(
            gate.not_proven_reasons
                .iter()
                .any(|reason| reason.starts_with("required-planner-proof:")),
            "{:?}",
            gate.not_proven_reasons
        );
        assert_eq!(gate.analysis_result, "not_proven");
        assert_eq!(gate.gate_result, "not_proven");
        assert_eq!(gate.conclusion, "pass");
        assert!(gate.reasons.is_empty());
        Ok(())
    }

    /// F2 optional-deferral: an optional deferred task never enters the
    /// planner-required denominator and produces no not_proven reason.
    #[test]
    fn optional_deferred_planner_proof_stays_out_of_accounting() {
        let portfolio = PlannerPortfolioSnapshot {
            decisions: vec![deferred_required_portfolio_task(false)],
        };
        let accounting =
            build_planner_required_proof_accounting(&portfolio, &[], 0, Some(&planner_revision()));
        assert_eq!(accounting.total, 0);
        assert_eq!(accounting.proven, 0);
        assert_eq!(accounting.unproven, 0);
        assert!(accounting.unproven_tasks.is_empty());
        let gate = planner_gate(Some(portfolio), &[], Some(&planner_revision()));
        assert!(
            gate.not_proven_reasons
                .iter()
                .all(|reason| !reason.starts_with("required-planner-proof:")),
            "{:?}",
            gate.not_proven_reasons
        );
        assert_eq!(gate.conclusion, "pass");
    }

    /// F3 required-with-matching-receipt: a receipt sharing a request id
    /// with the required task proves the obligation; no planner
    /// not_proven reason is recorded.
    #[test]
    fn required_planner_proof_with_matching_receipt_is_proven() -> Result<()> {
        let mut receipt = planner_task_receipt("head_passed", "passed");
        receipt.revision = Some(planner_revision());
        receipt.test_patch_mode = "base-plus-tests".to_owned();
        let gate = planner_gate(
            Some(required_portfolio()),
            std::slice::from_ref(&receipt),
            Some(&planner_revision()),
        );
        let accounting = gate
            .planner_required_proofs
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("expected planner_required_proofs"))?;
        assert_eq!(accounting.total, 1);
        assert_eq!(accounting.proven, 1);
        assert_eq!(accounting.unproven, 0);
        assert!(accounting.unproven_tasks.is_empty());
        assert!(
            gate.not_proven_reasons
                .iter()
                .all(|reason| !reason.starts_with("required-planner-proof:")),
            "{:?}",
            gate.not_proven_reasons
        );
        Ok(())
    }

    /// F4 unrelated-passing-receipt: a passing receipt with disjoint
    /// request ids must NOT satisfy the required obligation, and the
    /// rendered summary must retain the absence without claiming
    /// satisfaction anywhere.
    #[test]
    fn disjoint_passing_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        let mut receipt = test_proof_receipt("head_passed", "passed");
        receipt.request_ids = vec!["proof-head-0ba40f9b6328".to_owned()];
        receipt.revision = Some(planner_revision());
        receipt.test_patch_mode = "base-plus-tests".to_owned();
        let gate = planner_gate(
            Some(required_portfolio()),
            std::slice::from_ref(&receipt),
            Some(&planner_revision()),
        );
        let accounting = gate
            .planner_required_proofs
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("expected planner_required_proofs"))?;
        assert_eq!(accounting.total, 1);
        assert_eq!(accounting.proven, 0);
        assert_eq!(accounting.unproven, 1);
        assert!(!accounting.unproven_tasks[0].receipts_present);
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        std::fs::create_dir_all(out.join("review"))?;
        std::fs::write(out.join("review/metrics.json"), "{}")?;
        std::fs::write(
            out.join("review/gate_outcome.json"),
            serde_json::to_vec_pretty(&gate)?,
        )?;
        crate::summary_render::bind_gate_fixture(out)?;
        let mut incomplete = String::new();
        crate::render_review_efficiency_section(&mut incomplete, out);
        assert!(
            incomplete.contains("Gate: unavailable. The proof totals could not be verified."),
            "{incomplete}"
        );
        assert!(!incomplete.contains("Required planner proofs:"));
        assert!(!incomplete.contains("proof-red-green-b27777653387"));
        let legacy = crate::summary_render::write_pre_transaction_gate_fixture(out)?;
        assert_eq!(
            legacy["planner_required_proofs"],
            serde_json::to_value(accounting)?
        );
        let mut summary = String::new();
        crate::render_review_efficiency_section(&mut summary, out);
        assert!(summary.contains("Required planner proofs: `0/1` proven"));
        assert!(!summary.contains("Shadow CI"));
        assert!(
            summary.contains("proof-red-green-b27777653387"),
            "{summary}"
        );
        assert!(summary.contains("receipts: none"), "{summary}");
        assert!(!summary.contains("satisfied"), "{summary}");
        Ok(())
    }

    /// Assert the required task stays unproven with its reason for a
    /// receipt that shares the request id but fails one eligibility leg.
    fn assert_planner_receipt_ineligible(receipt: ProofReceipt) -> Result<()> {
        let admitted_revision = planner_revision();
        let gate = planner_gate(
            Some(required_portfolio()),
            std::slice::from_ref(&receipt),
            Some(&admitted_revision),
        );
        assert_eq!(gate.revision.as_ref(), Some(&admitted_revision));
        let accounting = gate
            .planner_required_proofs
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("expected planner_required_proofs"))?;
        assert_eq!(accounting.total, 1);
        assert_eq!(accounting.proven, 0);
        assert_eq!(accounting.unproven, 1);
        let unproven = &accounting.unproven_tasks[0];
        assert_eq!(unproven.task_id, "proof-red-green-b27777653387");
        assert_eq!(
            unproven.reason,
            "required floor could not fit inside the remaining safe proof budget"
        );
        assert!(!unproven.receipts_present);
        assert!(
            gate.not_proven_reasons
                .iter()
                .any(|reason| reason.starts_with("required-planner-proof:")),
            "{:?}",
            gate.not_proven_reasons
        );
        assert_eq!(gate.conclusion, "pass");
        assert!(gate.reasons.is_empty());
        Ok(())
    }

    /// A failed receipt sharing the request id never satisfies a required
    /// red/green obligation.
    #[test]
    fn failed_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        let mut receipt = planner_task_receipt("head_failed", "failed");
        receipt.revision = Some(planner_revision());
        receipt.test_patch_mode = "base-plus-tests".to_owned();
        assert_planner_receipt_ineligible(receipt)
    }

    /// A skipped receipt sharing the request id never satisfies a required
    /// red/green obligation.
    #[test]
    fn skipped_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        for result in ["skipped_budget", "skipped_unresolved"] {
            let mut receipt = planner_task_receipt(result, "skipped");
            receipt.revision = Some(planner_revision());
            receipt.test_patch_mode = "base-plus-tests".to_owned();
            assert_planner_receipt_ineligible(receipt)?;
        }
        Ok(())
    }

    /// A successful receipt stamped with a stale revision digest never
    /// satisfies the current obligation.
    #[test]
    fn stale_revision_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        let mut receipt = planner_task_receipt("head_passed", "passed");
        receipt.revision = Some(RevisionRef {
            digest: "c".repeat(64),
            ..planner_revision()
        });
        receipt.test_patch_mode = "base-plus-tests".to_owned();
        assert_planner_receipt_ineligible(receipt)
    }

    /// A successful current-revision head-only receipt never satisfies a
    /// required red/green obligation.
    #[test]
    fn head_only_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        let mut receipt = planner_task_receipt("head_passed", "passed");
        receipt.revision = Some(planner_revision());
        receipt.test_patch_mode = "head-only".to_owned();
        assert_planner_receipt_ineligible(receipt)
    }

    /// A receipt without a revision stamp never satisfies, even when it
    /// shares the request id: with no stamp there is no revision to match.
    #[test]
    fn unstamped_receipt_never_satisfies_required_planner_proof() -> Result<()> {
        let mut receipt = planner_task_receipt("head_passed", "passed");
        receipt.test_patch_mode = "base-plus-tests".to_owned();
        assert_planner_receipt_ineligible(receipt)
    }

    /// The portfolio reader degrades to `None` for a missing or malformed
    /// artifact and parses the decision records it needs otherwise.
    #[test]
    fn planner_snapshot_reader_tolerates_missing_and_malformed_portfolios() -> Result<()> {
        let temp = tempfile::tempdir()?;
        assert!(read_planner_portfolio_snapshot(temp.path()).is_none());
        std::fs::create_dir_all(temp.path().join("review"))?;
        std::fs::write(temp.path().join("review/proof_portfolio.json"), "not json")?;
        assert!(read_planner_portfolio_snapshot(temp.path()).is_none());
        std::fs::write(
            temp.path().join("review/proof_portfolio.json"),
            r#"{"decisions":[{"task_id":"t","required":true}]}"#,
        )?;
        let snapshot = read_planner_portfolio_snapshot(temp.path())
            .ok_or_else(|| anyhow::anyhow!("expected a parsed snapshot"))?;
        assert_eq!(snapshot.decisions.len(), 1);
        assert!(snapshot.decisions[0].required);
        Ok(())
    }

    mod currentness;
}
