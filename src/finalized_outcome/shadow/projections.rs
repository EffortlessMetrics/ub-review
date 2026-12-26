//! Compatibility inputs remain separate from deterministic policy. A prepared
//! payload and a positive current delivery transaction have different owners.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::super::{Delivery, Review, ReviewGap, ReviewPolicy, ReviewResult};
use super::{BTreeMap, Sources, checks::Run, digest, rows};
use crate::{SummaryOnlyFinding, revision_identity::RevisionIdentity};

pub(super) fn review(
    sources: &mut Sources<'_>,
    gate: &Value,
    metrics: &Value,
    run: &Run<'_>,
) -> Result<Review> {
    let review = super::invocation::read_projection(&sources.raw("review/review.json")?)?;
    let graph = sources.json("review/claim_graph.json")?;
    let terminal = sources.json("review/terminal_state.json")?;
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
    let compiler = sources.json("review/final_compiler_input.json")?;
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
            && terminal == review["terminal_state"]
            && terminal["status"] == gate["terminal_status"]
            && terminal["status"] == metrics["terminal_state"]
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
                "shared_context_id"
            ]
            .iter()
            .all(|key| metrics[*key] == review[*key])
            && review["proof_requests"] == run.requests
            && review["proof_receipts"] == run.proofs
            && terminal["proof_receipts"] == rows(&run.proofs)?.len()
            && metrics["inline_comments"] == rows(&review["inline_comments"])?.len()
            && terminal["inline_comments"] == inline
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
    pub(super) model_mode: &'a Value,
    pub(super) artifact_only: bool,
}

pub(super) fn delivery(
    sources: &mut Sources<'_>,
    identity: &RevisionIdentity,
    gate: &Value,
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
    if !prepared {
        ensure!(
            intent["run_pass"] == policy.run_pass.key()
                && &intent["model_mode"] == policy.model_mode,
            "skip intent disagrees with run pass or model mode"
        );
    }
    let snapshot = &gate["prepared_delivery"];
    ensure!(
        snapshot["sha256"] == sources.run[path] && prepared == (snapshot["kind"] == "prepared"),
        "delivery intent mismatch"
    );
    let initial = match snapshot["kind"].as_str() {
        Some("not_needed") => Delivery::NotNeeded {},
        Some("prepared") => Delivery::Prepared {},
        // A failed investigator with no artifact-only payload never attempted
        // publication. Keep the investigation failure on its own plane.
        Some("unknown") if policy.artifact_only => Delivery::NotNeeded {},
        Some("failed" | "unknown") => Delivery::Failed {},
        _ => anyhow::bail!("invalid initial delivery"),
    };
    if !posted {
        ensure!(
            !sources.present(marker_path)?
                && gate["delivery_result"] == snapshot["kind"]
                && gate.get("delivery_receipt_sha256").is_none(),
            "unexpected retained post"
        );
        return Ok(initial);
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
        ensure!(
            receipt == intent && gate["delivery_result"] == snapshot["kind"],
            "changed skip receipt"
        );
        return Ok(initial);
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
    fn delivery_joins_the_actual_skip_pass_and_model_mode_even_after_rehashing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir(root.join("review"))?;
        let id = identity(true)?;
        let path = "review/github-review-skip.json";
        let mut gate =
            json!({"prepared_delivery":{"kind":"not_needed"}, "delivery_result":"not_needed"});
        let policy = DeliveryPolicy {
            run_pass: crate::RunPass::Opened,
            model_mode: &json!("off"),
            artifact_only: true,
        };
        let raw = serde_json::to_vec(&json!({"run_pass":"opened","model_mode":"off"}))?;
        std::fs::write(root.join(path), &raw)?;
        gate["prepared_delivery"]["sha256"] = json!(crate::sha256_hex(&raw));
        let mut inputs = Sources::new(root);
        assert_eq!(
            delivery(&mut inputs, &id, &gate, false, policy)?,
            Delivery::NotNeeded {}
        );
        assert_eq!(inputs.run[path], crate::sha256_hex(&raw));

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
                delivery(&mut inputs, &id, &gate, false, policy).map_err(|error| error.to_string()),
                Err(String::from(
                    "skip intent disagrees with run pass or model mode"
                ))
            );
            assert_eq!(inputs.run[path], crate::sha256_hex(&bytes));
        }
        Ok(())
    }
}
