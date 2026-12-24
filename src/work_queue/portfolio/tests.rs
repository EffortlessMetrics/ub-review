use super::*;
use serde_json::{Value, json};

fn revision() -> RevisionRef {
    RevisionRef {
        digest: "c".repeat(64),
        reviewed_commit: "e".repeat(40),
        semantics: "candidate_head".to_owned(),
    }
}

fn receipt(id: &str) -> ProofReceipt {
    ProofReceipt {
        schema: PROOF_RECEIPT_SCHEMA.to_owned(),
        id: id.to_owned(),
        kind: "focused-head".to_owned(),
        revision: Some(revision()),
        head: "HEAD".to_owned(),
        base: "main".to_owned(),
        test_patch_mode: "head-only".to_owned(),
        requested_by: vec!["tests".to_owned()],
        request_ids: vec!["request".to_owned()],
        commands: Vec::new(),
        result: "skipped_profile".to_owned(),
        reason: "not admitted in this profile".to_owned(),
    }
}

fn round(phase: ProofExecutionPhase, id: &str, link: Option<&str>) -> PortfolioRound {
    let task = ProofPortfolioCandidateTask {
        id: id.to_owned(),
        kind: "focused-head".to_owned(),
        required: false,
        estimated_cost_sec: 10,
        request_ids: vec!["request".to_owned()],
    };
    let status = match link {
        Some(other) if other == id => "answered_by_existing_receipt",
        Some(_) => "satisfied_by_existing_evidence",
        None => "deferred_by_safe_wind_down",
    };
    let decision = ProofPortfolioDecision {
        task_id: task.id.clone(),
        kind: task.kind.clone(),
        status: status.to_owned(),
        reason: "test decision".to_owned(),
        required: false,
        estimated_cost_sec: 10,
        request_ids: task.request_ids.clone(),
        receipt_ids: link.into_iter().map(str::to_owned).collect(),
    };
    PortfolioRound {
        phase,
        plan: PortfolioSnapshot {
            candidates: vec![task],
            decisions: vec![decision],
        },
        produced_receipt_ids: Vec::new(),
    }
}

#[test]
fn replay_keeps_impact_and_separates_physical_receipts_from_consumers() -> Result<()> {
    use ProofExecutionPhase::*;
    let mut first = round(InitialImpact, "impact", Some("impact"));
    first.produced_receipt_ids.push("impact".to_owned());
    let rounds = [
        first,
        round(ModelRequest, "another", Some("impact")),
        round(FollowUp, "impact", None),
        round(FollowUp, "later", Some("missing")),
        round(FollowUp, "missing", Some("missing")),
    ];
    let receipts = [receipt("unplanned"), receipt("impact")];
    let bindings = BTreeMap::from([
        (
            "impact".to_owned(),
            vec!["request".to_owned(), "late".to_owned()],
        ),
        ("other".to_owned(), vec!["unrelated".to_owned()]),
    ]);
    let (plan, terminal) = project(&revision(), &rounds, &receipts, &bindings)?;
    let view: Value = serde_json::from_slice(&terminal)?;
    let history: Value = serde_json::from_slice(&plan)?;
    let replay: Vec<PortfolioRound> = serde_json::from_value(history["rounds"].clone())?;
    assert_eq!(
        project(&revision(), &replay, &receipts, &bindings)?,
        (plan.clone(), terminal)
    );
    assert_eq!(view["schema"], "ub-review.proof_portfolio_terminal.v1");
    assert_eq!(history["schema"], "ub-review.proof_portfolio_plan.v1");
    assert_eq!(history["revision"], view["revision"]);
    assert_eq!(view["revision"], json!(revision()));
    assert_eq!(view["source_plan_sha256"], sha256_hex(&plan));
    assert_eq!(
        view["source_receipts_sha256"],
        sha256_hex(&serde_json::to_vec_pretty(&receipts)?)
    );
    assert_eq!(view["missing_receipt_ids"], json!(["missing"]));
    assert_eq!(
        view["receipts"],
        json!([
            {"id":"unplanned", "kind":"focused-head", "source_index":0, "result":"skipped_profile", "request_ids":["request"]},
            {"id":"impact", "kind":"focused-head", "source_index":1, "result":"skipped_profile", "request_ids":["request"], "round":0, "candidate_id":"impact"}
        ])
    );
    let tasks = view["candidates"]
        .as_array()
        .context("terminal candidates")?;
    assert_eq!(tasks.len(), 4);
    assert_eq!(tasks[0]["id"], "another");
    assert_eq!(tasks[0]["shared_evidence_ids"], json!(["impact"]));
    assert_eq!(tasks[0]["receipt_state"], "no_receipt");
    assert_eq!(tasks[1]["rounds"], json!([0, 2]));
    assert_eq!(tasks[1]["request_ids"], json!(["late", "request"]));
    assert_eq!(
        history["rounds"][0]["candidates"][0]["request_ids"],
        json!(["request"])
    );
    assert_eq!(history["planner_request_ids"], json!(bindings));
    assert_eq!(tasks[1]["receipt_state"], "receipt_recorded");
    assert_eq!(tasks[3]["id"], "missing");
    assert_eq!(tasks[3]["receipt_state"], "missing_receipt");
    Ok(())
}

#[test]
fn ambiguous_direct_links_duplicates_and_cross_revision_receipts_fail_closed() -> Result<()> {
    use ProofExecutionPhase::*;
    let base = || round(InitialImpact, "task", Some("task"));
    let receipts = [receipt("task")];
    let rev = revision();
    let reject = |plans: &[PortfolioRound], rows: &[ProofReceipt], expected: &str| -> Result<()> {
        let error = project(&rev, plans, rows, &BTreeMap::new())
            .err()
            .context("accepted an ambiguous history")?;
        assert!(error.to_string().contains(expected), "{error:#}");
        Ok(())
    };
    let mut task = base();
    task.plan.decisions[0].receipt_ids = vec!["wrong".to_owned()];
    reject(&[task], &receipts, "ambiguous direct")?;
    let mut task = base();
    task.plan.candidates.push(task.plan.candidates[0].clone());
    reject(&[task], &receipts, "duplicate portfolio candidate")?;
    let mut task = base();
    task.plan.decisions.clear();
    reject(&[task], &receipts, "missing portfolio decisions")?;
    let mut first = base();
    let mut second = base();
    first.produced_receipt_ids.push("task".to_owned());
    second.produced_receipt_ids.push("task".to_owned());
    reject(&[first, second], &receipts, "receipt producer")?;
    let mut task = base();
    task.plan.candidates[0].kind = "focused-build".to_owned();
    reject(
        &[base(), task],
        &receipts,
        "conflicting portfolio task kind",
    )?;
    let mut wrong = receipt("task");
    wrong.kind = "focused-build".to_owned();
    reject(&[base()], &[wrong], "conflicting portfolio receipt kind")?;
    for result in ["skipped_profile", "head_failed"] {
        let mut other = receipt("task");
        other.result = result.to_owned();
        reject(
            &[base()],
            &[receipt("task"), other],
            "duplicate proof receipt",
        )?;
    }
    let mut stale = receipt("task");
    stale.revision = Some(RevisionRef {
        digest: "d".repeat(64),
        ..revision()
    });
    reject(&[base()], &[stale], "different revision")?;
    Ok(())
}

#[test]
fn stale_publication_is_invalidated_before_input_validation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("review"))?;
    let rows = [receipt("unplanned")];
    fs::write(root.join(RECEIPTS), serde_json::to_vec_pretty(&rows)?)?;
    publish_terminal_portfolio(root, &revision(), &[], &rows, &[])?;
    let original = fs::read(root.join(TERMINAL))?;
    publish_terminal_portfolio(root, &revision(), &[], &rows, &[])?;
    assert_eq!(fs::read(root.join(TERMINAL))?, original);
    fs::write(root.join(RECEIPTS), b"[]")?;
    assert!(publish_terminal_portfolio(root, &revision(), &[], &rows, &[]).is_err());
    assert!(!root.join(TERMINAL).exists());
    assert!(!root.join(PLAN).exists());
    fs::create_dir(root.join(PLAN_TMP))?;
    assert!(publish_terminal_portfolio(root, &revision(), &[], &[], &[]).is_err());
    assert!(!root.join(TERMINAL).exists());
    Ok(())
}
