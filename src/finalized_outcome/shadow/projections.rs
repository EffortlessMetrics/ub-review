//! Compatibility inputs remain separate from deterministic policy. A prepared
//! payload and a positive current delivery transaction have different owners.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::super::{Delivery, Review, ReviewGap, ReviewPolicy, ReviewResult};
use super::{BTreeMap, Sources, checks::Run, digest, rows};
use crate::{SummaryOnlyFinding, revision_identity::RevisionIdentity};

mod surface;

pub(super) struct ReviewSurface<'a> {
    compiler: Value,
    terminal: Value,
    selected: Vec<crate::ReviewInlineComment>,
    body_policy: crate::ReviewBodyPolicy,
    patch: &'a str,
}

impl<'a> ReviewSurface<'a> {
    pub(super) fn read(
        sources: &mut Sources<'_>,
        config: &Value,
        resolved: &Value,
        metrics: &Value,
        patch: &'a str,
    ) -> Result<Self> {
        let compiler = sources.json("review/final_compiler_input.json")?;
        let terminal = sources.json("review/terminal_state.json")?;
        let limit: usize =
            serde_json::from_value(resolved["selectors"]["max_inline_comments"].clone())?;
        ensure!(
            metrics["max_inline_comments"] == limit,
            "inconsistent inline limit"
        );
        let comments: Vec<crate::ReviewInlineComment> =
            serde_json::from_value(compiler["inline_comments"].clone())?;
        let (_, selected) = crate::public_inline_candidates(&comments, limit);
        let body_policy = serde_json::from_value(config["review_body"].clone())?;
        let surface = ReviewSurface {
            compiler,
            terminal,
            selected,
            body_policy,
            patch,
        };
        Ok(surface)
    }
}

pub(super) fn review(
    sources: &mut Sources<'_>,
    gate: &Value,
    metrics: &Value,
    surface: &ReviewSurface<'_>,
    run: &Run<'_>,
) -> Result<Review> {
    let terminal = &surface.terminal;
    let review = super::invocation::read_projection(&sources.raw("review/review.json")?)?;
    let graph = sources.json("review/claim_graph.json")?;
    let stages = sources.json("review/model_stages.json")?;
    let all = rows(&stages)?;
    let journal = sources.raw("model_stages.ndjson")?;
    let mut records = journal
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty());
    for stage in all {
        let line = records
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing model stage"))?;
        ensure!(
            crate::receipt_json::decode(line)? == *stage,
            "changed model stage"
        );
    }
    ensure!(records.next().is_none(), "extra model stage");
    let lanes = rows(&review["model_lanes"])?;
    // Metrics count the original review. The terminal decision instead sees
    // the post-reconciliation compiler input, which can add or remove rows.
    let compiler = &surface.compiler;
    let reconciliation = sources.json("review/compiler_reconciliation.json")?;
    let follow_up = sources.json("review/follow_up_evidence.json")?;
    for name in [
        "candidates",
        "resolved_candidates",
        "prior_resolved_candidates",
    ] {
        rows(&sources.json(&format!("review/{name}.json"))?)?;
    }
    let inline = rows(&compiler["inline_comments"])?.len();
    let summary: Vec<SummaryOnlyFinding> =
        serde_json::from_value(compiler["summary_only_findings"].clone())?;
    let material = crate::count_substantive_summary_only_findings(&summary);
    ensure!(
        compiler["schema"] == "ub-review.final_compiler_input.v2"
            && compiler["phase"] == "final"
            && [
                "model_lanes",
                "missing_or_failed_model_evidence",
                "missing_or_failed_sensor_evidence",
                "proof_receipts"
            ]
            .iter()
            .all(|key| compiler[*key] == review[*key])
            && follow_up["schema"] == "ub-review.follow_up_evidence.v1"
            && reconciliation["schema"] == "ub-review.compiler_reconciliation.v1"
            && reconciliation["head_sha"] == run.plan["head"]
            && matches!(reconciliation["status"].as_str(), Some("ok" | "error"))
            && rows(&reconciliation["retained_surfaces"])?.len() == inline + summary.len(),
        "invalid final compiler input"
    );
    let issues = rows(&review["missing_or_failed_model_evidence"])?;
    let sensors = rows(&review["missing_or_failed_sensor_evidence"])?;
    let exhausted = issues
        .iter()
        .filter(|issue| {
            issue["status"] == "skipped"
                && issue["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("budget"))
        })
        .count();
    ensure!(
        terminal["schema"] == "ub-review.terminal_state.v1"
            && terminal == &review["terminal_state"]
            && terminal["status"] == gate["terminal_status"]
            && terminal["status"] == metrics["terminal_state"]
            && terminal["review_payload_status"] == metrics["review_payload_status"]
            && terminal["model_mode"] == review["model_mode"]
            && terminal["diff_class"] == run.plan["diff_class"]
            && graph["schema"] == "ub-review.claim_graph.v1"
            && graph["revision"] == json!(run.revision)
            && graph["head_sha"] == run.plan["head"]
            && metrics["head"] == run.plan["head"]
            && metrics["base"] == run.plan["base"]
            && [
                "model_mode",
                "mode",
                "posting",
                "run_pass",
                "shared_context_id",
                "max_inline_comments"
            ]
            .iter()
            .all(|key| metrics[*key] == review[*key])
            && review["proof_requests"] == run.requests
            && review["proof_receipts"] == run.proofs
            && terminal["proof_receipts"] == rows(&run.proofs)?.len()
            && metrics["inline_comments"] == rows(&review["inline_comments"])?.len()
            && terminal["inline_comments"] == surface.selected.len()
            && metrics["summary_only_findings"] == rows(&review["summary_only_findings"])?.len()
            && terminal["summary_only_findings"] == summary.len()
            && terminal["substantive_summary_only_findings"] == material
            && terminal["evidence_gaps"] == issues.len() + sensors.len()
            && metrics["missing_or_failed_model_evidence"] == issues.len()
            && metrics["missing_or_failed_sensor_evidence"] == sensors.len(),
        "terminal review mismatch"
    );
    ensure!(
        all.len() >= lanes.len()
            && all
                .iter()
                .all(|stage| stage["schema"] == "ub-review.model_stage.v1"
                    && stage["revision"] == graph["revision"]),
        "model stage revision mismatch"
    );
    let mut statuses = BTreeMap::<&str, usize>::new();
    let mut primary = std::collections::BTreeSet::new();
    let planned = rows(&run.plan["lanes"])?;
    let mut observed = std::collections::BTreeSet::new();
    let mut usable = 0;
    let mut inapplicable = 0;
    for (lane, stage) in lanes.iter().zip(all) {
        ensure!(
            [
                "lane",
                "status",
                "reason",
                "provider",
                "model",
                "endpoint_kind",
                "duration_ms",
                "http_status",
                "response_shape",
                "cache_usage"
            ]
            .iter()
            .all(|key| lane[*key] == stage[*key]),
            "model lane differs from stage receipt"
        );
        let name = lane["lane"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing model lane"))?;
        let (source, phase, _) = crate::artifact_writers::model_lane_stage_metadata(name);
        ensure!(
            observed.insert(name) && stage["source"] == source && stage["stage"] == phase,
            "duplicate or misattributed model stage"
        );
        let status = lane["status"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("invalid lane status"))?;
        *statuses.entry(status).or_default() += 1;
        if name == "refuter"
            && status == "skipped"
            && lane["reason"] == "no inline candidates passed guardrails before refuter"
            && lane["attempt_count"] == 0
            && rows(&review["inline_comments"])?.is_empty()
        {
            inapplicable += 1;
        }
        if matches!(status, "ok" | "degraded") {
            usable += 1;
            if stage["source"] == "model-lane" {
                primary.insert(name);
            }
        }
    }
    let disabled = review["model_mode"] == "off";
    let disposition = if disabled {
        "disabled"
    } else if lanes.is_empty() {
        "unscheduled"
    } else if usable == 0 {
        "unavailable"
    } else if usable < lanes.len() {
        "partial"
    } else {
        "available"
    };
    ensure!(
        terminal["usable_model_lanes"] == usable
            && terminal["model_lanes"] == lanes.len()
            && metrics["models"]["model_lanes"] == lanes.len()
            && metrics["models"]["model_lane_status_counts"] == json!(statuses)
            && gate["model_coverage"]
                == json!({
                    "disposition":disposition, "lanes_total":lanes.len(), "lanes_usable":usable,
                    "budget_exhausted_lanes":exhausted, "budget_exhausted":exhausted != 0,
                }),
        "model coverage mismatch"
    );
    let reporter_missing = super::reporter::incomplete(sources, gate, run, inline + material > 0)?;
    if disabled {
        ensure!(
            usable == 0 && metrics["models"]["model_lane_calls_attempted"] == 0,
            "disabled review has model activity"
        );
        return Ok(Review::Disabled {});
    }
    let policy = if review["mode"] == "review-byok" || run.review_forward {
        ReviewPolicy::Required
    } else {
        ReviewPolicy::Advisory
    };
    if primary.is_empty() {
        let reason = if planned.is_empty() || lanes.is_empty() {
            ReviewGap::NoApplicableLane
        } else if exhausted > 0 || statuses.contains_key("skipped_budget") {
            ReviewGap::BudgetExhausted
        } else if lanes.iter().any(|lane| {
            planned.iter().any(|spec| spec["id"] == lane["lane"])
                && lane["http_status"]
                    .as_u64()
                    .is_some_and(|s| (200..300).contains(&s))
        }) {
            ReviewGap::MalformedResponse
        } else {
            ReviewGap::ProviderUnavailable
        };
        return Ok(Review::Unavailable { policy, reason });
    }
    let limited = reporter_missing
        || reconciliation["status"] != "ok"
        || primary.len() != planned.len()
        || planned
            .iter()
            .any(|lane| !lane["id"].as_str().is_some_and(|id| primary.contains(id)))
        || usable + inapplicable != lanes.len()
        || statuses.contains_key("degraded")
        || !issues.is_empty()
        || !sensors.is_empty()
        || terminal["status"] == "failed-to-review";
    let result = if inline + material > 0 {
        if limited {
            return Ok(Review::PartialFindings { policy });
        }
        ReviewResult::Findings
    } else if limited {
        ReviewResult::Limited
    } else {
        ReviewResult::Clean
    };
    Ok(Review::Evaluated { policy, result })
}

const TRANSPORT: &[&str] = &[
    "delivery-attempt.json",
    "delivery-retry-decisions.json",
    "delivery-transaction.json",
    "delivery-revision-binding.json",
    "delivery-receipts.json",
    "delivery-reconciliation.json",
    "delivery-reply-receipts.json",
    "github-review-post-payload.json",
    "delivery-pending-review-payload.json",
    "delivery-pending-review-comments.json",
    "delivery-submit-review-payload.json",
];

#[derive(Clone, Copy)]
pub(super) struct DeliveryPolicy<'a> {
    pub(super) run_pass: crate::RunPass,
    pub(super) metrics: &'a Value,
    pub(super) post_review_on: &'a [String],
}

impl DeliveryPolicy<'_> {
    fn verify_intent(
        &self,
        gate: &Value,
        prepared: bool,
        intent: &Value,
    ) -> Result<crate::PostingMode> {
        use clap::ValueEnum;
        let mode = self.metrics["posting"].as_str().unwrap_or_default();
        let posting = crate::PostingMode::from_str(mode, false)
            .map_err(|_| anyhow::anyhow!("unknown posting mode"))?;
        ensure!(
            self.post_review_on.iter().all(|action| !action.is_empty()),
            "empty posting action"
        );
        let permitted =
            crate::pass_policy_permits_review_post(posting, self.run_pass, self.post_review_on);
        let status = &self.metrics["review_payload_status"];
        let failed = matches!(gate["conclusion"].as_str(), Some("fail" | "inconclusive"));
        // The compiler applies the pass filter first. A quiet, excluded
        // run never reaches the empty-body or compatibility-gate checks.
        let valid = if !permitted {
            !prepared && status == "skipped_pass_policy"
        } else if prepared {
            status == "prepared" && self.metrics["model_mode"] == "auto"
        } else {
            let empty = if failed {
                "skipped_gate_failure_artifact_only"
            } else {
                "skipped_empty_smoke"
            };
            status == "skipped_artifact_only_body" || status == empty
        };
        ensure!(valid, "posting policy mismatch");
        if !prepared {
            ensure!(
                intent["run_pass"] == self.run_pass.key()
                    && intent["model_mode"] == self.metrics["model_mode"],
                "skip intent disagrees with run pass or model mode"
            );
            ensure!(
                intent["review_payload_status"] == *status
                    && intent["terminal_state"] == self.metrics["terminal_state"]
                    && intent["status"] == "skipped"
                    && intent["schema_version"] == 1
                    && intent.get("github_review_json") == Some(&Value::Null),
                "skip intent disagrees with terminal state"
            );
        }
        Ok(posting)
    }
}

fn initial_delivery(kind: Option<&str>, posting: crate::PostingMode) -> Result<Delivery> {
    use crate::PostingMode;
    // Keep a failed artifact-only investigation on its own plane.
    let private = matches!(posting, PostingMode::ArtifactOnly);
    if matches!(kind, Some("not_needed")) || (matches!(kind, Some("unknown")) && private) {
        Ok(Delivery::NotNeeded {})
    } else if matches!(kind, Some("prepared")) {
        Ok(Delivery::Prepared {})
    } else if matches!(kind, Some("failed" | "unknown")) {
        Ok(Delivery::Failed {})
    } else {
        Err(anyhow::anyhow!("invalid initial delivery"))
    }
}

pub(super) fn delivery(
    sources: &mut Sources<'_>,
    identity: &RevisionIdentity,
    gate: &Value,
    surface: &ReviewSurface<'_>,
    posted: bool,
    policy: DeliveryPolicy<'_>,
) -> Result<Delivery> {
    let marker_path = "review/post-current.json";
    let payload = "review/github-review.json";
    let skip = "review/github-review-skip.json";
    let prepared = sources.present(payload)?;
    let path = if prepared { payload } else { skip };
    ensure!(
        prepared != sources.present(skip)?,
        "ambiguous delivery intent"
    );
    let intent = sources.json(path)?;
    let posting = policy.verify_intent(gate, prepared, &intent)?;
    let expected = surface::initial_kind(surface, policy.metrics, &intent, prepared)?;
    if prepared {
        surface::check_body(sources, policy.metrics, &intent)?;
    }
    let snapshot = &gate["prepared_delivery"];
    ensure!(
        *snapshot == json!({"kind":expected.kind,"sha256":sources.run[path]}),
        "delivery intent mismatch"
    );
    if !posted {
        ensure!(
            !sources.present(marker_path)?
                && gate.get("delivery_review_sha256").is_none()
                && gate.get("delivery_receipt_sha256").is_none(),
            "unexpected retained post"
        );
        return expected.unattempted_delivery(gate, posting);
    }
    let marker = sources.publication(marker_path)?;
    let name = &marker["receipt"]["file"];
    ensure!(
        marker["schema"] == "ub-review.current_post.v1"
            && marker["revision"] == gate["revision"]
            && marker["prepared_delivery"] == *snapshot
            && marker["publication_head"] == identity.candidate_head_commit()
            && matches!(name.as_str(), Some("post-result.json" | "post-error.json")),
        "missing or stale current post receipt"
    );
    let selected = if name == "post-result.json" {
        "review/post-result.json"
    } else {
        "review/post-error.json"
    };
    let receipt = sources.publication(selected)?;
    let hash = sources.publication[selected].clone();
    ensure!(
        marker["receipt"]["sha256"] == hash
            && receipt["schema_version"] == 1
            && gate["delivery_receipt_sha256"] == digest(&receipt)?
            && gate.get("delivery_review_sha256")
                == Some(if prepared {
                    &snapshot["sha256"]
                } else {
                    &Value::Null
                }),
        "incorrect current post digest"
    );
    for file in TRANSPORT {
        let transport = format!("review/{file}");
        if sources.present(&transport)? {
            sources.publication(&transport)?;
        }
    }
    if !prepared && name == "post-result.json" {
        ensure!(receipt == intent, "changed skip receipt");
        return expected.unattempted_delivery(gate, posting);
    }
    ensure!(
        receipt["repo"] == marker["repo"] && receipt["pull_number"] == marker["pull_number"],
        "current post target mismatch"
    );
    if name == "post-error.json" {
        ensure!(
            receipt["status"] == "failed" && gate["delivery_result"] == "failed",
            "invalid post error"
        );
        return Ok(Delivery::Failed {});
    }
    // #959 has already checked the exact transaction, retry decisions and
    // response. The independent reader repeats that check from transport bytes.
    ensure!(
        prepared
            && gate["delivery_result"] == "confirmed"
            && gate["publication_result"] == "posted"
            && gate["delivery_reason"] == "current_revision_confirmed"
            && receipt["status"] == "ok",
        "post not confirmed"
    );
    Ok(Delivery::Confirmed {
        revision: identity.revision_ref(),
        pr_head_commit: identity.candidate_head_commit().to_owned(),
        receipt_sha256: hash,
    })
}

/// Only the marker selects a current receipt. A previous error may coexist
/// with a success on retry, but neither receipt can be a non-regular file.
/// Keep reporting read-only: never follow a review_json or diff_patch field.
pub(super) fn check_retained_delivery(
    root: &std::path::Path,
    gate: &Value,
    manifest: &Value,
    posted: bool,
) -> Result<()> {
    let mut inputs = Sources::new(root);
    for file in ["review/post-result.json", "review/post-error.json"] {
        ensure!(!inputs.present(file)? || posted, "unselected post receipt");
    }
    if !posted {
        for file in TRANSPORT {
            ensure!(
                !inputs.present(&format!("review/{file}"))?,
                "unselected post transport"
            );
        }
    }
    if posted && gate["delivery_result"] == "failed" {
        let marker = inputs.publication("review/post-current.json")?;
        ensure!(
            manifest["delivery_sources"]["review/post-current.json"]
                == inputs.publication["review/post-current.json"],
            "post marker changed"
        );
        if marker["receipt"]["file"] == "post-error.json" {
            let error = inputs.publication("review/post-error.json")?;
            let (attempt, reason) = crate::post_command::failure_projection(&error);
            ensure!(
                marker["receipt"]["sha256"] == inputs.publication["review/post-error.json"]
                    && gate["delivery_attempt"] == attempt
                    && gate["delivery_reason"] == reason
                    && error["failure_tolerated"].is_boolean()
                    && error["fail_on_post_error"].is_boolean()
                    && error["fail_on_post_error"] != error["failure_tolerated"]
                    && (reason != "missing_token" || error["token_present"] == false),
                "unverified delivery error"
            );
        }
    }
    if gate["delivery_result"] != "confirmed" {
        return Ok(());
    }
    let admission = inputs.json(super::ADMISSION)?;
    let identity =
        serde_json::from_value::<super::RevisionAdmission>(admission.clone())?.validate()?;
    let intent = inputs.json("review/github-review.json")?;
    let graph = inputs.json("review/claim_graph.json")?;
    let receipt = inputs.publication("review/post-result.json")?;
    let mut files = BTreeMap::from([("admission", admission)]);
    for file in TRANSPORT {
        let name = format!("review/{file}");
        if inputs.present(&name)? {
            files.insert(*file, inputs.publication(&name)?);
        }
    }
    // Check all reopened sources against the exact packet just reduced.
    for (group, digests) in [
        ("run_sources", &inputs.run),
        ("delivery_sources", &inputs.publication),
    ] {
        ensure!(
            digests
                .iter()
                .all(|(path, sha)| manifest[group][path] == *sha),
            "changed delivery inputs"
        );
    }
    // Raw server echoes are additional corroboration outside the v1
    // manifest. They cannot override a marker or replace a sealed record.
    if receipt["response"]["delivery_confirmation"]["kind"] == "submitted_review" {
        for file in ["pending-review-stdout.json", "post-stdout.json"] {
            files.insert(file, inputs.publication(&format!("review/{file}"))?);
        }
        ensure!(
            inputs.present("review/post-stderr.txt")?,
            "missing post stderr"
        );
    }
    if inputs.present("review/delivery-reply-payload.json")? {
        files.insert("delivery-reply-payload.json", Value::Null);
    }
    let digest = inputs
        .publication
        .get("review/delivery-retry-decisions.json")
        .ok_or_else(|| anyhow::anyhow!("missing delivery decisions"))?;
    crate::github_delivery::recorded::Records {
        identity: &identity,
        files,
    }
    .check(gate, &receipt, intent, graph, digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finalized_outcome::tests::identity;

    #[test]
    fn review_surface_loads_real_policy_and_checks_limit_before_selection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir(root.join("review"))?;
        let compiler = json!({"inline_comments":[]});
        let terminal = json!({"status":"sufficient"});
        for (file, value) in [
            ("final_compiler_input", &compiler),
            ("terminal_state", &terminal),
        ] {
            std::fs::write(
                root.join(format!("review/{file}.json")),
                serde_json::to_vec(value)?,
            )?;
        }
        let body_policy = crate::ReviewBodyPolicy {
            include_successful_lane_table: true,
            ..Default::default()
        };
        let config = json!({"review_body":body_policy});
        let plan = json!({"selectors":{"max_inline_comments":0}});
        let metrics = json!({"max_inline_comments":0});
        let mut sources = Sources::new(root);
        let saved = ReviewSurface::read(&mut sources, &config, &plan, &metrics, "patch")?;
        assert_eq!(saved.terminal, terminal);
        assert_eq!(saved.compiler, compiler);
        assert!(saved.selected.is_empty());
        assert_eq!(json!(saved.body_policy), json!(body_policy));
        assert_eq!(saved.patch, "patch");
        for limit in [json!(1), json!(false), Value::Null] {
            let forged = json!({"max_inline_comments":limit});
            let result = ReviewSurface::read(&mut Sources::new(root), &config, &plan, &forged, "");
            assert_eq!(
                result.err().map(|error| error.to_string()).as_deref(),
                Some("inconsistent inline limit")
            );
        }
        Ok(())
    }

    #[test]
    fn initial_delivery_distinguishes_missing_public_and_private_review() -> Result<()> {
        use crate::PostingMode;
        assert_eq!(
            initial_delivery(Some("unknown"), PostingMode::ArtifactOnly)?,
            Delivery::NotNeeded {}
        );
        assert_eq!(
            initial_delivery(Some("unknown"), PostingMode::Review)?,
            Delivery::Failed {}
        );
        for posting in [PostingMode::ArtifactOnly, PostingMode::Review] {
            for (kind, expected) in [
                (Some("not_needed"), Delivery::NotNeeded {}),
                (Some("prepared"), Delivery::Prepared {}),
                (Some("failed"), Delivery::Failed {}),
            ] {
                assert_eq!(
                    initial_delivery(kind, posting)?,
                    expected,
                    "{kind:?} {posting:?}"
                );
            }
            for kind in [None, Some("confirmed"), Some("posted")] {
                assert_eq!(
                    initial_delivery(kind, posting).map_err(|e| e.to_string()),
                    Err(String::from("invalid initial delivery"))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn posting_permission_and_gate_status_constrain_both_intent_kinds() -> Result<()> {
        use crate::RunPass;
        let actions = ["opened".to_owned(), "pull_request_other".to_owned()];
        let passing = json!({"conclusion":"pass"});
        let failing = json!({"conclusion":"fail"});
        let unknown = json!({"conclusion":"inconclusive"});
        for (pass, allowed) in [
            (RunPass::Opened, true),
            (RunPass::Manual, true),
            (RunPass::Synchronize, false),
            (RunPass::PullRequestOther, false),
        ] {
            let metrics = json!({"model_mode":"auto","posting":"review","terminal_state":"needs-reviewer-attention",
                "review_payload_status":"prepared"});
            let policy = DeliveryPolicy {
                run_pass: pass,
                metrics: &metrics,
                post_review_on: &actions,
            };
            assert_eq!(
                policy.verify_intent(&passing, true, &Value::Null).is_ok(),
                allowed
            );
            if allowed {
                assert_eq!(
                    policy.verify_intent(&passing, true, &Value::Null)?.key(),
                    "review"
                );
            }
            assert!(policy.verify_intent(&passing, false, &Value::Null).is_err());
            for (status, normal, failed) in [
                ("skipped_pass_policy", !allowed, !allowed),
                ("skipped_empty_smoke", allowed, false),
                ("skipped_gate_failure_artifact_only", false, allowed),
                ("skipped_artifact_only_body", allowed, allowed),
                ("unexpected", false, false),
            ] {
                let mut skipped = metrics.clone();
                skipped["model_mode"] = json!("off");
                skipped["terminal_state"] = json!("artifact-only");
                skipped["review_payload_status"] = json!(status);
                let policy = DeliveryPolicy {
                    metrics: &skipped,
                    ..policy
                };
                let intent = json!({"run_pass":pass.key(),"model_mode":"off","terminal_state":"artifact-only",
                    "status":"skipped","schema_version":1,"github_review_json":null,"review_payload_status":status});
                assert_eq!(
                    policy.verify_intent(&passing, false, &intent).is_ok(),
                    normal,
                    "{pass:?} {status}"
                );
                for gate in [&failing, &unknown] {
                    assert_eq!(
                        policy.verify_intent(gate, false, &intent).is_ok(),
                        failed,
                        "{pass:?} {status}"
                    );
                }
                assert!(policy.verify_intent(&passing, true, &intent).is_err());
                if normal {
                    for (key, value) in [
                        ("status", json!("posted")),
                        ("github_review_json", json!("payload")),
                        ("schema_version", json!(true)),
                        ("review_payload_status", json!("prepared")),
                        ("terminal_state", json!("sufficient")),
                        ("model_mode", json!("auto")),
                        ("run_pass", json!("other")),
                    ] {
                        let mut changed = intent.clone();
                        changed[key] = value;
                        assert!(
                            policy.verify_intent(&passing, false, &changed).is_err(),
                            "{key}"
                        );
                    }
                }
            }
        }
        let metrics = json!({"posting":"artifact-only","model_mode":"auto","review_payload_status":"prepared"});
        let artifact = DeliveryPolicy {
            run_pass: RunPass::Synchronize,
            metrics: &metrics,
            post_review_on: &[],
        };
        assert_eq!(
            artifact.verify_intent(&passing, true, &Value::Null)?.key(),
            "artifact-only"
        );
        assert_eq!(
            artifact
                .verify_intent(&passing, false, &Value::Null)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("posting policy mismatch")
        );
        let mut disabled = metrics.clone();
        disabled["model_mode"] = json!("off");
        for (policy, message) in [
            (
                DeliveryPolicy {
                    metrics: &disabled,
                    ..artifact
                },
                "posting policy mismatch",
            ),
            (
                DeliveryPolicy {
                    metrics: &Value::Null,
                    ..artifact
                },
                "unknown posting mode",
            ),
            (
                DeliveryPolicy {
                    post_review_on: &[String::new()],
                    ..artifact
                },
                "empty posting action",
            ),
        ] {
            assert_eq!(
                policy
                    .verify_intent(&passing, true, &Value::Null)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some(message)
            );
        }
        Ok(())
    }

    #[test]
    fn delivery_joins_the_actual_skip_pass_and_model_mode_even_after_rehashing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir(root.join("review"))?;
        let id = identity(true)?;
        let path = "review/github-review-skip.json";
        let mut gate = json!({"prepared_delivery":{"kind":"not_needed"}, "delivery_result":"not_needed",
            "code_gate_result":"pass","gate_result":"pass","delivery_attempt":"not_attempted",
            "delivery_reason":"public_value_not_needed","publication_result":"not_needed"});
        let terminal = json!({"status":"artifact-only","reviewer_value_present":false,"inline_comments":0,
            "summary_only_findings":0,"substantive_summary_only_findings":0});
        let mut surface = ReviewSurface {
            compiler: Value::Null,
            terminal,
            selected: Vec::new(),
            body_policy: Default::default(),
            patch: "",
        };
        let policy = DeliveryPolicy {
            run_pass: crate::RunPass::Opened,
            metrics: &json!({"model_mode":"off","posting":"artifact-only","terminal_state":"artifact-only",
                "prepared_inline_comments":0,"github_review_comments":0,"prepared_review_body":false,
                "github_review_body_bytes":0,"missing_or_failed_sensor_evidence":0,"missing_or_failed_model_evidence":0,
                "review_payload_status":"skipped_empty_smoke"}),
            post_review_on: &[],
        };
        let intent = json!({"run_pass":"opened","model_mode":"off","terminal_state":"artifact-only",
            "inline_comments":0,"summary_only_findings":0,"missing_or_failed_sensor_evidence":0,
            "missing_or_failed_model_evidence":0,"reason":"No content.",
            "status":"skipped","schema_version":1,"github_review_json":null,"review_payload_status":"skipped_empty_smoke"});
        let raw = serde_json::to_vec(&intent)?;
        std::fs::write(root.join(path), &raw)?;
        gate["prepared_delivery"]["sha256"] = json!(crate::sha256_hex(&raw));
        let mut inputs = Sources::new(root);
        assert_eq!(
            delivery(&mut inputs, &id, &gate, &surface, false, policy)?,
            Delivery::NotNeeded {}
        );
        assert_eq!(inputs.run[path], crate::sha256_hex(&raw));

        // An unavailable investigator has no public delivery obligation
        // in artifact-only mode. The same missing public review stays failed.
        let mut unresolved = gate.clone();
        unresolved["prepared_delivery"]["kind"] = json!("unknown");
        unresolved["delivery_result"] = json!("unknown");
        unresolved["gate_result"] = json!("not_proven");
        unresolved["publication_result"] = json!("not_proven");
        unresolved["delivery_reason"] = json!("post_confirmation_unavailable");
        surface.terminal["status"] = json!("failed-to-review");
        let mut missing = intent.clone();
        missing["terminal_state"] = json!("failed-to-review");
        let raw = serde_json::to_vec(&missing)?;
        std::fs::write(root.join(path), &raw)?;
        unresolved["prepared_delivery"]["sha256"] = json!(crate::sha256_hex(&raw));
        let mut metrics = policy.metrics.clone();
        metrics["terminal_state"] = json!("failed-to-review");
        metrics["posting"] = json!(crate::PostingMode::ArtifactOnly.key());
        let private = DeliveryPolicy {
            metrics: &metrics,
            ..policy
        };
        assert_eq!(
            delivery(
                &mut Sources::new(root),
                &id,
                &unresolved,
                &surface,
                false,
                private
            )?,
            Delivery::NotNeeded {}
        );
        metrics["posting"] = json!(crate::PostingMode::Review.key());
        let public = DeliveryPolicy {
            metrics: &metrics,
            post_review_on: &["opened".to_owned()],
            ..policy
        };
        assert_eq!(
            delivery(
                &mut Sources::new(root),
                &id,
                &unresolved,
                &surface,
                false,
                public
            )?,
            Delivery::Failed {}
        );

        surface.terminal["status"] = json!("artifact-only");
        for changed in [
            json!({"run_pass":"synchronize","model_mode":"off"}),
            json!({"run_pass":"opened","model_mode":"auto"}),
            json!({"run_pass":"opened"}),
            json!({"model_mode":"off"}),
        ] {
            let bytes = serde_json::to_vec(&changed)?;
            std::fs::write(root.join(path), &bytes)?;
            gate["prepared_delivery"]["sha256"] = json!(crate::sha256_hex(&bytes));
            let mut inputs = Sources::new(root);
            assert_eq!(
                delivery(&mut inputs, &id, &gate, &surface, false, policy)
                    .map_err(|error| error.to_string()),
                Err(String::from(
                    "skip intent disagrees with run pass or model mode"
                ))
            );
            assert_eq!(inputs.run[path], crate::sha256_hex(&bytes));
        }
        Ok(())
    }
}
