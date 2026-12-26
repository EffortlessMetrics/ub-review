//! Shadow adapter for the final, sealed generation of a normal run. Publishing
//! this record cannot authorize a gate, create a review or dispatch any work.
use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::{Facts, FactsSchema, RunHealth, TerminalFacts, evidence, finalize};
use crate::{
    Config, DiffContext, Plan, PostArgs, gate::GateOutcome, post_command::publication_source,
    revision_admission::RevisionAdmission, revision_identity::RevisionRef, sha256_hex,
};
use sources::Sources;

mod checks;
pub(crate) use checks::{Guidance, Problem};
mod invocation;
pub(crate) use invocation::RunPolicy;
mod projections;
mod proof_summary;
pub(crate) use proof_summary::check_summary_proofs;
mod reporter;
pub(crate) use reporter::record_reporter;
mod sources;

pub(crate) const SCHEMA: &str = "ub-review.finalized_outcome.v1";
const CHECKOUT: &str = "review/execution_checkout.json";
pub(crate) const REPORTER: &str = "review/reporter_resolution.json";
const MANIFEST: &str = "review/finalization_sources.json";
const OUTCOME: &str = "review/finalized_outcome.json";
const GATE: &str = "review/gate_outcome.json";
const ACCOUNTING: &str = "review/execution_accounting.json";
const ADMISSION: &str = "input/revision-admission.json";
const RESOLVED: &str = "resolved-plan.json";
const RECEIPTS: &str = "review/proof_receipts.json";
const PLAN: &str = "review/proof_portfolio_plan.json";
const TERMINAL: &str = "review/proof_portfolio_terminal.json";
const EVENTS: &str = "task_ledger_events.ndjson";
const SNAPSHOT: &str = "review/task_ledger_snapshot.json";

fn digest(value: &impl Serialize) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(value)?))
}

fn rows(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("expected array")
}

fn identifier(value: &Value) -> Result<&str> {
    let name = value.as_str().context("expected id")?;
    ensure!(
        !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', '/', ':']),
        "invalid path component"
    );
    Ok(name)
}

// Start a new invocation only on a written plan. Publishing the ledger
// invalidates old outcomes too, but must preserve this run's reporter input.
pub(crate) fn invalidate_reporter(root: &Path) {
    if let Err(error) = sources::remove(root, REPORTER) {
        eprintln!("ub-review reporter observation invalidation failed: {error:#}");
    }
}

pub(crate) fn invalidate_run(root: &Path) {
    for name in [OUTCOME, MANIFEST, CHECKOUT] {
        if let Err(error) = sources::remove(root, name) {
            eprintln!("ub-review shadow outcome invalidation failed for {name}: {error:#}");
        }
    }
}

// Manual post files have no authority over a neighboring packet. Only update
// the managed, colocated run. A different --out cannot create a confirmation.
fn post_root(args: &PostArgs) -> Option<&Path> {
    let review = args.review_json.parent()?;
    let root = review.parent()?;
    (review.ends_with("review")
        && args.review_json.ends_with("github-review.json")
        && sources::present(root, MANIFEST).ok()?
        && sources::present(root, RESOLVED).ok()?)
    .then_some(root)
}

pub(crate) fn invalidate_post(args: &PostArgs) {
    if let Some(root) = post_root(args)
        && let Err(error) = sources::remove(root, OUTCOME)
    {
        eprintln!("ub-review shadow outcome invalidation failed: {error:#}");
    }
}

pub(crate) fn after_post(args: &PostArgs) {
    if let Some(root) = post_root(args)
        && args.out == root.join("review")
        && let Err(error) = publish(root, None)
    {
        eprintln!("ub-review shadow post outcome unavailable: {error:#}");
    }
}

// Apply the same file and size checks as other saved shadow sources.
pub(crate) fn read_run_events(root: &Path) -> Result<Vec<u8>> {
    sources::read(root, "events.ndjson")
}

pub(crate) struct Seal<'a> {
    pub(crate) run_policy: &'a RunPolicy,
    pub(crate) run_pass: crate::RunPass,
    pub(crate) executed_checkout: Option<&'a Path>,
    pub(crate) admission: &'a RevisionAdmission,
    pub(crate) plan: &'a Plan,
    pub(crate) diff: &'a DiffContext,
    pub(crate) config: &'a Config,
    pub(crate) gate: &'a GateOutcome,
    pub(crate) accounting: &'a str,
}

pub(crate) fn after_run(root: &Path, seal: Seal<'_>) {
    if let Err(error) = publish(root, Some(seal)) {
        eprintln!("ub-review shadow run outcome unavailable: {error:#}");
    }
}

struct PacketOutcome {
    advisory_unrequested: Option<usize>,
    guidance: BTreeMap<String, Guidance>,
    historical: bool,
    gate: Value,
    manifest: Vec<u8>,
    outcome: Vec<u8>,
}

fn publish(root: &Path, seal: Option<Seal<'_>>) -> Result<()> {
    let posted = seal.is_none();
    let packet = reduce_packet(root, seal, posted)?;
    ensure!(
        !packet.historical,
        "cannot finalize without admitted run policy"
    );
    sources::persist(root, MANIFEST, &packet.manifest)?;
    sources::persist(root, OUTCOME, &packet.outcome)
}

pub(crate) struct RecordedOutcome {
    pub(crate) historical: bool,
    pub(crate) advisory_unrequested: Option<usize>,
    pub(crate) ripr_preview: Option<(u64, &'static str)>,
    pub(crate) guidance: BTreeMap<String, Guidance>,
    pub(crate) result: Value,
    pub(crate) publication_head: Option<String>,
}

/// Reconstruct a saved result without observing today's checkout, posting
/// or writing a replacement receipt. A missing modern input cannot cause
/// a downgrade to the pre-transaction interpretation of "posted".
pub(crate) fn recorded(root: &Path, gate: &Value) -> Result<Option<RecordedOutcome>> {
    let posted = sources::present(root, "review/post-current.json")?;
    if !posted
        && !sources::present(root, OUTCOME)?
        && !sources::present(root, MANIFEST)?
        && !sources::present(root, CHECKOUT)?
        && ![
            "prepared_delivery",
            "code_gate_result",
            "delivery_result",
            "delivery_attempt",
            "delivery_reason",
            "delivery_receipt_sha256",
            "delivery_review_sha256",
        ]
        .iter()
        .any(|key| gate.get(*key).is_some())
        && (!sources::present(root, RESOLVED)? || {
            let plan: Value = crate::receipt_json::decode(&sources::read(root, RESOLVED)?)?;
            plan.get("shadow_outcome").is_none() && plan.get("run_policy").is_none()
        })
        && (!sources::present(root, "events.ndjson")?
            || crate::summary_render::latest_completed_summary_run(root)?
                .run_policy_sha256
                .is_none())
    {
        return Ok(None);
    }
    let packet = reduce_packet(root, None, posted)?;
    ensure!(
        packet.gate == *gate
            && sources::read(root, MANIFEST)? == packet.manifest
            && sources::read(root, OUTCOME)? == packet.outcome,
        "saved finalization disagrees with its sources"
    );
    let manifest: Value = serde_json::from_slice(&packet.manifest)?;
    projections::check_retained_delivery(root, gate, &manifest, posted)?;
    Ok(Some(RecordedOutcome {
        historical: packet.historical,
        advisory_unrequested: packet.advisory_unrequested,
        ripr_preview: recorded_ripr_preview(root, &manifest["run_sources"]),
        guidance: packet.guidance,
        result: serde_json::from_slice(&packet.outcome)?,
        publication_head: manifest["facts"]["delivery"]["pr_head_commit"]
            .as_str()
            .map(str::to_owned),
    }))
}

const RIPR_PREVIEWS: [(&str, &str); 3] = [
    ("python", "Python"),
    ("typescript", "TypeScript"),
    ("perl", "Perl"),
];

#[derive(serde::Deserialize)]
struct RiprCoverage {
    preview_skipped: Vec<String>,
}

// Optional display text only. Reuse the threshold parser and the exact sources
// just reconstructed above. A changed, absent or malformed badge gives no hint.
fn recorded_ripr_preview(root: &Path, run: &Value) -> Option<(u64, &'static str)> {
    const BADGE: &str = "sensors/ripr/gate-decision.json";
    let hash = run[BADGE].as_str()?;
    let bytes = sources::read(root, BADGE).ok()?;
    if hash != run["sensors/ripr/stdout.txt"].as_str()? || hash != sha256_hex(&bytes) {
        return None;
    }
    preview_from_badge(&bytes)
}

fn preview_from_badge(bytes: &[u8]) -> Option<(u64, &'static str)> {
    use crate::tools::gate_receipt::{self, CountEvidence};
    let CountEvidence::Incomplete(minimum) =
        gate_receipt::parse(std::str::from_utf8(bytes).ok()?).ok()?
    else {
        return None;
    };
    // Use fixed names only. Analyzer text is never Markdown.
    let coverage: RiprCoverage = serde_json::from_slice(bytes).ok()?;
    let language = RIPR_PREVIEWS
        .iter()
        .find_map(|&(key, name)| (coverage.preview_skipped == [key]).then_some(name))
        .unwrap_or("preview languages");
    Some((minimum, language))
}

fn reduce_packet(root: &Path, seal: Option<Seal<'_>>, posted: bool) -> Result<PacketOutcome> {
    let mut sources = Sources::new(root);
    let admitted = sources.json(ADMISSION)?;
    ensure!(admitted.is_object(), "expected revision admission object");
    let admission: RevisionAdmission = serde_json::from_value(admitted)?;
    let identity = admission.validate()?;
    let revision = identity.revision_ref();
    let gate = sources.publication(GATE)?;
    let (resolved, run_policy) = invocation::read_plan(&sources.raw(RESOLVED)?)?;
    let plan = sources.json("plan.json")?;
    let config = sources.json("effective-config.json")?;
    let accounting = sources.json(ACCOUNTING)?;
    let tools = sources.json("resolved-tools.json")?;
    let profile = sources.json("resolved-profile.json")?;
    let tool_status = sources.json("tool-status.json")?;
    ensure!(
        tool_status["schema"] == "ub-review.tool_status.v1"
            && tool_status == sources.json("review/tool-status.json")?
            && tools == sources.json("review/resolved-tools.json")?,
        "mismatched tool status mirrors"
    );
    let dry_run = resolved["dry_run"]
        .as_bool()
        .context("missing execution mode")?;
    let observation = json!({
        "schema": "ub-review.execution_checkout.v1",
        "revision": revision,
        "scope": if dry_run { "objects_only" } else { "executed" },
        "admission_dirty": admission.worktree_dirty,
        "tracked_at_completion": if dry_run { "not_executed" }
            else if admission.worktree_dirty { "unverified" } else { "clean_visible_index" },
    });
    if let Some(current) = &seal {
        ensure!(
            dry_run == current.executed_checkout.is_none(),
            "execution mode mismatch"
        );
        if let Some(checkout) = current.executed_checkout {
            crate::revision_admission::require_execution_checkout(
                checkout,
                &current.admission.reviewed_commit_oid,
            )?;
            // An initial dirty checkout already withholds CI credit. Do not
            // publish a clean packet if the executed checkout drifted later.
            ensure!(
                current.admission.worktree_dirty
                    || !crate::revision_admission::checkout_unverified(checkout, false)?,
                "tracked checkout changed during execution"
            );
        }
        ensure!(
            run_policy.as_ref() == Some(current.run_policy)
                && current.accounting == sources.run[ACCOUNTING]
                && current.admission.validate()? == identity
                && current.admission.worktree_dirty == admission.worktree_dirty
                && serde_json::to_value(current.plan)? == plan
                && serde_json::to_value(current.config)? == config
                && serde_json::to_value(current.gate)? == gate,
            "current run source mismatch"
        );
    }
    // A retained post may only reuse an actual observation from this run.
    // It cannot upgrade an older packet by observing today's checkout.
    if seal.is_some() {
        sources::persist(root, CHECKOUT, &serde_json::to_vec_pretty(&observation)?)?;
    }
    ensure!(
        sources.json(CHECKOUT)? == observation,
        "unverified execution checkout"
    );
    let metrics = invocation::read_projection(&sources.raw("review/metrics.json")?)?;
    let run_pass = invocation::verify_run_pass(
        resolved["run_pass"].as_str().context("missing plan pass")?,
        resolved["selectors"]["run_pass"]
            .as_str()
            .context("missing selector pass")?,
        metrics["run_pass"]
            .as_str()
            .context("missing review pass")?,
    )?;
    ensure!(
        seal.as_ref()
            .is_none_or(|current| current.run_pass == run_pass),
        "changed invocation pass"
    );
    let policy_digest = run_policy
        .as_ref()
        .map(|policy| policy.verified_digest(&metrics, &config))
        .transpose()
        .context("review/metrics.json or gate settings disagree with the admitted run policy")?;
    let mut diff = DiffContext {
        base: serde_json::from_value(plan["base"].clone())?,
        head: serde_json::from_value(plan["head"].clone())?,
        changed_files: serde_json::from_value(plan["changed_files"].clone())?,
        patch: String::new(),
        diff_class: serde_json::from_value(plan["diff_class"].clone())?,
        flags: serde_json::from_value(metrics["diff_flags"].clone())?,
    };
    sources.diff_streams(&identity, seal.as_ref().map(|s| s.diff), &mut diff)?;
    ensure!(
        resolved["shadow_outcome"] == SCHEMA
            && seal
                .as_ref()
                .is_none_or(|current| current.diff.base == diff.base
                    && current.diff.head == diff.head
                    && current.diff.changed_files == diff.changed_files
                    && current.diff.diff_class == diff.diff_class
                    && json!(current.diff.flags) == json!(diff.flags))
            && admission.identity_canonical.lines().any(|line| line
                == format!(
                    "changed_paths={}",
                    crate::revision_identity::RevisionIdentity::changed_paths_digest(
                        &diff.changed_files
                    )
                ))
            && sources.raw("input/changed-files.txt")? == diff.changed_files.join("\n").as_bytes()
            && diff.diff_class == crate::classify_diff_class(&diff.changed_files, &diff.flags)
            && plan["language_mix"] == json!(crate::classify_language_mix(&diff.changed_files))
            && [
                "base",
                "head",
                "sensors",
                "lanes",
                "diff_class",
                "language_mix"
            ]
            .iter()
            .all(|key| plan[*key] == resolved[*key])
            && gate["revision"] == json!(revision)
            && accounting["revision"] == json!(revision),
        "revision or plan mismatch"
    );
    let mut run = checks::Run::read(&mut sources, &revision, &identity, &plan, &accounting)?;
    run.check_policy(&config, &resolved, &profile, &tools, &tool_status, &metrics)?;
    let (policy, required, health) = run.classify(
        &mut sources,
        &config,
        &diff,
        &resolved,
        admission.worktree_dirty,
    )?;
    // Freeze before observing model or publication state. Recompute from the
    // joined inputs below, then retain both sides of that comparison for replay.
    let frozen = evidence::freeze(&revision, &policy, &required)?;
    if dry_run {
        ensure!(
            frozen.result == super::CiEvidenceResult::NotProven,
            "object-only run claimed CI execution"
        );
    }
    // The live run already holds the admitted patch. Offline replay loaded it
    // while verifying diff_streams. Do not reopen an unbound path for delivery.
    let patch = seal
        .as_ref()
        .map_or(&diff.patch, |current| &current.diff.patch);
    let surface =
        projections::ReviewSurface::read(&mut sources, &config, &resolved, &metrics, patch)?;
    let review = projections::review(&mut sources, &gate, &metrics, &surface, &run)?;
    let post_review_on: Vec<String> =
        serde_json::from_value(config["gate"]["post_review_on"].clone())?;
    let delivery = projections::delivery(
        &mut sources,
        &identity,
        &gate,
        &surface,
        posted,
        projections::DeliveryPolicy {
            run_pass,
            metrics: &metrics,
            post_review_on: &post_review_on,
        },
    )?;
    let source_hash = digest(&publication_source(gate.clone())?)?;
    let facts = TerminalFacts(Facts {
        schema: FactsSchema::V1,
        revision: revision.clone(),
        required,
        review,
        delivery,
        health,
    });
    let outcome = finalize(&admission.identity_canonical, &policy, &facts)?;
    ensure!(
        frozen.digest == outcome.0.ci_inputs_sha256
            && frozen.result == outcome.0.ci_evidence_result
            && frozen.obligations == outcome.0.obligations,
        "post_join_ci_mismatch"
    );
    let ci = serde_json::to_value(outcome.0.ci_evidence_result)?;
    let bytes = serde_json::to_vec_pretty(&outcome)?;
    let manifest = json!({
        "schema": "ub-review.finalization_sources.v1",
        "authority": "shadow-only",
        "revision": revision,
        "run_sources": sources.run,
        "gate_source_sha256": source_hash,
        "delivery_sources": sources.publication,
        "policy": policy,
        "ci_before_join": {
            "ci_inputs_sha256": frozen.digest, "ci_evidence_result": frozen.result,
            "obligations": frozen.obligations,
        },
        "facts": facts,
        "compatibility": {
            "conclusion": gate["conclusion"], "gate_result": gate["gate_result"],
            "conclusion_disagrees": gate["conclusion"] != ci,
            "gate_result_disagrees": gate["gate_result"] != ci,
            "delivery_result": gate["delivery_result"],
            "delivery_result_disagrees": gate["delivery_result"] != json!(outcome.0.delivery_result),
        },
        "outcome_sha256": sha256_hex(&bytes),
    });
    if seal.is_none() {
        let event = crate::summary_render::latest_completed_summary_run(root)?;
        ensure!(
            event.describes(&resolved, policy_digest.as_deref(), &metrics),
            "run event mismatch"
        );
        let previous: Value = crate::receipt_json::decode(&sources::read(root, MANIFEST)?)?;
        for key in [
            "schema",
            "authority",
            "revision",
            "run_sources",
            "gate_source_sha256",
            "ci_before_join",
            "policy",
        ] {
            ensure!(
                previous[key] == manifest[key],
                "run changed since preparation: {key}"
            );
        }
        for key in ["schema", "revision", "required", "review", "health"] {
            ensure!(
                previous["facts"][key] == manifest["facts"][key],
                "terminal facts changed since preparation: {key}"
            );
        }
    }
    Ok(PacketOutcome {
        advisory_unrequested: advisory_unrequested(&metrics, &gate, &run.requests, &resolved),
        guidance: run.guidance,
        historical: policy_digest.is_none(),
        gate,
        manifest: serde_json::to_vec_pretty(&manifest)?,
        outcome: bytes,
    })
}

// Rendering only. classify() checked the exact applicable policies and
// review() checked mode and request mirrors. Optional and planner proof
// requests are not executions of the configured Required lane.
fn advisory_unrequested(
    metrics: &Value,
    gate: &Value,
    requests: &Value,
    resolved: &Value,
) -> Option<usize> {
    if metrics["mode"] != "review-byok"
        || gate["required_proof"] != json!(crate::gate::GateRequiredProofCounts::default())
        || requests.as_array()?.iter().any(|request| {
            request["lane"]
                .as_str()
                .is_none_or(|lane| lane == crate::gate::REQUIRED_PROOF_POLICY_LANE)
        })
    {
        return None;
    }
    let count = resolved["proof_policy"]["matched_required"]
        .as_array()?
        .iter()
        .filter(|policy| policy["required"] == true)
        .count();
    (count > 0).then_some(count)
}

#[cfg(test)]
mod advisory_tests {
    use super::*;

    #[test]
    fn advisory_unrequested_counts_only_required_policies_without_requests() {
        let mode = json!({"mode":"review-byok"});
        let counts = json!({"required_proof":{"matched":0,"passed":0,"failed":0,"skipped":0}});
        let empty = json!([]);
        let two = json!({"proof_policy":{"matched_required":[
            {"required":true}, {"required":false}, {"required":true}
        ]}});
        assert_eq!(advisory_unrequested(&mode, &counts, &empty, &two), Some(2));
        let planner = json!([{"lane":"diff", "required":true}]);
        assert_eq!(
            advisory_unrequested(&mode, &counts, &planner, &two),
            Some(2)
        );
        for requests in [
            json!([{"lane":"intelligent-ci-policy"}]),
            json!([{"lane":"diff"}, {"lane":"intelligent-ci-policy"}]),
            json!([{}]),
            Value::Null,
        ] {
            assert_eq!(advisory_unrequested(&mode, &counts, &requests, &two), None);
        }
        let optional = json!({"proof_policy":{"matched_required":[{"required":false}]}});
        assert_eq!(
            advisory_unrequested(&mode, &counts, &empty, &optional),
            None
        );
        assert_eq!(
            advisory_unrequested(&mode, &counts, &empty, &Value::Null),
            None
        );
        let ci = json!({"mode":"intelligent-ci"});
        assert_eq!(advisory_unrequested(&ci, &counts, &empty, &two), None);
        assert_eq!(
            advisory_unrequested(&Value::Null, &counts, &empty, &two),
            None
        );
        for gate in [
            Value::Null,
            json!({"required_proof":{"matched":0}}),
            json!({"required_proof":{"matched":1,"passed":1,"failed":0,"skipped":0}}),
            json!({"required_proof":{"matched":0,"passed":0,"failed":1,"skipped":0}}),
        ] {
            assert_eq!(advisory_unrequested(&mode, &gate, &empty, &two), None);
        }
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn preview_requires_both_sealed_sources() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("sensors/ripr"))?;
        let path = root.join("sensors/ripr/gate-decision.json");
        let bytes = br#"{"schema_version":"0.6","counts":{"unsuppressed_exposure_gaps":7},"preview_skipped":["typescript"]}"#;
        std::fs::write(&path, bytes)?;
        let hash = sha256_hex(bytes);
        let mut run =
            json!({"sensors/ripr/gate-decision.json":hash, "sensors/ripr/stdout.txt":hash});
        assert_eq!(recorded_ripr_preview(root, &run), Some((7, "TypeScript")));
        run["sensors/ripr/stdout.txt"] = json!("changed");
        assert_eq!(recorded_ripr_preview(root, &run), None);
        run["sensors/ripr/gate-decision.json"] = json!("changed");
        assert_eq!(recorded_ripr_preview(root, &run), None);
        Ok(())
    }

    #[test]
    fn preview_from_badge_keeps_only_known_names_and_valid_lower_bounds() -> Result<()> {
        let python = br#"{"schema_version":"0.6","counts":{"unsuppressed_exposure_gaps":0},
            "preview_skipped":["python"]}"#;
        let perl = br#"{"schema_version":"0.5","counts":{"unsuppressed_exposure_gaps":1},
            "preview_skipped":["perl"]}"#;
        let multiple = br#"{"schema_version":"0.6","counts":{"unsuppressed_exposure_gaps":7},
            "preview_skipped":["[link](url)","python"]}"#;
        let full = br#"{"schema_version":"0.6","counts":{"unsuppressed_exposure_gaps":1},
            "preview_skipped":[]}"#;
        let unknown = br#"{"schema_version":"0.7","counts":{"unsuppressed_exposure_gaps":1},
            "preview_skipped":["perl"]}"#;
        let ambiguous = br#"{"schema_version":"0.6","counts":{"unsuppressed_exposure_gaps":1},
            "preview_skipped":[],"preview_skipped":["perl"]}"#;
        assert_eq!(preview_from_badge(python), Some((0, "Python")));
        assert_eq!(preview_from_badge(perl), Some((1, "Perl")));
        let partial: RiprCoverage = serde_json::from_slice(multiple)?;
        assert_eq!(partial.preview_skipped, ["[link](url)", "python"]);
        assert_eq!(preview_from_badge(multiple), Some((7, "preview languages")));
        assert_eq!(preview_from_badge(full), None);
        assert_eq!(preview_from_badge(unknown), None);
        assert_eq!(preview_from_badge(ambiguous), None);
        Ok(())
    }
}
