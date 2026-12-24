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
