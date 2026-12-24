use super::*;

#[test]
fn main_native_http_status_reaches_post_receipts_without_finalizer() -> Result<()> {
    native_http_status(false)
}

#[test]
fn native_http_status_reaches_current_gate_after_receipt_persistence() -> Result<()> {
    native_http_status(true)
}

fn native_http_status(with_gate: bool) -> Result<()> {
    let _lock = lock_fake_delivery_tests()?;
    for status in [500, 200] {
        let temp = tempfile::tempdir()?;
        fs::write(
            temp.path().join("claim_graph.json"),
            serde_json::to_vec(&graph_for("src/lib.rs", 12, "inline", HEAD))?,
        )?;
        let (review, _) = delivery_review();
        let mut responses = successful_delivery_responses();
        if status == 500 {
            responses[4] = FakeHttpResponse {
                status,
                body: r#"{"message":"synthetic submission failure"}"#.to_owned(),
            };
            responses.push(FakeHttpResponse {
                status: 204,
                body: String::new(),
            });
        }
        let (api, server) = spawn_fake_delivery_api(responses)?;
        let args = delivery_args(temp.path(), &api);
        fs::write(&args.review_json, serde_json::to_vec(&review)?)?;
        let diff = crate::post_diff_patch_path(&args);
        fs::create_dir_all(
            diff.parent()
                .ok_or_else(|| anyhow::anyhow!("missing diff parent"))?,
        )?;
        fs::write(
            diff,
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -11,1 +11,3 @@\n existing line\n+    let fixture = 1;\n+    let second = 2;\n",
        )?;
        let gate_path = args.review_json.with_file_name("gate_outcome.json");
        if with_gate {
            native_publication_fixture(&args, &review)?;
            let gate: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
            let mut graph = graph_for("src/lib.rs", 12, "inline", HEAD);
            graph["revision"] = gate["revision"].clone();
            write_json(&temp.path().join("claim_graph.json"), &graph)?;
        }
        let mut command_args = delivery_args(temp.path(), &api);
        command_args.fail_on_post_error = false;
        crate::cmd_post(command_args)?;
        let requests = server
            .join()
            .map_err(|_| anyhow::anyhow!("fake API panicked"))??;
        assert_eq!(requests.len(), if status == 500 { 6 } else { 5 });
        assert!(
            requests[4]
                .0
                .starts_with("POST /repos/owner/repo/pulls/42/reviews/987/events ")
        );
        assert!(requests[4].1.contains("COMMENT"));
        assert!(args.out.join("github-review-post-payload.json").is_file());
        assert_eq!(gate_path.exists(), with_gate);
        let transaction: serde_json::Value =
            serde_json::from_slice(&fs::read(args.out.join("delivery-transaction.json"))?)?;
        let receipt_name = if status == 500 {
            "post-error.json"
        } else {
            "post-result.json"
        };
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(args.out.join(receipt_name))?)?;
        if with_gate {
            let gate: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
            assert_eq!(
                gate["publication_result"],
                if status == 500 { "failed" } else { "posted" }
            );
            assert_eq!(
                gate["delivery_result"],
                if status == 500 { "failed" } else { "confirmed" }
            );
            assert_eq!(gate["delivery_attempt"], "attempted");
            assert_eq!(
                gate["gate_result"],
                if status == 500 { "not_proven" } else { "pass" }
            );
            assert_eq!(gate["code_gate_result"], "pass");
            assert_eq!(gate["conclusion"], "pass");
            assert_eq!(
                gate["delivery_receipt_sha256"],
                sha256_hex(&serde_json::to_vec(&receipt)?)
            );
        }
        assert_eq!(receipt["http_status"], status);
        assert_eq!(receipt["payload_written"], true);
        if status == 500 {
            assert_eq!(receipt["status"], "failed");
            assert_eq!(receipt["error_kind"], "post_http_error");
            assert_eq!(receipt["failure_stage"], "network_post");
            assert_eq!(receipt["failure_tolerated"], true);
            assert_eq!(receipt["would_post"], true);
            assert!(
                receipt["reason"]
                    .as_str()
                    .is_some_and(|s| s.contains("GitHub pending review submission failed")
                        && s.contains("HTTP status Some(500)"))
            );
            assert!(
                requests[5]
                    .0
                    .starts_with("DELETE /repos/owner/repo/pulls/42/reviews/987 ")
            );
            assert_eq!(transaction["state"], "cleaned_up");
            assert_eq!(transaction["failure"]["stage"], "submission");
            assert_eq!(
                transaction["cleanup"],
                serde_json::json!({"status":"succeeded"})
            );
            assert!(!args.out.join("post-result.json").exists());
        } else {
            assert_eq!(receipt["status"], "ok");
            assert_eq!(receipt["response"]["id"], 987);
            assert_eq!(transaction["state"], "receipts_persisted");
            assert!(!args.out.join("post-error.json").exists());
        }
    }
    Ok(())
}

#[test]
fn accepted_submit_without_http_response_keeps_remote_effect_unknown() -> Result<()> {
    let _lock = lock_fake_delivery_tests()?;
    let temp = tempfile::tempdir()?;
    let (review, _) = delivery_review();
    let mut responses = successful_delivery_responses();
    responses[4] = FakeHttpResponse::new(0, "");
    responses.push(FakeHttpResponse::new(
        422,
        r#"{"message":"already submitted"}"#,
    ));
    let (api, server) = spawn_fake_delivery_api(responses)?;
    let mut args = delivery_args(temp.path(), &api);
    args.fail_on_post_error = false;
    native_publication_fixture(&args, &review)?;
    let gate_path = args.review_json.with_file_name("gate_outcome.json");
    let gate: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
    let mut graph = graph_for("src/lib.rs", 12, "inline", HEAD);
    graph["revision"] = gate["revision"].clone();
    write_json(&temp.path().join("claim_graph.json"), &graph)?;
    let out = args.out.clone();
    crate::cmd_post(args)?;
    let requests = server
        .join()
        .map_err(|_| anyhow::anyhow!("fake API panicked"))??;
    assert_eq!(requests.len(), 6);
    assert!(requests[4].0.ends_with("/reviews/987/events HTTP/1.1"));
    assert!(requests[5].0.starts_with("DELETE "));
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("post-error.json"))?)?;
    assert_eq!(receipt["http_status"], serde_json::Value::Null);
    assert_eq!(receipt["error_kind"], "remote_outcome_unknown");
    assert_eq!(receipt["failure_stage"], "network_post");
    let result: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
    assert_eq!(result["delivery_reason"], "remote_outcome_unknown");
    assert_eq!(result["delivery_attempt"], "attempted");
    assert_eq!(result["publication_result"], "failed");
    assert_eq!(result["code_gate_result"], gate["code_gate_result"]);
    assert!(out.join("delivery-attempt.json").is_file());
    assert!(!out.join("post-result.json").exists());
    Ok(())
}

#[test]
fn publication_regression_grouped_requires_consistent_pending_and_submitted_evidence() -> Result<()>
{
    for case in [
        "valid",
        "wrong_pending_head",
        "wrong_pending_state",
        "wrong_body",
        "pending_reply",
        "wrong_parent_review",
    ] {
        let temp = tempfile::tempdir()?;
        let args = delivery_args(temp.path(), "http://scripted");
        write_json(
            &temp.path().join("claim_graph.json"),
            &graph_for("src/lib.rs", 12, "inline", HEAD),
        )?;
        let (mut review, _) = delivery_review();
        let summary = !matches!(case, "pending_reply" | "wrong_parent_review");
        if summary {
            review.comments.clear();
            review.body =
                "## Test proof\n\n- This comparison requires the current head.".to_owned();
        }
        let payload = github_review_post_payload(&review)?;
        let mut pending = serde_json::json!({"id":987,"state":"pending","commit_id":HEAD});
        let mut submitted = serde_json::json!({"id":987,"state":"commented","body":review.body});
        let mut listed = if summary {
            serde_json::json!([])
        } else {
            returned("exact body")
        };
        match case {
            "wrong_pending_head" => pending["commit_id"] = "a".repeat(40).into(),
            "wrong_pending_state" => pending["state"] = "COMMENTED".into(),
            "wrong_body" => submitted["body"] = "".into(),
            "pending_reply" => listed[0]["in_reply_to_id"] = 321.into(),
            "wrong_parent_review" => listed[0]["pull_request_review_id"] = 988.into(),
            _ => {}
        }
        let head = serde_json::json!({"head":{"sha":HEAD}});
        let mut transport = ScriptedTransport {
            send_attempts: 0,
            gets: VecDeque::from([head.clone(), listed, head]),
            sends: VecDeque::from([
                scripted_output(&pending.to_string(), true)?,
                scripted_output(&submitted.to_string(), true)?,
                scripted_output("{}", true)?,
            ]),
        };
        let result = execute_pending_review_delivery_with_transport(
            &args,
            &review,
            &payload,
            &mut transport,
        );
        if case == "valid" {
            let outcome = result?;
            assert_eq!(outcome.response["state"], "commented");
            assert_eq!(transport.sends.len(), 1);
        } else {
            let error = result
                .err()
                .with_context(|| format!("{case} was confirmed"))?;
            let expected = match case {
                "wrong_pending_head" => "stale_head",
                "wrong_pending_state" => "remote_outcome_unknown",
                "wrong_body" => "body_unconfirmed",
                _ => "pending comment is a reply or belongs to another review",
            };
            assert_eq!(error.to_string(), expected, "{case}");
            assert!(!args.out.join("delivery-retry-decisions.json").exists());
            let transaction: serde_json::Value =
                serde_json::from_slice(&fs::read(args.out.join("delivery-transaction.json"))?)?;
            if case == "wrong_body" {
                assert_eq!(transaction["failure"]["stage"], "submission");
                assert_eq!(transaction["cleanup"]["status"], "not_attempted");
            }
            if case.starts_with("wrong_pending") {
                assert_eq!(transport.sends.len(), 2);
                assert_eq!(transport.send_attempts, 1);
                let diagnostic: serde_json::Value = serde_json::from_slice(&fs::read(
                    args.out.join("pending-review-stdout.json"),
                )?)?;
                assert_eq!(diagnostic, pending);
                assert!(args.out.join("delivery-attempt.json").is_file());
                assert!(!args.out.join("delivery-reconciliation.json").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn publication_regression_direct_replies_require_returned_location() -> Result<()> {
    for case in [
        "valid",
        "wrong_line",
        "wrong_path",
        "wrong_side",
        "invalid_review",
    ] {
        let (success, _, _) = direct_publication_case(case, false)?;
        assert_eq!(success, case == "valid", "{case}");
    }
    Ok(())
}

#[test]
fn publication_regression_unreserved_reply_refuses_conflicting_remote_ids() -> Result<()> {
    for case in [
        "invalid_review",
        "invalid_id",
        "self_parent",
        "conflicting_id",
    ] {
        let (success, _, rows) = direct_publication_case(case, true)?;
        assert!(!success, "{case}");
        assert!(rows.is_null(), "{case}");
    }
    Ok(())
}

#[test]
fn publication_regression_reply_does_not_confirm_independent_summary() -> Result<()> {
    for retry in [false, true] {
        let (success, reason, _) = direct_publication_case("summary", retry)?;
        assert!(!success);
        assert_eq!(reason, "body_unconfirmed");
    }
    Ok(())
}

#[test]
fn publication_regression_confirmed_reply_retains_physical_observation() -> Result<()> {
    for (retry, source) in [(false, "new_reply"), (true, "current_comment")] {
        let (success, _, rows) = direct_publication_case("valid", retry)?;
        assert!(success);
        assert_eq!(rows[0]["status"], "confirmed_current_head");
        assert_eq!(
            rows[0]["observation"],
            serde_json::json!({"source":source,"comment_id":"456"})
        );
    }
    Ok(())
}

#[test]
fn publication_regression_only_exact_compiler_reply_surface_can_confirm() -> Result<()> {
    for retry in [false, true] {
        for (case, expected) in [
            ("compiled", true),
            ("compiled_suggestion", true),
            ("compiled_summary", false),
            ("compiled_decision", false),
            ("compiled_omission", false),
        ] {
            let (success, reason, _) = direct_publication_case(case, retry)?;
            assert_eq!(success, expected, "{case}, retry={retry}, reason={reason}");
            if !success {
                assert_eq!(reason, "body_unconfirmed");
            }
        }
    }
    Ok(())
}

fn direct_publication_case(case: &str, retry: bool) -> Result<(bool, String, serde_json::Value)> {
    let temp = tempfile::tempdir()?;
    let args = delivery_args(temp.path(), "http://scripted");
    let mut graph = graph_for("src/lib.rs", 12, "reply", HEAD);
    graph["topics"][0]["planned_thread_id"] = "123".into();
    write_json(&temp.path().join("claim_graph.json"), &graph)?;
    let (mut review, _) = delivery_review();
    review.body = if case == "summary" {
        "## Findings\n\n- exact body\n- Independently, protect the second boundary.".to_owned()
    } else {
        "- exact body".to_owned()
    };
    if case.starts_with("compiled") {
        let comment = &mut review.comments[0];
        comment.body = "[tests] Check the A | B path before retrying".to_owned();
        if case == "compiled_suggestion" {
            comment.suggestion = Some("    return Ok(());".to_owned());
        }
        let inline = ReviewInlineComment {
            lane: "tests".to_owned(),
            severity: "medium".to_owned(),
            confidence: "high".to_owned(),
            path: comment.path.clone(),
            line: comment.line,
            side: comment.side.clone(),
            body: comment.body.clone(),
            evidence: "authored reproduction".to_owned(),
            suggestion: comment.suggestion.clone(),
        };
        review.body = render_pull_request_review_body(
            "context",
            &crate::tests::test_plan(Vec::new()),
            &crate::tests::test_diff(),
            &[],
            &[],
            &[inline],
            &[],
            &[],
            &[],
            4096,
        );
        assert!(
            review.body.contains("## Decision")
                && review.body.contains("A \\| B path before retrying.")
        );
        if case == "compiled_summary" {
            review
                .body
                .push_str("- Independently, protect the second boundary.\n");
        } else if case == "compiled_decision" {
            review.body = review
                .body
                .replace("findings remain.", "the rollback is missing.");
        } else if case == "compiled_omission" {
            review.body = review
                .body
                .split("## Confirmed findings")
                .next()
                .context("decision")?
                .to_owned();
        }
    }
    let payload = github_review_post_payload(&review)?;
    let mut reply = serde_json::json!({"id":456,"commit_id":HEAD,"in_reply_to_id":123,
        "path":"src/lib.rs","line":12,"side":"RIGHT","body":payload.comments[0].body,"pull_request_review_id":987});
    match case {
        "wrong_line" => reply["line"] = 13.into(),
        "wrong_path" => reply["path"] = "src/other.rs".into(),
        "wrong_side" => reply["side"] = "LEFT".into(),
        "invalid_review" => reply["pull_request_review_id"] = 0.into(),
        "invalid_id" => reply["id"] = 0.into(),
        "self_parent" => reply["id"] = 123.into(),
        _ => {}
    }
    let mut listed = vec![serde_json::json!({"id":123,"commit_id":HEAD,
        "path":"src/lib.rs","line":12,"side":"RIGHT","body":"prior finding"})];
    if case == "duplicate_source" || case == "unrelated_source" {
        let id = if case == "duplicate_source" { 123 } else { 124 };
        listed.push(
            serde_json::json!({"id":id, "path":"src/unrelated.rs", "commit_id":HEAD,
            "line":9, "side":"RIGHT","body":"unrelated"}),
        );
    }
    if retry {
        listed.push(reply.clone());
        if case == "conflicting_id" {
            listed.push(serde_json::json!({"id":456,"commit_id":HEAD,"body":"unrelated"}));
        }
    }
    let head = serde_json::json!({"head":{"sha":HEAD}});
    let mut transport = ScriptedTransport {
        send_attempts: 0,
        gets: VecDeque::from([head.clone(), listed.into(), head]),
        sends: VecDeque::from([scripted_output(&reply.to_string(), true)?]),
    };
    let result =
        execute_pending_review_delivery_with_transport(&args, &review, &payload, &mut transport);
    let write = !retry && case != "duplicate_source";
    assert_eq!(transport.sends.len(), usize::from(!write));
    assert_eq!(transport.send_attempts, usize::from(write));
    let path = args.out.join("delivery-retry-decisions.json");
    let rows = if path.exists() {
        serde_json::from_slice(&fs::read(path)?)?
    } else {
        serde_json::Value::Null
    };
    if case.starts_with("wrong_") {
        assert_eq!(
            result.as_ref().err().map(ToString::to_string).as_deref(),
            Some("review comment reply 456 was returned for another location")
        );
        assert!(!args.out.join("delivery-reply-receipts.json").exists());
    }
    Ok((
        result.is_ok(),
        result.err().map(|e| e.to_string()).unwrap_or_default(),
        rows,
    ))
}

#[test]
fn publication_regression_prior_reservation_cannot_assert_a_write_on_this_retry() -> Result<()> {
    // Use a dedicated responder. A failed assertion must not poison other tests' mutex.
    for after_write in [false, true] {
        let temp = tempfile::tempdir()?;
        let (review, payload) = delivery_review();
        let stale = FakeHttpResponse::new(
            200,
            serde_json::json!({"head":{"sha":"b".repeat(40)}}).to_string(),
        );
        let responses = if after_write {
            let mut rows = successful_delivery_responses();
            rows[3] = stale;
            rows[4] = FakeHttpResponse::new(204, "");
            rows
        } else {
            vec![stale]
        };
        let (api, server) = spawn_fake_delivery_api(responses)?;
        let mut args = delivery_args(temp.path(), &api);
        args.fail_on_post_error = false;
        let out = args.out.clone();
        native_publication_fixture(&args, &review)?;
        let path = args.review_json.with_file_name("gate_outcome.json");
        let gate: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        let mut graph = graph_for("src/lib.rs", 12, "inline", HEAD);
        graph["revision"] = gate["revision"].clone();
        write_json(&temp.path().join("claim_graph.json"), &graph)?;
        if !after_write {
            reserve_delivery_attempt(&args, &api, "owner/repo", 42, HEAD, &payload)?;
        }
        crate::cmd_post(args)?;
        let requests = server
            .join()
            .map_err(|_| anyhow::anyhow!("fake API panicked"))??;
        assert_eq!(
            requests.iter().filter(|r| r.0.starts_with("POST ")).count(),
            usize::from(after_write)
        );
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("post-error.json"))?)?;
        assert_eq!(receipt["error_kind"], "stale_head");
        let updated: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(
            updated["delivery_attempt"],
            if after_write { "attempted" } else { "blocked" }
        );
    }
    Ok(())
}

#[test]
fn publication_regression_pending_comment_conflict_records_current_write() -> Result<()> {
    let _lock = lock_fake_delivery_tests()?;
    let temp = tempfile::tempdir()?;
    let mut responses = successful_delivery_responses();
    responses.truncate(3);
    let mut listed: serde_json::Value = serde_json::from_str(&responses[2].body)?;
    listed[0]["pull_request_review_id"] = 988.into();
    responses[2].body = listed.to_string();
    responses.push(FakeHttpResponse {
        status: 204,
        body: String::new(),
    });
    let (api, server) = spawn_fake_delivery_api(responses)?;
    let args = delivery_args(temp.path(), &api);
    let (review, _) = delivery_review();
    native_publication_fixture(&args, &review)?;
    let gate_path = args.review_json.with_file_name("gate_outcome.json");
    let gate: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
    let mut graph = graph_for("src/lib.rs", 12, "inline", HEAD);
    graph["revision"] = gate["revision"].clone();
    write_json(&temp.path().join("claim_graph.json"), &graph)?;
    let mut command = delivery_args(temp.path(), &api);
    command.fail_on_post_error = false;
    crate::cmd_post(command)?;
    let requests = server
        .join()
        .map_err(|_| anyhow::anyhow!("fake API panicked"))??;
    assert_eq!(requests.len(), 4);
    assert!(requests[3].0.starts_with("DELETE "));
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(args.out.join("post-error.json"))?)?;
    let gate: serde_json::Value = serde_json::from_slice(&fs::read(gate_path)?)?;
    assert_eq!(receipt["failure_stage"], "network_post");
    assert_eq!(receipt["payload_written"], true);
    assert_eq!(gate["delivery_attempt"], "attempted");
    assert_eq!(gate["delivery_result"], "failed");
    Ok(())
}

#[test]
fn publication_regression_pull_number_must_match_when_supplied() -> Result<()> {
    for (number, expected) in [
        (serde_json::json!(42), true),
        (serde_json::json!(43), false),
        (serde_json::json!(null), false),
    ] {
        let mut transport = ScriptedTransport {
            send_attempts: 0,
            gets: VecDeque::from([serde_json::json!({"number":number, "head":{"sha":HEAD}})]),
            sends: VecDeque::new(),
        };
        let response =
            fetch_pull_head(&mut transport, "http://scripted", "owner/repo", 42, "token");
        assert_eq!(response.is_ok(), expected);
        assert_eq!(transport.send_attempts, 0);
    }
    Ok(())
}

#[test]
fn reply_source_identity_must_be_unique_before_delivery() -> Result<()> {
    for (case, allowed) in [("unrelated_source", true), ("duplicate_source", false)] {
        let (success, _, _) = direct_publication_case(case, false)?;
        assert_eq!(success, allowed);
    }
    Ok(())
}
