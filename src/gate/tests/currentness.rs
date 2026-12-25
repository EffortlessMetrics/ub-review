//! Revision-bound evidence through the gate and summary consumers.

use super::{
    PlannerPortfolioSnapshot, PlannerPortfolioTask, assert_planner_receipt_ineligible,
    build_planner_required_proof_accounting, deferred_required_portfolio_task, planner_gate,
    planner_revision, planner_task_receipt, required_portfolio, test_plan,
};
use crate::{ProofReceipt, RevisionRef};
use anyhow::Result;
use std::fs;

/// Follow the public artifact boundary from a serialized proof receipt
/// through the gate and the summary command (#1457). Only one field of
/// the otherwise eligible receipt changes in each negative control.
#[test]
fn planner_currentness_requires_the_complete_admitted_revision() -> Result<()> {
    use crate::revision_admission::{REVISION_ADMISSION_SCHEMA, RevisionAdmission};
    use crate::revision_identity::{CommitTree, ReviewSemantics, RevisionIdentity};
    use serde_json::{Value, json};
    let diff = crate::tests::test_diff();
    let base = CommitTree::new("base", &"1".repeat(40), &"2".repeat(40))?;
    let head = CommitTree::new("head", &"3".repeat(40), &"4".repeat(40))?;
    let merge = CommitTree::new("merge", &"5".repeat(40), &"6".repeat(40))?;
    let identity = RevisionIdentity::new(
        base,
        head.clone(),
        merge.clone(),
        Some(merge.clone()),
        ReviewSemantics::MergeResult,
        &RevisionIdentity::changed_paths_digest(&diff.changed_files),
        &RevisionIdentity::diff_digest(diff.patch.as_bytes()),
    )?;
    let admission = RevisionAdmission {
        schema: REVISION_ADMISSION_SCHEMA.to_owned(),
        identity_canonical: identity.canonical_form(),
        identity_digest: identity.identity_digest(),
        semantics: "merge_result".to_owned(),
        reviewed_commit_oid: merge.commit_oid().to_owned(),
        pr_head_commit: Some(head.commit_oid().to_owned()),
        worktree_dirty: false,
    };
    admission.validate()?;
    let admitted_revision = RevisionRef::from_admission(&admission);
    let mut baseline = planner_task_receipt("head_passed", "passed");
    baseline.test_patch_mode = "base-plus-tests".to_owned();
    baseline.revision = Some(admitted_revision.clone());
    let plan = test_plan(Vec::new());
    let mut errors = Vec::new();
    for (field, value) in [
        ("current", Value::Null),
        ("digest", json!("c".repeat(64))),
        ("semantics", json!("candidate_head")),
        ("reviewed_commit", json!(head.commit_oid())),
        ("missing", Value::Null),
    ] {
        let mut wire = serde_json::to_value(&baseline)?;
        match field {
            "current" => {}
            "missing" => wire["revision"] = Value::Null,
            _ => wire["revision"][field] = value,
        }
        let receipt: ProofReceipt = serde_json::from_value(wire)?;
        let gate = planner_gate(
            Some(required_portfolio()),
            &[receipt],
            Some(&admitted_revision),
        );
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("input"))?;
        fs::create_dir_all(out.join("review"))?;
        fs::write(
            out.join("input/revision-admission.json"),
            serde_json::to_vec(&admission)?,
        )?;
        fs::write(
            out.join("input/diff-context.json"),
            serde_json::to_vec(&diff)?,
        )?;
        fs::write(out.join("plan.json"), serde_json::to_vec(&plan)?)?;
        fs::write(
            out.join("resolved-plan.json"),
            serde_json::to_vec(&json!({
                "schema": crate::artifacts::RESOLVED_PLAN_SCHEMA, "run_pass": "manual"
            }))?,
        )?;
        // This fixture reconstructs a completed packet, so provide the
        // attempt boundaries that distinguish it from an interrupted retry.
        let events = crate::EventLog::open(&out.join("events.ndjson"))?;
        events.append("run_started", json!({"run_pass":"manual","dry_run":false}))?;
        events.append("run_finished", json!({"run_dir":out}))?;
        events.sync()?;
        let gate_path = out.join("review/gate_outcome.json");
        fs::write(&gate_path, serde_json::to_vec(&gate)?)?;
        let summarize = || -> Result<String> {
            crate::cmd_summary(crate::cli::SummaryArgs {
                run_dir: out.to_owned(),
            })?;
            Ok(fs::read_to_string(out.join("running-summary.md"))?)
        };
        // Even the current receipt cannot prove a modern *saved* result
        // from a gate-only packet. These are separate trust boundaries.
        let incomplete = summarize()?;
        assert!(
            incomplete.contains("Gate: unavailable. The proof totals could not be verified."),
            "{field}: {incomplete}"
        );
        assert!(!incomplete.contains("Required planner proofs:"), "{field}");
        assert!(
            !incomplete.contains("Required planner proof unproven:"),
            "{field}"
        );
        let saved: Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
        assert_eq!(saved, json!(gate));
        // Keep all five original currentness assertions for the historical
        // gate-only reader, including the eligible positive control.
        let converted = crate::summary_render::write_pre_transaction_gate_fixture(out)?;
        let summary = summarize()?;
        let legacy: Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
        assert_eq!(legacy, converted);
        assert_eq!(
            legacy["planner_required_proofs"],
            saved["planner_required_proofs"]
        );
        assert_eq!(legacy["revision"], saved["revision"]);
        assert!(!summary.contains("Shadow CI"));
        assert_eq!(saved["revision"], json!(admitted_revision));
        assert_eq!(
            saved["conclusion"], "pass",
            "planner evidence must stay advisory"
        );
        assert_eq!(saved["required_proof"]["matched"], 0);
        let expected = usize::from(field == "current");
        let counts = &saved["planner_required_proofs"];
        let summary_line = format!("Required planner proofs: `{expected}/1` proven");
        if counts["total"] != 1
            || counts["proven"] != expected
            || counts["unproven"] != 1 - expected
            || !summary.contains(&summary_line)
            || summary.contains("Required planner proof unproven:") != (expected == 0)
        {
            errors.push((
                field,
                counts["proven"].clone(),
                summary
                    .lines()
                    .find(|s| s.contains("Required planner proofs"))
                    .map(str::to_owned),
            ));
        }
    }
    assert!(
        errors.is_empty(),
        "unexpected gate/summary credit: {errors:?}"
    );
    Ok(())
}

#[test]
fn a_shared_receipt_counts_each_required_task_once_in_portfolio_order() {
    let revision = planner_revision();
    let mut receipt = planner_task_receipt("head_passed", "passed");
    receipt.revision = Some(revision.clone());
    receipt.test_patch_mode = "base-plus-tests".to_owned();
    receipt.request_ids = ["one", "two", "two", " "].map(str::to_owned).to_vec();
    let task = |name: &str, requests: &[&str], required| PlannerPortfolioTask {
        task_id: name.to_owned(),
        request_ids: requests.iter().map(|s| (*s).to_owned()).collect(),
        ..deferred_required_portfolio_task(required)
    };
    let portfolio = PlannerPortfolioSnapshot {
        decisions: vec![
            task("first", &["one", "two"], true),
            task("b", &["missing"], true),
            task("second", &["other", "two"], true),
            task("optional", &["missing"], false),
            task("a", &[" "], true),
        ],
    };
    let receipts = [receipt.clone(), receipt];
    let accounting =
        build_planner_required_proof_accounting(&portfolio, &receipts, 7, Some(&revision));
    assert_eq!(accounting.gate_required_requests, 7);
    assert_eq!(
        (accounting.total, accounting.proven, accounting.unproven),
        (4, 2, 2)
    );
    assert_eq!(
        accounting
            .unproven_tasks
            .iter()
            .map(|task| task.task_id.as_str())
            .collect::<Vec<_>>(),
        ["b", "a"]
    );
    assert_eq!(
        build_planner_required_proof_accounting(&portfolio, &receipts, 7, None).proven,
        0
    );
}

#[test]
fn malformed_or_unknown_receipt_identity_cannot_prove_a_task() -> Result<()> {
    let mut receipt = planner_task_receipt("head_passed", "passed");
    receipt.revision = Some(planner_revision());
    receipt.test_patch_mode = "base-plus-tests".to_owned();
    let mut unknown = receipt.clone();
    unknown.schema = "ub-review.proof_receipt.v999".to_owned();
    assert_planner_receipt_ineligible(unknown)?;
    let mut malformed_mode = receipt.clone();
    malformed_mode.test_patch_mode.clear();
    assert_planner_receipt_ineligible(malformed_mode)?;

    // Equality with a malformed current reference does not identify a revision.
    let invalid = RevisionRef {
        reviewed_commit: "0".repeat(40),
        ..planner_revision()
    };
    receipt.revision = Some(invalid.clone());
    let accounting = build_planner_required_proof_accounting(
        &required_portfolio(),
        &[receipt],
        0,
        Some(&invalid),
    );
    assert_eq!(accounting.proven, 0);
    assert_eq!(accounting.unproven, 1);
    Ok(())
}

#[test]
fn unadmitted_gate_cannot_borrow_a_receipt_revision() -> Result<()> {
    let mut receipt = planner_task_receipt("head_passed", "passed");
    receipt.revision = Some(planner_revision());
    receipt.test_patch_mode = "base-plus-tests".to_owned();
    let admitted_revision = None;
    let gate = planner_gate(Some(required_portfolio()), &[receipt], admitted_revision);
    assert_eq!(gate.revision.as_ref(), admitted_revision);
    let accounting = gate
        .planner_required_proofs
        .ok_or_else(|| anyhow::anyhow!("required planner proof missing"))?;
    assert_eq!((accounting.proven, accounting.unproven), (0, 1));
    assert_eq!(gate.conclusion, "pass");
    Ok(())
}

#[test]
fn portfolio_cannot_assemble_credit_across_disjoint_receipts() -> Result<()> {
    let admitted = planner_revision();
    let mut comparison = crate::tests::test_red_green_proof_receipt("discriminating", "failed");
    comparison.revision = Some(admitted.clone());
    comparison.request_ids = vec!["proof-intent-48940c2f9ea4a58c".to_owned()];
    let mut stale = comparison.clone();
    stale.revision = Some(RevisionRef {
        reviewed_commit: "c".repeat(40),
        ..admitted.clone()
    });
    let mut unrelated = comparison.clone();
    unrelated.request_ids = vec!["another-task".to_owned()];
    let mut incomplete = comparison.clone();
    incomplete.commands[1].timed_out = true;
    incomplete.commands[1].exit_code = None;
    let receipts = [stale, unrelated, incomplete, comparison];
    for (expected, receipts) in [(0, &receipts[..3]), (1, &receipts[..])] {
        let gate = planner_gate(Some(required_portfolio()), receipts, Some(&admitted));
        let accounting = gate
            .planner_required_proofs
            .ok_or_else(|| anyhow::anyhow!("missing proof accounting"))?;
        assert_eq!(
            (accounting.total, accounting.proven, accounting.unproven),
            (1, expected, 1 - expected)
        );
        assert_eq!(gate.required_proof.matched, 0);
        assert_eq!(gate.conclusion, "pass");
    }
    Ok(())
}
