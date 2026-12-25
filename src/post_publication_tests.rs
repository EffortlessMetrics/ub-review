use super::*;

pub(crate) fn write_candidate(root: &Path, head: &str) -> Result<RevisionRef> {
    use crate::revision_identity::{CommitTree, ReviewSemantics, RevisionIdentity};
    let pair = CommitTree::new("head", head, &"c".repeat(40))?;
    let identity = RevisionIdentity::new(
        CommitTree::new("base", &"1".repeat(40), &"2".repeat(40))?,
        pair.clone(),
        pair,
        None,
        ReviewSemantics::CandidateHead,
        &RevisionIdentity::changed_paths_digest(["src/lib.rs"]),
        &RevisionIdentity::diff_digest(b"candidate fixture"),
    )?;
    let reference = identity.revision_ref();
    let admission = crate::revision_admission::RevisionAdmission {
        schema: crate::revision_admission::REVISION_ADMISSION_SCHEMA.to_owned(),
        identity_canonical: identity.canonical_form(),
        identity_digest: reference.digest.clone(),
        semantics: reference.semantics.clone(),
        reviewed_commit_oid: head.to_owned(),
        pr_head_commit: Some(head.to_owned()),
        worktree_dirty: false,
    };
    fs::create_dir_all(root.join("input"))?;
    fs::write(
        root.join("input/revision-admission.json"),
        serde_json::to_vec(&admission)?,
    )?;
    Ok(reference)
}

fn bind_skip(args: &PostArgs) -> Result<()> {
    let mut value = gate(args)?;
    value["prepared_delivery"] = serde_json::json!({
        "kind": "not_needed",
        "sha256": sha256_hex(&fs::read(github_review_skip_path(&args.review_json))?),
    });
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    Ok(())
}

fn fixture_decisions() -> String {
    serde_json::json!([{
        "identity": {
            "exact_head_sha": "b".repeat(40), "claim_id": "claim-1", "action": "inline",
            "path":"src/lib.rs", "line":2, "side":"RIGHT","source_thread_id":null,
            "expected_body_digest": sha256_hex(b"The authored fixture demonstrates a missing boundary assertion.")
        },
        "status":"confirmed_current_head",
        "observation":{"source":"pending_review","comment_id":"18"}
    }]).to_string()
}

fn fixture() -> Result<(tempfile::TempDir, PostArgs)> {
    let temp = tempfile::tempdir()?;
    let out = temp.path().join("review");
    fs::create_dir_all(&out)?;
    let args = PostArgs {
        review_json: out.join("github-review.json"),
        diff_patch: Some(out.join("diff.patch")),
        out,
        github_token: None,
        repo: Some("Example/review-fixture".to_owned()),
        pull_number: Some(9),
        github_api_url: "https://fixture.invalid".to_owned(),
        fail_on_post_error: false,
    };
    fs::write(
        &args.review_json,
        br#"{"event":"COMMENT","body":"Authored synthetic review.","comments":[{"path":"src/lib.rs","line":2,"side":"RIGHT","body":"[tests] The authored fixture demonstrates a missing boundary assertion."}]}"#,
    )?;
    fs::write(
        args.out.join("diff.patch"),
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n pub fn count() -> usize {\n+    let value = 1;\n     1\n",
    )?;
    fs::write(
        args.out.join("delivery-retry-decisions.json"),
        fixture_decisions(),
    )?;
    let revision = write_candidate(temp.path(), &"b".repeat(40))?;
    fs::write(
        args.out.join("claim_graph.json"),
        serde_json::to_vec(&serde_json::json!({"revision": revision}))?,
    )?;
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema":"ub-review.gate_outcome.v1", "publication_result":"not_proven",
        "analysis_result":"findings", "conclusion":"pass", "gate_result":"not_proven",
        "code_gate_result":"pass", "not_proven_reasons":["publication: prepared"],
            "revision":revision,
            "prepared_delivery":{"kind":"prepared","sha256":sha256_hex(&fs::read(&args.review_json)?)}
        }))?,
    )?;
    Ok((temp, args))
}

fn gate(args: &PostArgs) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&fs::read(
        args.out.join("gate_outcome.json"),
    )?)?)
}

fn success(args: &PostArgs) -> serde_json::Value {
    serde_json::json!({"schema_version":1,"status":"ok","repo":"Example/review-fixture",
        "repo_valid":true,"pull_number":9,"review_json":args.review_json.display().to_string(),
        "review_json_exists":true,"review_json_valid":true,"token_present":true,"payload_written":true,
        "http_status":200,"comments":1,"response":{"id":17,"state":"COMMENTED","commit_id":"b".repeat(40),
        "delivery_confirmation":{"kind":"submitted_review","exact_head_sha":"b".repeat(40),
            "planned_count":1,"confirmed_count":1,"decisions_sha256":sha256_hex(fixture_decisions().as_bytes())}}})
}

fn snapshot(args: &PostArgs) -> Result<PostPublication> {
    begin_post_publication(args)?.ok_or_else(|| anyhow::anyhow!("missing publication fixture"))
}

#[test]
fn publication_bytes_enforces_its_limit_and_preserves_exact_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("bounded.json");
    fs::write(&path, b"exact bytes")?;
    assert_eq!(publication_bytes(&path)?, b"exact bytes");
    fs::write(&path, vec![b'x'; 1_048_576])?;
    assert_eq!(publication_bytes(&path)?.len(), 1_048_576);
    fs::write(&path, vec![b'x'; 1_048_577])?;
    let error = publication_bytes(&path)
        .err()
        .ok_or_else(|| anyhow::anyhow!("oversized input accepted"))?;
    assert_eq!(error.to_string(), "publication input exceeds 1 MiB");
    fs::remove_file(&path)?;
    assert!(publication_bytes(&path).is_err());
    Ok(())
}

#[test]
fn publication_reader_stops_after_the_first_oversized_byte() -> Result<()> {
    let mut input = std::io::Cursor::new(vec![b'x'; 2_097_152]);
    let error = publication_reader_bytes(&mut input)
        .err()
        .ok_or_else(|| anyhow::anyhow!("oversized reader accepted"))?;
    assert_eq!(error.to_string(), "publication input exceeds 1 MiB");
    // An unbounded read returns the same error, but consumes the whole input.
    assert_eq!(input.position(), 1_048_577);
    Ok(())
}

#[test]
fn oversized_begin_inputs_return_the_size_error_without_changing_the_gate() -> Result<()> {
    for oversized_gate in [true, false] {
        let (_temp, args) = fixture()?;
        assert!(begin_post_publication(&args)?.is_some());
        let gate_path = args.out.join("gate_outcome.json");
        let input_path = if oversized_gate {
            gate_path.clone()
        } else {
            args.review_json.clone()
        };
        fs::write(input_path, vec![b'x'; 1_048_577])?;
        let before = sha256_hex(&fs::read(&gate_path)?);
        let error = begin_post_publication(&args)
            .err()
            .ok_or_else(|| anyhow::anyhow!("oversized begin input accepted"))?;
        assert_eq!(error.to_string(), "publication input exceeds 1 MiB");
        assert_eq!(sha256_hex(&fs::read(&gate_path)?), before);
    }
    Ok(())
}

#[test]
fn oversized_finalize_inputs_return_the_size_error_without_changing_the_gate() -> Result<()> {
    for oversized_gate in [true, false] {
        let (_temp, args) = fixture()?;
        let publication = snapshot(&args)?;
        finalize_post_publication(&args, &publication, &success(&args))?;
        assert_eq!(gate(&args)?["publication_result"], "posted");
        let publication = snapshot(&args)?;
        let gate_path = args.out.join("gate_outcome.json");
        let input_path = if oversized_gate {
            gate_path.clone()
        } else {
            args.review_json.clone()
        };
        fs::write(input_path, vec![b'x'; 1_048_577])?;
        let before = sha256_hex(&fs::read(&gate_path)?);
        let error = finalize_post_publication(&args, &publication, &success(&args))
            .err()
            .ok_or_else(|| anyhow::anyhow!("oversized finalize input accepted"))?;
        assert_eq!(error.to_string(), "publication input exceeds 1 MiB");
        assert_eq!(sha256_hex(&fs::read(&gate_path)?), before);
    }
    Ok(())
}

#[test]
fn publication_source_removes_only_owned_projection_fields_and_reasons() -> Result<()> {
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["not_proven_reasons"] =
        serde_json::json!(["publication: prepared", "model-coverage: unavailable"]);
    value["delivery_receipt_sha256"] = "old".into();
    let source = publication_source(value)?;
    assert_eq!(source["code_gate_result"], "pass");
    assert_eq!(source["analysis_result"], "findings");
    assert_eq!(
        source["not_proven_reasons"],
        serde_json::json!(["model-coverage: unavailable"])
    );
    assert!(source.get("publication_result").is_none());
    assert!(source.get("gate_result").is_none());
    assert!(source.get("delivery_receipt_sha256").is_none());
    assert!(publication_source(serde_json::json!([])).is_err());
    assert!(publication_source(serde_json::json!({"schema":"unsupported"})).is_err());
    Ok(())
}

#[test]
fn begin_post_publication_freezes_payload_and_independent_source() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication =
        begin_post_publication(&args)?.ok_or_else(|| anyhow::anyhow!("publication absent"))?;
    assert_eq!(publication.path, args.out.join("gate_outcome.json"));
    assert_eq!(
        publication.review_sha256,
        Some(sha256_hex(&fs::read(&args.review_json)?))
    );
    assert_eq!(publication.source["code_gate_result"], "pass");
    assert_eq!(publication.source["analysis_result"], "findings");
    assert_eq!(publication.expected_pull_number, Some(9));
    assert!(!publication.not_needed);
    assert_eq!(gate(&args)?["gate_result"], "not_proven");
    Ok(())
}

#[test]
fn positive_review_id_requires_a_positive_integer_without_type_coercion() {
    let results = [
        17.into(),
        "17".into(),
        0.into(),
        (-1).into(),
        true.into(),
        "invalid".into(),
    ]
    .map(|value: serde_json::Value| positive_review_id(&value));
    assert_eq!(results, [true, true, false, false, false, false]);
}

#[test]
fn project_publication_result_refreshes_publication_without_erasing_code_uncertainty() -> Result<()>
{
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["not_proven_reasons"] =
        serde_json::json!(["publication: old", "model-coverage: unavailable"]);
    project_publication_result(&mut value, "new")?;
    assert_eq!(value["gate_result"], "not_proven");
    assert_eq!(
        value["not_proven_reasons"],
        serde_json::json!(["model-coverage: unavailable", "publication: new"])
    );
    value["publication_result"] = "posted".into();
    project_publication_result(&mut value, "confirmed")?;
    assert_eq!(value["gate_result"], "pass");
    assert_eq!(
        value["not_proven_reasons"],
        serde_json::json!(["model-coverage: unavailable"])
    );
    Ok(())
}

#[test]
fn post_publication_state_distinguishes_current_success_and_blocked_payload() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    assert_eq!(
        post_publication_state(&args, &publication, &success(&args)),
        (
            "posted",
            "confirmed",
            "attempted",
            "current_revision_confirmed"
        )
    );
    assert_eq!(
        post_publication_state(
            &args,
            &publication,
            &serde_json::json!({"schema_version":1,"status":"failed","failure_stage":"payload_validation"})
        ),
        ("failed", "failed", "blocked", "post_failed")
    );
    assert_eq!(
        post_publication_state(
            &args,
            &publication,
            &serde_json::json!({"schema_version":2})
        ),
        ("not_proven", "unknown", "unknown", "invalid_post_receipt")
    );
    Ok(())
}

#[test]
fn saved_failure_projection_never_infers_a_write_from_the_error_name() {
    use serde_json::json;
    for (stage, attempted, kind) in [
        ("preflight", "blocked", "missing_token"),
        ("preflight", "blocked", "prepared_review_changed"),
        ("preflight", "blocked", "prepared_skip_changed"),
        ("preflight", "blocked", "invalid_publication_revision"),
        ("preflight", "blocked", "claim_revision_mismatch"),
        ("preflight", "blocked", "stale_head"),
        ("network_post", "attempted", "stale_head"),
        ("network_post", "attempted", "invalid_delivery_id"),
        ("network_post", "attempted", "remote_outcome_unknown"),
        ("network_post", "attempted", "receipt_persistence"),
        ("network_post", "attempted", "body_unconfirmed"),
        ("reconciliation", "not_attempted", "body_unconfirmed"),
        (
            "reconciliation",
            "not_attempted",
            "previous_attempt_unresolved",
        ),
    ] {
        assert_eq!(
            failure_projection(&json!({"failure_stage":stage,"error_kind":kind})),
            (attempted, kind)
        );
    }
    assert_eq!(
        failure_projection(&json!({"failure_stage":"payload_validation",
        "error_kind":"invalid_review_payload"})),
        ("blocked", "post_failed")
    );
    assert_eq!(failure_projection(&json!({})), ("unknown", "post_failed"));
}

#[test]
fn receipt_state_preserves_unknown_status_and_failure_stage_tuples() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let receipts = [
        serde_json::json!({"schema_version":1, "status":"unrecognized"}),
        serde_json::json!({"schema_version":1}),
        serde_json::json!({"schema_version":1, "status":"failed", "failure_stage":"unrecognized"}),
        serde_json::json!({"schema_version":1, "status":"failed"}),
        serde_json::json!({"schema_version":1, "status":"failed", "failure_stage":"preflight"}),
        serde_json::json!({"schema_version":1, "status":"failed", "failure_stage":"network_post"}),
    ];
    let states = receipts
        .iter()
        .map(|receipt| post_publication_state(&args, &publication, receipt))
        .collect::<Vec<_>>();
    let unavailable = (
        "not_proven",
        "unknown",
        "unknown",
        "post_confirmation_unavailable",
    );
    let failed_unknown = ("failed", "failed", "unknown", "post_failed");
    assert_eq!(
        states,
        [
            unavailable,
            unavailable,
            failed_unknown,
            failed_unknown,
            ("failed", "failed", "blocked", "post_failed"),
            ("failed", "failed", "attempted", "post_failed"),
        ]
    );
    Ok(())
}

#[test]
fn post_publication_state_checks_both_http_success_boundaries() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let mut states = Vec::new();
    for status in [199, 200, 299, 300] {
        let mut receipt = success(&args);
        receipt["http_status"] = status.into();
        states.push(post_publication_state(&args, &publication, &receipt));
    }
    let unconfirmed = (
        "not_proven",
        "unknown",
        "attempted",
        "post_confirmation_unverifiable",
    );
    let confirmed = (
        "posted",
        "confirmed",
        "attempted",
        "current_revision_confirmed",
    );
    assert_eq!(states, [unconfirmed, confirmed, confirmed, unconfirmed]);
    Ok(())
}

#[test]
fn post_publication_state_requires_the_frozen_expected_pull_number() -> Result<()> {
    let (_temp, mut args) = fixture()?;
    let mut publication = snapshot(&args)?;
    args.pull_number = None; // Frozen resolution still names PR 9.
    assert_eq!(
        post_publication_state(&args, &publication, &success(&args)).0,
        "posted"
    );
    publication.expected_pull_number = None;
    assert_eq!(
        post_publication_state(&args, &publication, &success(&args)).0,
        "not_proven"
    );
    publication.expected_pull_number = Some(10);
    assert_eq!(
        post_publication_state(&args, &publication, &success(&args)).0,
        "not_proven"
    );
    Ok(())
}

#[test]
fn prepared_only_is_unconfirmed_and_old_result_is_not_reused() -> Result<()> {
    let (_temp, args) = fixture()?;
    fs::write(
        args.out.join("post-result.json"),
        serde_json::to_vec(&success(&args))?,
    )?;
    let _snapshot = snapshot(&args)?;
    let value = gate(&args)?;
    assert_eq!(value["publication_result"], "not_proven");
    assert_eq!(value["delivery_result"], "prepared");
    assert_eq!(value["delivery_attempt"], "not_attempted");
    assert!(value.get("delivery_receipt_sha256").is_none());
    assert!(value["conclusion"] == "pass" && value["analysis_result"] == "findings");
    Ok(())
}

#[test]
fn interrupted_repeat_post_invalidates_the_previous_reported_pass() -> Result<()> {
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["publication_result"] = "posted".into();
    value["gate_result"] = "pass".into();
    value["not_proven_reasons"] = serde_json::json!([]);
    value["delivery_receipt_sha256"] = "previous-confirmation".into();
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    let _publication = snapshot(&args)?; // An interruption occurs before any receipt.
    let value = gate(&args)?;
    assert_eq!(value["publication_result"], "not_proven");
    assert_eq!(value["gate_result"], "not_proven");
    assert!(value["code_gate_result"] == "pass" && value["conclusion"] == "pass");
    assert_eq!(value["analysis_result"], "findings");
    assert!(value.get("delivery_receipt_sha256").is_none());
    assert!(
        value["not_proven_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().any(|reason| reason
                .as_str()
                .is_some_and(|text| text.starts_with("publication:"))))
    );
    Ok(())
}

#[test]
fn successful_publication_preserves_independent_inconclusive_evidence() -> Result<()> {
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["conclusion"] = "inconclusive".into();
    value["code_gate_result"] = "not_proven".into();
    value["not_proven_reasons"] = serde_json::json!([
        "publication: prepared",
        "gate-conclusion: required reporter evidence unavailable"
    ]);
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    let publication = snapshot(&args)?;
    finalize_post_publication(&args, &publication, &success(&args))?;
    let value = gate(&args)?;
    assert!(value["publication_result"] == "posted" && value["gate_result"] == "not_proven");
    assert!(
        value["not_proven_reasons"]
            == serde_json::json!(["gate-conclusion: required reporter evidence unavailable"])
    );
    Ok(())
}

#[test]
fn skipped_legacy_or_invalid_code_projection_never_emits_an_invalid_gate_result() -> Result<()> {
    for projection in [serde_json::Value::Null, serde_json::json!("invalid")] {
        let (_temp, args) = fixture()?;
        let mut value = gate(&args)?;
        value["publication_result"] = "not_needed".into();
        value["code_gate_result"] = projection;
        value["not_proven_reasons"] = serde_json::json!([]);
        fs::write(
            args.out.join("gate_outcome.json"),
            serde_json::to_vec(&value)?,
        )?;
        fs::remove_file(&args.review_json)?;
        assert!(begin_post_publication(&args).is_err());
        assert!(gate(&args)? == value); // Unsupported historical sources are rejected before posting.
    }
    Ok(())
}

#[test]
fn matching_success_confirms_only_after_receipt_write_and_replays_idempotently() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let receipt = success(&args);
    write_post_receipt_and_finalize(&args, Some(&publication), "post-result.json", &receipt)?;
    let first = fs::read(args.out.join("gate_outcome.json"))?;
    let value = gate(&args)?;
    assert!(value["publication_result"] == "posted" && value["delivery_result"] == "confirmed");
    assert_eq!(value["delivery_attempt"], "attempted");
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(args.out.join("post-current.json"))?)?;
    assert_eq!(marker["receipt"]["file"], "post-result.json");
    assert_eq!(
        marker["receipt"]["sha256"],
        sha256_hex(&fs::read(args.out.join("post-result.json"))?)
    );
    assert_eq!(marker["publication_head"], "b".repeat(40));
    assert_eq!(marker["revision"], value["revision"]);
    assert_eq!(marker["prepared_delivery"], value["prepared_delivery"]);
    assert!(value["delivery_receipt_sha256"] == sha256_hex(&serde_json::to_vec(&receipt)?));
    assert!(
        value["conclusion"] == "pass"
            && value["analysis_result"] == "findings"
            && value["gate_result"] == "pass"
    );
    finalize_post_publication(&args, &publication, &receipt)?;
    assert!(fs::read(args.out.join("gate_outcome.json"))? == first);
    Ok(())
}

#[test]
fn actual_missing_token_post_is_blocked_and_failed_even_when_tolerated() -> Result<()> {
    let (_temp, args) = fixture()?;
    let out = args.out.clone();
    cmd_post(args)?; // No token: the actual producer stops before HTTP.
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("post-error.json"))?)?;
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("gate_outcome.json"))?)?;
    assert!(receipt["error_kind"] == "missing_token" && receipt["would_post"] == false);
    assert!(receipt["payload_written"] == false && receipt["failure_tolerated"] == true);
    assert!(value["publication_result"] == "failed" && value["delivery_result"] == "failed");
    assert!(value["delivery_attempt"] == "blocked" && value["delivery_reason"] == "missing_token");
    assert_eq!(value["conclusion"], "pass");
    Ok(())
}

#[test]
fn network_failure_is_attempted_but_never_posted() -> Result<()> {
    let (_temp, mut args) = fixture()?;
    args.github_token = Some("authored-unused-fixture-token".to_owned());
    let publication = snapshot(&args)?;
    let error = anyhow::anyhow!("github review post failed HTTP status 403");
    let receipt = build_post_error_receipt(&args, &error);
    assert_eq!(receipt.failure_stage, "network_post");
    assert!(receipt.review_json_valid);
    write_post_receipt_and_finalize(&args, Some(&publication), "post-error.json", &receipt)?;
    let value = gate(&args)?;
    assert_eq!(value["publication_result"], "failed");
    assert_eq!(value["delivery_attempt"], "attempted");
    assert!(value["delivery_result"] == "failed" && value["conclusion"] == "pass");
    Ok(())
}

#[test]
fn stale_malformed_or_incomplete_success_is_unknown_not_confirmed() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    for (field, replacement) in [
        ("id", serde_json::json!(0)),
        ("id", serde_json::json!(true)),
        ("id", serde_json::json!("invalid")),
        ("state", serde_json::json!("PENDING")),
        ("commit_id", serde_json::json!("c".repeat(40))),
        ("commit_id", serde_json::Value::Null),
    ] {
        let mut receipt = success(&args);
        receipt["response"][field] = replacement;
        finalize_post_publication(&args, &publication, &receipt)?;
        let value = gate(&args)?;
        assert!(
            value["publication_result"] == "not_proven" && value["delivery_result"] == "unknown"
        );
    }
    for (field, replacement) in [
        ("repo", serde_json::json!("Example/other")),
        ("pull_number", serde_json::json!(10)),
        ("schema_version", serde_json::json!(2)),
        ("token_present", serde_json::json!(false)),
        ("payload_written", serde_json::json!(false)),
        ("repo_valid", serde_json::json!(false)),
        ("http_status", serde_json::json!(500)),
        ("review_json_valid", serde_json::json!(false)),
    ] {
        let mut receipt = success(&args);
        receipt[field] = replacement;
        finalize_post_publication(&args, &publication, &receipt)?;
        assert_eq!(gate(&args)?["publication_result"], "not_proven");
    }
    Ok(())
}

#[test]
fn rest_grouped_submission_accepts_lowercase_state_and_current_transaction_head() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let mut receipt = success(&args);
    receipt["response"]["state"] = "commented".into();
    assert_eq!(
        post_publication_state(&args, &publication, &receipt).0,
        "posted"
    );
    receipt["response"]
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("response absent"))?
        .remove("commit_id");
    assert_eq!(
        post_publication_state(&args, &publication, &receipt).0,
        "posted"
    );
    receipt["response"]["delivery_confirmation"]["exact_head_sha"] = "c".repeat(40).into();
    assert_eq!(
        post_publication_state(&args, &publication, &receipt).0,
        "not_proven"
    );
    Ok(())
}

#[test]
fn direct_reply_and_already_delivered_need_complete_current_transaction_confirmation() -> Result<()>
{
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    for state in ["commented", "already_delivered"] {
        let mut receipt = success(&args);
        receipt["comments"] = 1.into();
        receipt["response"]["state"] = state.into();
        receipt["response"]["delivery_confirmation"]["kind"] = "reconciled_comments".into();
        receipt["response"]
            .as_object_mut()
            .context("response")?
            .remove("id");
        if state == "commented" {
            receipt["response"]["id"] = 17.into();
        }
        finalize_post_publication(&args, &publication, &receipt)?;
        assert_eq!(gate(&args)?["publication_result"], "posted");
        assert_eq!(gate(&args)?["delivery_result"], "confirmed");
        for (field, value) in [
            ("kind", serde_json::json!("unknown")),
            ("exact_head_sha", serde_json::json!("c".repeat(40))),
            ("planned_count", serde_json::json!(0)),
            ("confirmed_count", serde_json::json!(0)),
        ] {
            let mut invalid = receipt.clone();
            invalid["response"]["delivery_confirmation"][field] = value;
            assert_eq!(
                post_publication_state(&args, &publication, &invalid).0,
                "not_proven"
            );
        }
        receipt["response"]
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("response absent"))?
            .remove("delivery_confirmation");
        assert_eq!(
            post_publication_state(&args, &publication, &receipt).0,
            "not_proven"
        );
    }
    Ok(())
}

#[test]
fn explicit_response_commit_cannot_hide_a_conflicting_native_transaction_head() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    for kind in ["submitted_review", "reconciled_comments"] {
        let mut receipt = success(&args);
        receipt["comments"] = 1.into();
        receipt["response"]["state"] = "commented".into();
        receipt["response"]["delivery_confirmation"] = serde_json::json!({
            "kind":kind, "exact_head_sha":"c".repeat(40),
            "planned_count":1, "confirmed_count":1,"decisions_sha256":sha256_hex(fixture_decisions().as_bytes())
        });
        assert_eq!(
            post_publication_state(&args, &publication, &receipt).0,
            "not_proven"
        );
    }
    Ok(())
}
#[test]
fn changed_payload_unknown_and_changed_gate_source_rejected() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    fs::write(&args.review_json, "changed")?;
    finalize_post_publication(&args, &publication, &success(&args))?;
    assert_eq!(gate(&args)?["delivery_reason"], "prepared_review_changed");
    let mut changed = gate(&args)?;
    changed["analysis_result"] = "clean".into();
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&changed)?,
    )?;
    assert!(finalize_post_publication(&args, &publication, &success(&args)).is_err());
    assert_eq!(gate(&args)?["analysis_result"], "clean");
    Ok(())
}

#[test]
fn receipt_persistence_failure_invalidates_confirmation() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    fs::create_dir(args.out.join("post-result.json"))?;
    assert!(
        write_post_receipt_and_finalize(
            &args,
            Some(&publication),
            "post-result.json",
            &success(&args)
        )
        .is_err()
    );
    let value = gate(&args)?;
    assert!(value["publication_result"] == "failed" && value["delivery_result"] == "failed");
    assert!(
        value["delivery_attempt"] == "unknown" && value["delivery_reason"] == "receipt_persistence"
    );
    Ok(())
}

#[test]
fn actual_skip_post_persists_receipt_and_finalizes_the_current_gate() -> Result<()> {
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["publication_result"] = "not_needed".into();
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    fs::remove_file(&args.review_json)?;
    let skipped = serde_json::json!({
        "schema_version":1, "status":"skipped", "reason":"empty smoke review",
        "review_payload_status":"skipped_empty_smoke"
    });
    fs::write(
        github_review_skip_path(&args.review_json),
        serde_json::to_vec(&skipped)?,
    )?;
    bind_skip(&args)?;
    let out = args.out.clone();
    cmd_post(args)?;
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("post-result.json"))?)?;
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("gate_outcome.json"))?)?;
    assert_eq!(receipt, skipped);
    assert_eq!(value["publication_result"], "not_needed");
    assert_eq!(value["delivery_result"], "not_needed");
    assert_eq!(value["delivery_attempt"], "not_attempted");
    assert_eq!(value["delivery_reason"], "public_value_not_needed");
    assert_eq!(value["gate_result"], "pass");
    assert_eq!(value["code_gate_result"], "pass");
    assert_eq!(value["conclusion"], "pass");
    assert_eq!(
        value["delivery_receipt_sha256"],
        sha256_hex(&serde_json::to_vec(&receipt)?)
    );
    assert!(!out.join("post-error.json").exists());
    Ok(())
}

#[test]
fn actual_skip_post_propagates_receipt_failure_even_when_post_errors_are_tolerated() -> Result<()> {
    let (_temp, args) = fixture()?;
    assert!(!args.fail_on_post_error);
    let mut value = gate(&args)?;
    value["publication_result"] = "not_needed".into();
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    fs::remove_file(&args.review_json)?;
    fs::write(
        github_review_skip_path(&args.review_json),
        serde_json::to_vec(&serde_json::json!({
            "schema_version":1, "status":"skipped", "reason":"empty smoke review",
            "review_payload_status":"skipped_empty_smoke"
        }))?,
    )?;
    fs::create_dir(args.out.join("post-result.json"))?;
    bind_skip(&args)?;
    let out = args.out.clone();
    let error = cmd_post(args)
        .err()
        .ok_or_else(|| anyhow::anyhow!("skip receipt failure was tolerated"))?;
    assert!(error.downcast_ref::<std::io::Error>().is_some());
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("gate_outcome.json"))?)?;
    assert_eq!(value["publication_result"], "failed");
    assert_eq!(value["delivery_result"], "failed");
    assert_eq!(value["delivery_attempt"], "unknown");
    assert_eq!(value["delivery_reason"], "receipt_persistence");
    assert_eq!(value["gate_result"], "not_proven");
    assert_eq!(value["code_gate_result"], "pass");
    assert_eq!(value["conclusion"], "pass");
    assert!(out.join("post-result.json").is_dir());
    assert!(!out.join("post-error.json").exists());
    Ok(())
}

#[test]
fn no_value_skip_is_not_needed_and_legacy_standalone_has_no_gate_write() -> Result<()> {
    let (_temp, args) = fixture()?;
    let mut value = gate(&args)?;
    value["publication_result"] = "not_needed".into();
    fs::write(
        args.out.join("gate_outcome.json"),
        serde_json::to_vec(&value)?,
    )?;
    fs::remove_file(&args.review_json)?;
    let skipped = serde_json::json!({"schema_version":1,"status":"skipped"});
    fs::write(
        github_review_skip_path(&args.review_json),
        serde_json::to_vec(&skipped)?,
    )?;
    bind_skip(&args)?;
    let publication = snapshot(&args)?;
    finalize_post_publication(&args, &publication, &skipped)?;
    assert_eq!(gate(&args)?["publication_result"], "not_needed");
    assert_eq!(gate(&args)?["delivery_result"], "not_needed");
    fs::remove_file(args.out.join("gate_outcome.json"))?;
    assert!(begin_post_publication(&args)?.is_none());
    write_post_receipt_and_finalize(&args, None, "post-result.json", &skipped)?;
    assert!(!args.out.join("gate_outcome.json").exists());
    Ok(())
}

#[path = "post_publication_recovery_tests.rs"]
mod recovery_tests;

#[test]
fn grouped_confirmation_cannot_count_partial_or_different_plans() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let receipt = success(&args);
    assert_eq!(
        post_publication_state(&args, &publication, &receipt).0,
        "posted"
    );
    for (planned, confirmed, comments) in [(1, 0, 1), (0, 0, 0), (2, 2, 2), (1, 1, 0), (2, 1, 1)] {
        let mut invalid = receipt.clone();
        invalid["response"]["delivery_confirmation"]["planned_count"] = planned.into();
        invalid["response"]["delivery_confirmation"]["confirmed_count"] = confirmed.into();
        invalid["comments"] = comments.into();
        assert_eq!(
            post_publication_state(&args, &publication, &invalid).0,
            "not_proven"
        );
    }
    let mut no_native = receipt;
    no_native["response"]
        .as_object_mut()
        .context("response absent")?
        .remove("delivery_confirmation");
    assert_eq!(
        post_publication_state(&args, &publication, &no_native).0,
        "not_proven"
    );
    Ok(())
}

#[test]
fn any_group_identity_disallows_post_before_invalidation_or_broker() -> Result<()> {
    for name in [
        "gate_outcome.json",
        "claim_graph.json",
        "revision-admission.json",
    ] {
        let (temp, args) = fixture()?;
        let review = args.out.clone();
        let path = if name == "revision-admission.json" {
            temp.path().join("input").join(name)
        } else {
            review.join(name)
        };
        let mut input: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        if name == "revision-admission.json" {
            input["semantics"] = "merge_group".into();
        } else {
            input["revision"]["semantics"] = "merge_group".into();
            if name == "claim_graph.json" {
                input["claims"] = serde_json::json!(["x".repeat(1_048_576)]);
            }
        }
        fs::write(path, serde_json::to_vec(&input)?)?;
        let gate_before = fs::read(review.join("gate_outcome.json"))?;
        fs::write(review.join("issue_broker_plan.json"), b"[]")?;
        fs::write(review.join("finalized_outcome.json"), b"retained")?;
        // Even the tolerant command must reject this unsupported operation.
        let error = cmd_post(args).err().context("group publication accepted")?;
        assert!(error.to_string().contains("merge-group"), "{error}");
        assert_eq!(fs::read(review.join("gate_outcome.json"))?, gate_before);
        assert_eq!(
            fs::read(review.join("finalized_outcome.json"))?,
            b"retained"
        );
        for file in [
            "issue_broker_results.json",
            "post-current.json",
            "post-result.json",
            "post-error.json",
            "delivery-attempt.json",
        ] {
            assert!(!review.join(file).exists(), "{name} wrote {file}");
        }
    }
    Ok(())
}

#[test]
fn blocked_or_changed_run_inputs_never_reach_the_post_transaction() -> Result<()> {
    for (file, reason) in [
        ("github-review.json", "prepared_review_changed"),
        ("claim_graph.json", "claim_revision_mismatch"),
        ("revision-admission.json", "invalid_publication_revision"),
    ] {
        let (temp, mut args) = fixture()?;
        args.github_token = Some("offline-fixture".to_owned());
        args.github_api_url = "http://127.0.0.1:1".to_owned();
        let out = args.out.clone();
        let path = if file == "revision-admission.json" {
            temp.path().join("input").join(file)
        } else {
            out.join(file)
        };
        let mut input: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        match file {
            "github-review.json" => input["body"] = "Changed after review.".into(),
            "claim_graph.json" => input["revision"]["digest"] = "f".repeat(64).into(),
            _ => input["pr_head_commit"] = "d".repeat(40).into(),
        }
        fs::write(&path, serde_json::to_vec(&input)?)?;
        cmd_post(args)?;
        let gate: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("gate_outcome.json"))?)?;
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("post-error.json"))?)?;
        assert_eq!(gate["delivery_attempt"], "blocked");
        assert_eq!(gate["publication_result"], "failed");
        assert_eq!(gate["delivery_reason"], reason);
        assert_eq!(receipt["error_kind"], reason);
        assert_eq!(receipt["failure_stage"], "preflight");
        assert!(!out.join("github-review-post-payload.json").exists());
        assert!(!out.join("delivery-attempt.json").exists());
    }
    Ok(())
}

#[test]
fn current_record_is_invalidated_and_must_be_persisted_for_confirmation() -> Result<()> {
    let (_temp, args) = fixture()?;
    let first = snapshot(&args)?;
    let success = success(&args);
    write_post_receipt_and_finalize(&args, Some(&first), "post-result.json", &success)?;
    assert_eq!(gate(&args)?["publication_result"], "posted");
    let next = snapshot(&args)?;
    let marker = args.out.join("post-current.json");
    let started: serde_json::Value = serde_json::from_slice(&fs::read(&marker)?)?;
    assert_eq!(started["receipt"], serde_json::Value::Null);
    assert!(args.out.join("post-result.json").is_file());
    fs::remove_file(&marker)?;
    fs::create_dir(&marker)?;
    assert!(
        write_post_receipt_and_finalize(&args, Some(&next), "post-result.json", &success).is_err()
    );
    let current = gate(&args)?;
    assert_eq!(current["delivery_reason"], "receipt_persistence");
    assert_eq!(current["publication_result"], "failed");
    assert!(current.get("delivery_receipt_sha256").is_none());
    Ok(())
}

#[test]
fn current_confirmation_requires_retained_decision_bytes() -> Result<()> {
    let (_temp, args) = fixture()?;
    let publication = snapshot(&args)?;
    let receipt = success(&args);
    let path = args.out.join("delivery-retry-decisions.json");
    let project =
        |receipt: &serde_json::Value| post_publication_state(&args, &publication, receipt).0;
    assert_eq!(project(&receipt), "posted");
    for hash in [serde_json::Value::Null, "f".repeat(64).into()] {
        let mut changed = receipt.clone();
        changed["response"]["delivery_confirmation"]["decisions_sha256"] = hash;
        assert_eq!(project(&changed), "not_proven");
    }
    fs::write(&path, format!("{}\n", fixture_decisions()))?;
    assert_eq!(project(&receipt), "not_proven");
    fs::remove_file(&path)?;
    assert_eq!(project(&receipt), "not_proven");
    fs::write(&path, fixture_decisions())?;
    assert_eq!(project(&receipt), "posted");
    Ok(())
}
