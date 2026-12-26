use super::*;
use serde_json::{Value, json};
use std::time::Duration;

fn message(text: &str) -> Value {
    json!({"stop_reason":"end_turn","content":[
        {"type":"thinking","thinking":"fixture"},
        {"type":"text","text":text}
    ]})
}

fn check_refuter(envelope: Value, status: &str, diagnosis: &str) -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let out = temp.path().join("packet");
    let primary = json!({"inline_comments":[{
        "severity":"high","confidence":"high","path":"src/lib.rs","line":2,
        "body":"The changed constant breaks callers expecting 41.",
        "evidence":"src/lib.rs:2 now returns 42."
    }]});
    let (url, provider) = spawn_fake_provider_with_envelopes(
        vec![
            message(&fake_openai_lane_content()),
            message(&primary.to_string()),
            envelope.clone(),
        ],
        Duration::ZERO,
    )?;
    run_with_env(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "anthropic",
            "--lanes",
            "correctness",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "2",
            "--model-timeout-sec",
            "10",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "dummy-local-refuter"),
            ("UB_REVIEW_MINIMAX_API_URL", &url),
        ],
    )?;
    let calls = join_fake_provider(provider)?;
    assert_eq!(calls.len(), 3);
    assert!(calls[2].contains("You are the final refuter"));
    let dir = out.join("review");
    let review = read_json(&dir.join("review.json"))?;
    let stages = read_json(&dir.join("model_stages.json"))?;
    let lane = json_array_field(&review, "model_lanes")?
        .iter()
        .find(|l| l["lane"] == "refuter")
        .context("refuter lane")?;
    let stage = stages
        .as_array()
        .context("stages")?
        .iter()
        .find(|l| l["lane"] == "refuter")
        .context("refuter stage")?;
    assert_eq!(
        read_json(&dir.join("model/refuter/response.json"))?,
        envelope
    );
    assert_eq!(lane["attempt_count"], 1);
    assert_eq!(lane["status"], status, "{lane}");
    assert!(
        json_str_field(lane, "reason")?.contains(diagnosis),
        "{lane}"
    );
    assert_eq!(stage["stage"], "tertiary");
    assert_eq!(stage["status"], status);
    assert_eq!(stage["reason"], lane["reason"]);
    let issue = json_array_field(&review, "missing_or_failed_model_evidence")?
        .iter()
        .find(|l| l["lane"] == "refuter");
    let summary = json_array_field(&review, "summary_only_findings")?
        .iter()
        .find(|f| {
            f["reason"]
                .as_str()
                .is_some_and(|s| s.contains("changed constant"))
        });
    assert_eq!(review["inline_comments"], json!([]));
    if status == "ok" {
        assert!(issue.is_none() && summary.is_none());
    } else {
        assert_eq!(issue.context("missing evidence")?["status"], status);
        assert!(
            json_str_field(summary.context("preserved candidate")?, "evidence")?
                .contains("refuter unavailable")
        );
    }
    Ok(())
}

// Synthetic fixture. The historical response in #1301 was unavailable.
const DROP: &str = r#"{"decisions":[{"path":"src/lib.rs","line":2,"disposition":"drop","confidence":"high","reason":"duplicate"}]}"#;

#[test]
fn refuter_rejects_trailing_block_before_applying_drop() -> Result<()> {
    let mut envelope = message(DROP);
    envelope["content"]
        .as_array_mut()
        .context("content")?
        .push(json!({"type":"text","text":"{\"decisions\":["}));
    check_refuter(envelope, "bad_envelope", "multiple text blocks")
}

#[test]
fn refuter_preserves_one_completed_decision_and_rejects_truncation() -> Result<()> {
    check_refuter(message(DROP), "ok", "completed")?;
    check_refuter(message(&format!("```json\n{DROP}\n```")), "ok", "completed")?;
    let mut incomplete = message(DROP);
    incomplete["stop_reason"] = json!("max_tokens");
    check_refuter(incomplete, "failed", "stop_reason=max_tokens")?;
    check_refuter(
        message("{\"decisions\":["),
        "invalid_json",
        "EOF while parsing",
    )
}

#[test]
fn refuter_does_not_treat_parse_locations_as_transport_failures() -> Result<()> {
    for column in [401, 429, 1161] {
        let text = format!(
            "{:<width$}\"extra\":1}}",
            r#"{"decisions":[]"#,
            width = column - 1
        );
        check_refuter(
            message(&text),
            "invalid_json",
            &format!("expected `,` or `}}` at line 1 column {column}"),
        )?;
    }
    Ok(())
}

#[test]
fn refuter_requires_an_object_with_decisions() -> Result<()> {
    let array = json!([[{"path":"src/lib.rs","line":2,"disposition":"drop","confidence":"high","reason":"duplicate"}]]);
    let positional = json!({"decisions":[["src/lib.rs",2,"drop","high","duplicate"]]});
    for text in [
        array.to_string(),
        positional.to_string(),
        r#"{"decisions":[]}"#.to_owned(),
    ] {
        check_refuter(
            message(&text),
            "bad_envelope",
            "object with nonempty decisions",
        )?;
    }
    let repeated = DROP.replace(
        r#""disposition":"drop""#,
        r#""disposition":"inline","disposition":"drop""#,
    );
    check_refuter(
        message(&repeated),
        "invalid_json",
        "duplicate field `disposition`",
    )?;
    check_refuter(message("{}"), "invalid_json", "missing field `decisions`")
}
