//! Read-only proof accounting for immediate and saved summaries. Neither
//! display counts nor legacy exit status can replace a verified outcome.
use super::{MANIFEST, PLAN, RECEIPTS, RevisionRef, Sources, rows, sources};
use crate::gate::{
    GateRequiredProofCounts, PlannerRequiredProofAccounting, RequiredProofClass,
    build_planner_required_proof_accounting, proof_request_is_gate_required,
    required_proof_receipt_class,
};
use crate::proof::{ProofReceipt, ProofRequest, merge_proof_portfolio_decisions};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

fn configured_counts(
    requests: &[ProofRequest],
    receipts: &[ProofReceipt],
    revision: &RevisionRef,
) -> Result<GateRequiredProofCounts> {
    let mut counts = GateRequiredProofCounts::default();
    for request in requests
        .iter()
        .filter(|r| proof_request_is_gate_required(r))
    {
        ensure!(
            request.schema == crate::artifacts::PROOF_REQUEST_SCHEMA,
            "invalid policy request schema"
        );
        counts.matched += 1;
        let mut matching = receipts
            .iter()
            .filter(|r| r.request_ids.contains(&request.id));
        let class = if let Some(receipt) = matching.next() {
            ensure!(
                receipt.schema == crate::artifacts::PROOF_RECEIPT_SCHEMA
                    && matching.next().is_none()
                    && receipt.revision.as_ref() == Some(revision),
                "ambiguous or stale proof request"
            );
            required_proof_receipt_class(receipt)
        } else {
            RequiredProofClass::Skipped
        };
        counts.passed += usize::from(matches!(class, RequiredProofClass::Passed));
        counts.failed += usize::from(matches!(class, RequiredProofClass::Failed));
        counts.skipped += usize::from(matches!(class, RequiredProofClass::Skipped));
    }
    Ok(counts)
}

fn planner_counts(
    history: &Value,
    receipts: &[ProofReceipt],
    required: usize,
    revision: &RevisionRef,
) -> Result<PlannerRequiredProofAccounting> {
    // Reapply the broker's merge to every round. A late consumer of an
    // earlier command does not replace that command's Required owner.
    let mut decisions = Vec::new();
    for round in rows(&history["rounds"])? {
        let fresh = serde_json::from_value(round["decisions"].clone())?;
        decisions = merge_proof_portfolio_decisions(decisions, fresh);
    }
    let portfolio = serde_json::from_value(json!({"decisions":decisions}))?;
    let planner =
        build_planner_required_proof_accounting(&portfolio, receipts, required, Some(revision));
    Ok(planner)
}

/// Rebuild the two compatibility denominators separately from review and
/// delivery. A gate field and even a matching new digest are not evidence
/// of an executed request or of a broker decision. This read-only replay
/// also preserves missing-task details when unrelated telemetry is lost.
pub(crate) fn check_summary_proofs(
    root: &Path,
    gate: &Value,
) -> Result<PlannerRequiredProofAccounting> {
    let manifest: Value = serde_json::from_slice(&sources::read(root, MANIFEST)?)?;
    let mut inputs = Sources::new(root);
    let requests: Vec<ProofRequest> =
        serde_json::from_slice(&inputs.raw("review/proof_requests.json")?)?;
    let receipts: Vec<ProofReceipt> = serde_json::from_slice(&inputs.raw(RECEIPTS)?)?;
    let history = inputs.json(PLAN)?;
    let revision: RevisionRef = serde_json::from_value(gate["revision"].clone())?;
    ensure!(
        history["schema"] == "ub-review.proof_portfolio_plan.v1"
            && manifest["schema"] == "ub-review.finalization_sources.v1"
            && manifest["revision"] == gate["revision"]
            && history["revision"] == gate["revision"]
            && inputs
                .run
                .iter()
                .all(|(path, hash)| manifest["run_sources"][path] == *hash),
        "missing or changed proof inputs"
    );

    let counts = configured_counts(&requests, &receipts, &revision)?;
    ensure!(
        gate["required_proof"] == json!(counts),
        "configured proof counts changed"
    );

    let planner = planner_counts(&history, &receipts, counts.matched, &revision)?;
    ensure!(
        gate["planner_required_proofs"] == json!(planner),
        "planner proof counts changed"
    );
    Ok(planner)
}

#[cfg(test)]
mod tests {
    use super::super::GATE;
    use super::*;
    use crate::sha256_hex;
    use std::collections::BTreeMap;

    #[test]
    fn check_summary_proofs_counts_distinct_requests_and_rejects_ambiguous_receipts() -> Result<()>
    {
        use crate::{proof::ProofRequest, tests::test_proof_receipt};
        use std::fs;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join("review"))?;
        fs::write(root.join(GATE), "{}")?;
        crate::summary_render::bind_gate_fixture(root)?;
        let mut gate: Value = serde_json::from_slice(&fs::read(root.join(GATE))?)?;
        let revision: RevisionRef = serde_json::from_value(gate["revision"].clone())?;
        let request = |id: &str| ProofRequest {
            schema: "ub-review.proof_request.v1".to_owned(),
            id: id.to_owned(),
            lane: "intelligent-ci-policy".to_owned(),
            requested_by: vec![format!("proof-policy:{id}")],
            command: "cargo check --workspace --locked".to_owned(),
            reason: "compile".to_owned(),
            cost: "focused-build".to_owned(),
            timeout_sec: 300,
            required: true,
            status: "requested".to_owned(),
        };
        let requests = [
            request("one"),
            request("two"),
            request("failed"),
            request("absent"),
        ];
        let mut shared = test_proof_receipt("head_passed", "passed");
        shared.revision = Some(revision.clone());
        shared.request_ids = vec!["one".to_owned(), "two".to_owned()];
        let mut failure = test_proof_receipt("head_failed", "failed");
        failure.revision = Some(revision.clone());
        failure.id = "failure".to_owned();
        failure.request_ids = vec!["failed".to_owned()];
        let decision = |required: bool, request: &str, reason: &str| {
            json!({
                "task_id":"shared","kind":"focused-red-green",
                "status":"deferred","reason":reason, "required":required,
                "estimated_cost_sec":30,"request_ids":[request], "receipt_ids":[]
            })
        };
        let history = json!({
            "schema":"ub-review.proof_portfolio_plan.v1",
            "revision":revision, "rounds":[
                {"decisions":[decision(true,"one","first")]},
                {"decisions":[decision(false,"two","follow-up")]}
            ]
        });
        let write = |receipts: Value| -> Result<()> {
            let mut run = BTreeMap::new();
            for (name, data) in [
                (PLAN, history.clone()),
                ("review/proof_requests.json", json!(requests)),
                (RECEIPTS, receipts),
            ] {
                let raw = serde_json::to_vec(&data)?;
                run.insert(name, sha256_hex(&raw));
                fs::write(root.join(name), raw)?;
            }
            fs::write(
                root.join(MANIFEST),
                serde_json::to_vec(
                    &json!({"schema":"ub-review.finalization_sources.v1","revision":revision,"run_sources":run}),
                )?,
            )?;
            Ok(())
        };
        gate["required_proof"] = json!({"matched":4,"passed":2,"failed":1,"skipped":1});
        gate["planner_required_proofs"] = json!({
            "denominator": crate::gate::PLANNER_REQUIRED_PROOF_DENOMINATOR,
            "gate_required_requests":4,"total":1,"proven":0,"unproven":1,"unproven_tasks":[{
                "task_id":"shared","kind":"focused-red-green","status":"deferred","reason":"follow-up",
                "request_ids":["one","two"],"receipt_ids":[],"receipts_present":false
            }]
        });
        let counts = configured_counts(&requests, &[shared.clone(), failure.clone()], &revision)?;
        assert_eq!(
            json!(planner_counts(
                &history,
                std::slice::from_ref(&shared),
                counts.matched,
                &revision
            )?),
            gate["planner_required_proofs"]
        );
        let mut compared = crate::tests::test_red_green_proof_receipt("discriminating", "failed");
        compared.revision = Some(revision.clone());
        compared.request_ids = vec!["two".to_owned()];
        let planner = planner_counts(&history, &[compared], counts.matched, &revision)?;
        assert_eq!(planner.total, 1);
        assert_eq!(planner.proven, 1);
        assert_eq!(planner.unproven, 0);
        assert_eq!(counts.passed, 2);
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.skipped, 1);
        assert_eq!(counts.matched, 4);
        write(json!([shared, failure]))?;
        assert_eq!(
            json!(check_summary_proofs(root, &gate)?),
            gate["planner_required_proofs"]
        );
        gate["required_proof"]["passed"] = json!(3);
        assert_eq!(
            check_summary_proofs(root, &gate)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("configured proof counts changed")
        );
        gate["required_proof"]["passed"] = json!(2);
        gate["planner_required_proofs"]["proven"] = json!(1);
        assert_eq!(
            check_summary_proofs(root, &gate)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("planner proof counts changed")
        );
        gate["planner_required_proofs"]["proven"] = json!(0);
        write(json!([shared, shared, failure]))?;
        assert_eq!(
            check_summary_proofs(root, &gate)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("ambiguous or stale proof request")
        );
        shared.revision = None;
        write(json!([shared, failure]))?;
        assert_eq!(
            check_summary_proofs(root, &gate)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("ambiguous or stale proof request")
        );
        Ok(())
    }
}
