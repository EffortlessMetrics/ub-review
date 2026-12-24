//! Reservation and duplicate identity regressions from #1455 (#1453, #1471).
use super::*;

#[test]
fn post_path_binds_wire_payload_and_rejects_changed_body_retry() -> Result<()> {
    let _lock = lock_fake_delivery_tests()?;
    let temp = tempfile::tempdir()?;
    let mut responses = successful_delivery_responses();
    responses.push(FakeHttpResponse {
        status: 200,
        body: format!(r#"{{"head":{{"sha":"{HEAD}"}}}}"#),
    });
    let (api, handle) = spawn_fake_delivery_api(responses)?;
    let mut args = delivery_args(temp.path(), &api);
    args.diff_patch = Some(temp.path().join("diff.patch"));
    fs::create_dir_all(&args.out)?;
    fs::write(
        args.diff_patch
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing diff"))?,
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -12 +12 @@\n-old\n+new\n",
    )?;
    fs::write(
        temp.path().join("claim_graph.json"),
        serde_json::to_vec(&graph_for("src/lib.rs", 12, "inline", HEAD))?,
    )?;
    let (mut review, _) = delivery_review();
    review.body = "## Verification questions\n\n- Confirm the guard proof.".to_owned();
    let payload = github_review_post_payload(&review)?;
    fs::write(&args.review_json, serde_json::to_vec_pretty(&review)?)?;
    let first = post_github_review(&args)?;
    ensure!(first.status == "ok");
    let prepared_bytes = fs::read(args.out.join("github-review-post-payload.json"))?;
    let pending_bytes = fs::read(args.out.join("delivery-pending-review-payload.json"))?;
    let submitted_bytes = fs::read(args.out.join("delivery-submit-review-payload.json"))?;
    ensure!(prepared_bytes == serde_json::to_vec_pretty(&payload)?);
    let reservation_bytes = fs::read(args.out.join("delivery-attempt.json"))?;
    let reservation: serde_json::Value = serde_json::from_slice(&reservation_bytes)?;
    ensure!(reservation["payload_digest"] == sha256_hex(&serde_json::to_vec(&payload)?));
    review
        .body
        .push_str("\n- Confirm the new retry-only claim.");
    fs::write(&args.review_json, serde_json::to_vec_pretty(&review)?)?;
    validate_github_review_payload_for_post(&args, &review)?;
    let retry = post_github_review(&args);
    let requests = handle
        .join()
        .map_err(|_| anyhow::anyhow!("fake API thread failed"))??;
    ensure!(requests.len() == 6);
    ensure!(requests[1].1.as_bytes() == pending_bytes);
    ensure!(requests[4].1.as_bytes() == submitted_bytes);
    let pending: serde_json::Value = serde_json::from_slice(&pending_bytes)?;
    ensure!(pending["body"] == payload.body && pending["comments"][0]["body"] == "exact body");
    let submitted: serde_json::Value = serde_json::from_slice(&submitted_bytes)?;
    ensure!(submitted["body"] == payload.body && submitted["event"] == "COMMENT");
    let rejection = retry
        .err()
        .context("changed body falsely confirmed by post path")?;
    ensure!(
        rejection
            .downcast_ref::<PublicationFailure>()
            .map(|failure| failure.0)
            == Some("previous_attempt_unresolved"),
        "changed body reached receipt discovery: {rejection:#}"
    );
    ensure!(fs::read(args.out.join("delivery-attempt.json"))? == reservation_bytes);
    ensure!(
        fs::read(args.out.join("github-review-post-payload.json"))?
            == serde_json::to_vec_pretty(&github_review_post_payload(&review)?)?
    );
    Ok(())
}

#[test]
fn reserved_receipt_reuse_rejects_changed_payload_and_context() -> Result<()> {
    for action in ["inline", "reply"] {
        for change in [
            "unchanged",
            "unreserved",
            "body",
            "duplicate",
            "other-comment",
            "api",
            "repo",
            "pull",
            "head",
            "schema",
            "digest",
            "corrupt",
            "unreadable",
            "shape",
            "oversized",
        ] {
            let temp = tempfile::tempdir()?;
            let mut graph = graph_for("src/lib.rs", 12, action, HEAD);
            if action == "reply" {
                graph["topics"][0]["planned_thread_id"] = serde_json::json!("123");
            }
            fs::write(
                temp.path().join("claim_graph.json"),
                serde_json::to_vec(&graph)?,
            )?;
            fs::write(
                temp.path().join("diff.patch"),
                "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -12 +12 @@\n-old\n+new\n",
            )?;
            let mut args = delivery_args(temp.path(), "http://scripted");
            args.diff_patch = Some(temp.path().join("diff.patch"));
            let (mut review, _) = delivery_review();
            let mut payload = github_review_post_payload(&review)?;
            validate_github_review_payload_for_post(&args, &review)?;
            let observed = serde_json::json!({"id":456,"path":"src/lib.rs","line":12,"side":"RIGHT","commit_id":HEAD,"body":"exact body"});
            let source = serde_json::json!({"id":123,"path":"src/lib.rs","line":12,"side":"RIGHT","commit_id":HEAD,"body":"prior finding"});
            let mut reply = observed.clone();
            reply["in_reply_to_id"] = serde_json::json!(123);
            let mut first = ScriptedTransport {
                send_attempts: 0,
                gets: if action == "inline" {
                    VecDeque::from([
                        serde_json::json!({"head":{"sha":HEAD}}),
                        serde_json::json!([observed.clone()]),
                        serde_json::json!({"head":{"sha":HEAD}}),
                    ])
                } else {
                    VecDeque::from([
                        serde_json::json!({"head":{"sha":HEAD}}),
                        serde_json::json!([source.clone()]),
                        serde_json::json!({"head":{"sha":HEAD}}),
                    ])
                },
                sends: if action == "inline" {
                    VecDeque::from([
                        scripted_output(r#"{"id":987}"#, true)?,
                        scripted_output(r#"{"id":987,"state":"commented"}"#, true)?,
                    ])
                } else {
                    VecDeque::from([scripted_output(&serde_json::to_string(&reply)?, true)?])
                },
            };
            execute_pending_review_delivery_with_transport(&args, &review, &payload, &mut first)?;
            ensure!(first.gets.is_empty() && first.sends.is_empty());
            ensure!(
                first.send_attempts == if action == "inline" { 2 } else { 1 },
                "{action}/{change}: initial delivery attempt count changed"
            );
            let reservation_path = args.out.join("delivery-attempt.json");
            let saved = fs::read(&reservation_path)?;
            match change {
                "body" => {
                    review
                        .body
                        .push_str("\n- Confirm the new retry-only claim.");
                    payload = github_review_post_payload(&review)?;
                }
                "api" => args.github_api_url = "http://another-api".to_owned(),
                "repo" => args.repo = Some("another/repo".to_owned()),
                "pull" => args.pull_number = Some(43),
                "head" => {
                    let mut value: serde_json::Value = serde_json::from_slice(&saved)?;
                    value["exact_head_sha"] = serde_json::json!("another-head");
                    fs::write(&reservation_path, serde_json::to_vec(&value)?)?;
                }
                "schema" | "digest" => {
                    let mut value: serde_json::Value = serde_json::from_slice(&saved)?;
                    value[if change == "schema" {
                        "schema"
                    } else {
                        "payload_digest"
                    }] = serde_json::json!("corrupted");
                    fs::write(&reservation_path, serde_json::to_vec(&value)?)?;
                }
                "unreserved" => fs::remove_file(&reservation_path)?,
                "corrupt" => fs::write(&reservation_path, b"{")?,
                "unreadable" => {
                    fs::remove_file(&reservation_path)?;
                    fs::create_dir(&reservation_path)?;
                }
                "oversized" => fs::write(&reservation_path, vec![b' '; 1_048_577])?,
                "shape" => fs::write(&reservation_path, b"[]")?,
                _ => {}
            }
            validate_github_review_payload_for_post(&args, &review)?;
            let before_retry = fs::read(&reservation_path).ok();
            let was_directory = reservation_path.is_dir();
            let reply_receipt_path = args.out.join("delivery-reply-receipts.json");
            let saved_reply_receipt = fs::read(&reply_receipt_path).ok();
            let retained_paths = [
                "delivery-reconciliation.json",
                "delivery-receipts.json",
                "delivery-transaction.json",
            ];
            let retained_bytes = retained_paths.map(|path| fs::read(args.out.join(path)).ok());
            let mut current = if action == "inline" {
                serde_json::json!([observed.clone()])
            } else {
                serde_json::json!([source, reply.clone()])
            };
            if matches!(change, "duplicate" | "other-comment") {
                let mut extra = if action == "inline" { observed } else { reply };
                extra["id"] = serde_json::json!(789);
                if change == "other-comment" {
                    extra["body"] = serde_json::json!("unrelated body");
                }
                current
                    .as_array_mut()
                    .ok_or_else(|| anyhow::anyhow!("test comments must be an array"))?
                    .push(extra);
            }
            let mut retry = ScriptedTransport {
                send_attempts: 0,
                gets: VecDeque::from([
                    serde_json::json!({"head":{"sha":HEAD}}),
                    current,
                    serde_json::json!({"head":{"sha":HEAD}}),
                ]),
                sends: VecDeque::new(),
            };
            let result = execute_pending_review_delivery_with_transport(
                &args, &review, &payload, &mut retry,
            );
            ensure!(
                retry.send_attempts == 0,
                "{action}/{change}: retry attempted {} sends",
                retry.send_attempts
            );
            ensure!(retry.sends.is_empty(), "{action}/{change}: retry wrote");
            ensure!(reservation_path.is_dir() == was_directory);
            ensure!(
                fs::read(&reservation_path).ok() == before_retry,
                "{action}/{change}: reservation changed"
            );
            ensure!(
                fs::read(&reply_receipt_path).ok() == saved_reply_receipt,
                "{action}/{change}: reply receipt changed"
            );
            if change == "duplicate" {
                ensure!(
                    retained_paths.map(|path| fs::read(args.out.join(path)).ok()) == retained_bytes,
                    "{action}/{change}: retained receipt or transaction changed"
                );
            }
            if matches!(change, "unchanged" | "unreserved" | "other-comment") {
                ensure!(result?.response["state"] == "already_delivered");
            } else {
                let error = result.err().ok_or_else(|| {
                    anyhow::anyhow!("{action}/{change}: changed reservation falsely confirmed")
                })?;
                ensure!(
                    retry.gets.len() == if change == "duplicate" { 1 } else { 2 },
                    "{action}/{change}: rejection reached receipt discovery"
                );
                let expected_error = match change {
                        "duplicate" => "multiple current GitHub comments match planned delivery claim-1; reconcile the previous delivery attempt".to_owned(),
                        "unreadable" | "oversized" => format!(
                            "read {}; reconcile the previous delivery attempt",
                            reservation_path.display()
                        ),
                        "corrupt" => format!(
                            "parse {}; reconcile the previous delivery attempt",
                            reservation_path.display()
                        ),
                        _ => "reserved delivery payload or target differs; reconcile the previous delivery attempt".to_owned(),
                    };
                ensure!(
                    error.to_string() == expected_error,
                    "{action}/{change}: wrong rejection: {error:#}"
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn dangling_reservation_is_never_an_unreserved_delivery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let args = delivery_args(temp.path(), "http://scripted");
    let (review, _) = delivery_review();
    let payload = github_review_post_payload(&review)?;
    fs::create_dir_all(&args.out)?;
    let path = args.out.join("delivery-attempt.json");
    std::os::unix::fs::symlink("missing-reservation", &path)?;
    let failure = validate_reserved_delivery_attempt(
        &args,
        "http://scripted",
        "example/repo",
        42,
        HEAD,
        &payload,
    )
    .err()
    .context("a dangling reservation was treated as absent")?;
    ensure!(
        failure
            .downcast_ref::<PublicationFailure>()
            .map(|failure| failure.0)
            == Some("previous_attempt_unresolved")
    );
    ensure!(fs::symlink_metadata(path)?.is_symlink());
    Ok(())
}
