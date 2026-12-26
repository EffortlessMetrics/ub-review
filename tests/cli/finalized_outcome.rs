//! CLI tests for #960. Use real admitted commits and retain the independent
//! Action, publication, ledger and artifact readers in the test path.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    cli_subprocess_test_lock, init_minimal_repo, isolated_command, json_array_field,
    json_str_field, path_str, read_json, run, run_required_impact_fixture, write_file,
};

const BIN: &str = env!("CARGO_BIN_EXE_ub-review");
const TASKS: &str = "reconcile-task-projections.py";
const PACKET: &str = "verify-bun-review-artifacts.py";
const OUTCOME: &str = "review/finalized_outcome.json";
const MANIFEST: &str = "review/finalization_sources.json";

pub(super) fn verify(packet: &Path, script: &str, expected: bool) -> Result<Value> {
    verify_kind(packet, script, expected, "rust")
}

pub(super) fn verify_kind(
    packet: &Path,
    script: &str,
    expected: bool,
    kind: &str,
) -> Result<Value> {
    let mut command = Command::new("python3");
    command
        .args(["-I", "-B"])
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(script),
        )
        .arg("--require-finalized-outcome");
    if script == PACKET {
        command.args(["--expected-repo-kind", kind]);
    }
    let output = command.arg(packet).output()?;
    let report = if script == TASKS {
        serde_json::from_slice(&output.stdout).context("task projection report")?
    } else {
        Value::Null
    };
    assert_eq!(
        output.status.success(),
        expected,
        "{script} {} {}",
        report["issues"],
        String::from_utf8_lossy(&output.stderr)
    );
    if script == TASKS {
        assert_eq!(report.get("finalized_outcome").is_some(), expected);
    }
    Ok(report)
}

fn historical_policy_packet(dir: &Path) -> Result<()> {
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let policy = include_str!("../../.ub-review.toml");
    let start = policy.find("[[proof.required]]").context("self policy")?;
    let (required, _) = policy[start..]
        .split_once("\n[gate]")
        .context("end of proof policy")?;
    let config = dir.join("profile.toml");
    write_file(
        &config,
        &format!(
            "profile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\n{required}"
        ),
    )?;
    run(
        dir,
        BIN,
        &[
            "run",
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&dir.join("packet"))?,
            "--config",
            path_str(&config)?,
            "--mode",
            "intelligent-ci",
            "--model-mode",
            "off",
            "--posting",
            "artifact-only",
            "--dry-run",
            "--no-github-summary",
        ],
    )
}

#[test]
fn advisory_summary_separates_applicable_policy_from_issued_requests() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let config = dir.join("profile.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "required-build"
command = "cargo check --workspace --locked"
reason = "Compile the affected Rust workspace."
required = true
[[proof.required]]
id = "optional-docs"
command = "cargo doc --workspace --no-deps --locked"
reason = "Build docs if time permits."
required = false
[[proof.required]]
id = "other-change"
command = "cargo test --locked --test cli"
reason = "Exercise CLI commands."
languages = ["typescript"]
required = true
"#,
    )?;
    let packet = dir.join("packet");
    run(
        dir,
        BIN,
        &[
            "run",
            "--root",
            path_str(&repo)?,
            "--config",
            path_str(&config)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&packet)?,
            "--review-mode",
            "advisory",
            "--model-mode",
            "off",
            "--posting",
            "artifact-only",
            "--no-github-summary",
            "--tools",
            "cargo-allow",
        ],
    )?;
    let gate = read_json(&packet.join("review/gate_outcome.json"))?;
    assert_eq!(gate["required_proof"]["matched"], 0);
    let plan = read_json(&packet.join("resolved-plan.json"))?;
    assert_eq!(
        json_array_field(&plan["proof_policy"], "matched_required")?.len(),
        2
    );
    assert_eq!(
        read_json(&packet.join("review/proof_requests.json"))?,
        json!([])
    );
    let result = read_json(&packet.join(OUTCOME))?;
    assert_eq!(result["ci_evidence_result"], "not_proven");
    let expected =
        "Advisory mode issued no requests for the `1` required proof policy matching this change.";
    for saved in [false, true] {
        if saved {
            run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        }
        let text = fs::read_to_string(packet.join("running-summary.md"))?;
        assert!(
            text.contains("Required `proof-policy:required-build` · `missing`"),
            "{text}"
        );
        assert!(text.contains(expected), "{text}");
        assert!(
            text.contains("Use the trusted intelligent CI run for this revision"),
            "{text}"
        );
        assert!(
            text.contains("`resolved-plan.json#/proof_policy/matched_required`"),
            "{text}"
        );
        assert!(!text.contains("`0/0` passed"), "{text}");
        assert!(text.contains("Shadow CI `NOT_PROVEN`"), "{text}");
    }
    let gate_path = packet.join("review/gate_outcome.json");
    let original = fs::read(&gate_path)?;
    let sealed = fs::read(packet.join(MANIFEST))?;
    for planner in [false, true] {
        let mut edited = gate.clone();
        if planner {
            edited["planner_required_proofs"]["total"] = json!(4);
            edited["planner_required_proofs"]["proven"] = json!(4);
        } else {
            edited["required_proof"] = json!({"matched":1,"passed":1,"failed":0,"skipped":0});
        }
        let bytes = serde_json::to_vec_pretty(&edited)?;
        fs::write(&gate_path, &bytes)?;
        let mut manifest: Value = serde_json::from_slice(&sealed)?;
        manifest["delivery_sources"]["review/gate_outcome.json"] =
            json!(format!("{:x}", Sha256::digest(&bytes)));
        let source = edited.as_object_mut().context("gate object")?;
        for field in [
            "publication_result",
            "gate_result",
            "delivery_result",
            "delivery_attempt",
            "delivery_reason",
            "delivery_receipt_sha256",
            "delivery_review_sha256",
        ] {
            source.remove(field);
        }
        manifest["gate_source_sha256"] = json!(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&edited)?)
        ));
        for resealed in [false, true] {
            let mut current = sealed.clone();
            if resealed {
                current = serde_json::to_vec_pretty(&manifest)?;
            }
            fs::write(packet.join(MANIFEST), current)?;
            run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
            let text = fs::read_to_string(packet.join("running-summary.md"))?;
            assert!(!text.contains("`1/1` passed"), "{text}");
            assert!(!text.contains("`4/4` proven"), "{text}");
            assert!(!text.contains("Compatibility Gate: `pass`"), "{text}");
            assert!(!text.contains("Shadow CI `"), "{text}");
            assert!(text.contains("Recorded evidence unavailable."), "{text}");
            assert!(!text.contains(expected), "{text}");
        }
    }
    fs::write(&gate_path, original)?;
    fs::write(packet.join(MANIFEST), sealed)?;
    // A changed request list must not supply policy guidance on saved replay.
    write_file(
        &packet.join("review/proof_requests.json"),
        r#"[{"lane":"intelligent-ci-policy"}]"#,
    )?;
    run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
    let text = fs::read_to_string(packet.join("running-summary.md"))?;
    assert!(!text.contains(expected), "{text}");
    assert!(!text.contains("`0/0` passed"), "{text}");
    assert!(text.contains("Recorded evidence unavailable."), "{text}");
    Ok(())
}

#[test]
fn missing_required_proofs_replay_the_three_incidents_without_using_historical_authority()
-> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    historical_policy_packet(temp.path())?;
    let packet = temp.path().join("packet");
    let gate = read_json(&packet.join("review/gate_outcome.json"))?;
    let actual = read_json(&packet.join(OUTCOME))?;
    let requests = read_json(&packet.join("review/proof_requests.json"))?;
    let receipts = read_json(&packet.join("review/proof_receipts.json"))?;
    let manifest = read_json(&packet.join(MANIFEST))?;
    assert_eq!(actual["ci_evidence_result"], "not_proven");
    assert_eq!(actual["review_availability"], "disabled");
    assert_eq!(actual["run_result"], "evidence_unavailable");
    assert_eq!(manifest["authority"], "shadow-only");
    assert_eq!(manifest["compatibility"]["conclusion_disagrees"], true);
    let obligations = json_array_field(&actual, "obligations")?;
    assert_eq!(obligations.len(), 3);
    assert!(
        obligations
            .iter()
            .all(|item| item["result"] == json!({"unavailable":"deferred"}))
    );
    let ids = |rows: &Value| -> Result<BTreeSet<String>> {
        rows.as_array()
            .context("rows")?
            .iter()
            .map(|r| json_str_field(r, "id").map(str::to_owned))
            .collect()
    };
    let observed = ids(&receipts)?;
    let consumers = ids(&requests)?;
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/authority-incidents");
    for incident in ["915", "916", "921"] {
        let previous = corpus.join(incident).join("review");
        let old_gate = read_json(&previous.join("gate_outcome.json"))?;
        assert_eq!(old_gate["conclusion"], "pass");
        assert_eq!(gate["conclusion"], old_gate["conclusion"]);
        assert_eq!(gate["required_proof"], old_gate["required_proof"]);
        let plan = read_json(&previous.join("proof_portfolio.json"))?;
        let mut required = BTreeSet::new();
        for candidate in json_array_field(&plan, "candidate_tasks")? {
            if candidate["required"] == true {
                required.insert(json_str_field(candidate, "id")?.to_owned());
                assert!(
                    candidate["request_ids"]
                        .as_array()
                        .context("consumer IDs")?
                        .iter()
                        .any(|id| id.as_str().is_some_and(|v| consumers.contains(v)))
                );
            }
        }
        assert_eq!(observed, required);
        assert!(ids(&read_json(&previous.join("proof_receipts.json"))?)?.is_disjoint(&required));
    }
    let report = verify(&packet, TASKS, true)?;
    assert_eq!(
        report["finalized_outcome"]["ci_inputs_sha256"],
        actual["ci_inputs_sha256"]
    );
    assert_eq!(
        report["finalized_outcome"]["ci_evidence_result"],
        "not_proven"
    );
    verify(&packet, PACKET, true)?;
    run(
        temp.path(),
        BIN,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&packet.join("review/gate_outcome.json"))?,
            "--mode",
            "intelligent-ci",
            "--fail-on-gate",
            "true",
        ],
    )?;
    Ok(())
}

#[test]
fn matching_terminal_copies_cannot_replace_the_admitted_run_policy() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    historical_policy_packet(dir)?;
    let packet = dir.join("packet");
    let original = fs::read(packet.join(MANIFEST))?;
    let review = "review/review.json";
    let metrics = "review/metrics.json";
    let saved = [
        (review, fs::read(packet.join(review))?),
        (metrics, fs::read(packet.join(metrics))?),
    ];
    let initial = verify(&packet, TASKS, true)?;
    assert_eq!(
        initial["finalized_outcome"]["review_availability"],
        "disabled"
    );
    verify(&packet, PACKET, true)?;
    // Intentionally disabled review has identical terminal facts under both
    // modes. A hash of the projections cannot say which one was selected.
    for mode in ["review-byok", "future"] {
        let mut manifest: Value = serde_json::from_slice(&original)?;
        for (name, bytes) in &saved {
            let mut item: Value = serde_json::from_slice(bytes)?;
            assert_eq!(item["mode"], "intelligent-ci");
            item["mode"] = json!(mode);
            let encoded = serde_json::to_vec_pretty(&item)?;
            fs::write(packet.join(name), &encoded)?;
            manifest["run_sources"][*name] = json!(format!("{:x}", Sha256::digest(&encoded)));
        }
        fs::write(packet.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
        let refused = verify(&packet, TASKS, false)?;
        assert!(
            json_array_field(&refused, "issues")?
                .iter()
                .any(|issue| issue["code"] == "run_policy_mismatch")
        );
        verify(&packet, PACKET, false)?;
        run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        let text = fs::read_to_string(packet.join("running-summary.md"))?;
        assert!(text.contains("Recorded evidence unavailable."), "{text}");
        assert!(!text.contains("Shadow CI `"), "{text}");
    }
    for (name, bytes) in saved {
        fs::write(packet.join(name), bytes)?;
    }
    fs::write(packet.join(MANIFEST), original)?;
    let restored = verify(&packet, TASKS, true)?;
    assert_eq!(initial["finalized_outcome"], restored["finalized_outcome"]);
    verify(&packet, PACKET, true)?;
    Ok(())
}

#[test]
fn a_packet_missing_both_policy_witnesses_is_only_a_historical_replay() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    historical_policy_packet(dir)?;
    let packet = dir.join("packet");
    let plan = "resolved-plan.json";
    let mut resolved = read_json(&packet.join(plan))?;
    let mut manifest = read_json(&packet.join(MANIFEST))?;
    let admitted = resolved
        .as_object_mut()
        .context("plan")?
        .remove("run_policy")
        .context("review admission")?;
    assert_eq!(admitted["model_mode"], "off");
    let bytes = serde_json::to_vec_pretty(&resolved)?;
    fs::write(packet.join(plan), &bytes)?;
    manifest["run_sources"][plan] = json!(format!("{:x}", Sha256::digest(&bytes)));
    fs::write(packet.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
    let summarize = || -> Result<String> {
        run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        Ok(fs::read_to_string(packet.join("running-summary.md"))?)
    };
    assert!(summarize()?.contains("Recorded evidence unavailable."));
    let file = packet.join("events.ndjson");
    let mut history = Vec::new();
    for event in serde_json::Deserializer::from_slice(&fs::read(&file)?).into_iter::<Value>() {
        let mut row = event?;
        if row["kind"] == "run_started" {
            let digest = row["payload"]
                .as_object_mut()
                .context("start")?
                .remove("run_policy_sha256")
                .context("policy digest")?;
            assert_eq!(
                digest,
                format!("{:x}", Sha256::digest(serde_json::to_vec(&admitted)?))
            );
        }
        serde_json::to_writer(&mut history, &row)?;
        history.push(b'\n');
    }
    fs::write(&file, history)?;
    assert!(summarize()?.contains("Historical replay only."));
    let report = Command::new("python3")
        .args(["-I", "-B"])
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(TASKS),
        )
        .arg(&packet)
        .output()?;
    assert!(report.status.success());
    let replay: Value = serde_json::from_slice(&report.stdout)?;
    assert_eq!(
        replay["coverage"]["finalized_outcome"],
        "historical_replay_only"
    );
    assert!(replay["finalized_outcome"]["run_policy"].is_null());
    let strict = verify(&packet, TASKS, false)?;
    assert!(
        json_array_field(&strict, "issues")?
            .iter()
            .any(|issue| issue["code"] == "missing_run_policy")
    );
    verify(&packet, PACKET, false)?;
    Ok(())
}

pub(super) fn reject_unadmitted_skip(packet: &Path) -> Result<Value> {
    let outcome = fs::read(packet.join(OUTCOME))?;
    let sources = fs::read(packet.join(MANIFEST))?;
    let mut manifest: Value = serde_json::from_slice(&sources)?;
    let mut result: Value = serde_json::from_slice(&outcome)?;
    assert_eq!(manifest["facts"]["delivery"]["state"], "prepared");
    assert_eq!(result["delivery_result"], "prepared");
    assert_eq!(result["ci_evidence_result"], "not_proven");
    verify(packet, TASKS, true)?;
    // Keeping the prepared payload, unchanged code and an unposted gate
    // cannot support a terminal decision that no delivery was needed.
    manifest["facts"]["delivery"] = json!({"state":"not_needed"});
    result["delivery_result"] = json!("not_needed");
    let altered = serde_json::to_vec_pretty(&result)?;
    manifest["outcome_sha256"] = json!(format!("{:x}", Sha256::digest(&altered)));
    manifest["compatibility"]["delivery_result_disagrees"] = json!(true);
    fs::write(packet.join(OUTCOME), &altered)?;
    fs::write(packet.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
    let refused = verify(packet, TASKS, false)?;
    assert!(
        json_array_field(&refused, "issues")?
            .iter()
            .any(|issue| issue["code"] == "finalization_sources_mismatch")
    );
    fs::write(packet.join(OUTCOME), outcome)?;
    fs::write(packet.join(MANIFEST), sources)?;
    verify(packet, TASKS, true)
}

#[test]
fn forged_sources_and_a_rehashed_outcome_cannot_pass_either_reader() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    historical_policy_packet(temp.path())?;
    let packet = temp.path().join("packet");
    let original = fs::read(packet.join(MANIFEST))?;
    let manifest = read_json(&packet.join(MANIFEST))?;
    for (file, pointer, value) in [
        (OUTCOME, "/ci_evidence_result", json!("pass")),
        (OUTCOME, "/delivery_result", json!("confirmed")),
        (
            "review/execution_checkout.json",
            "/scope",
            json!("executed"),
        ),
        (
            "review/execution_checkout.json",
            "/revision/reviewed_commit",
            json!("f".repeat(40)),
        ),
        ("resolved-plan.json", "/dry_run", json!(false)),
        (OUTCOME, "/review_result", json!("clean")),
        (OUTCOME, "/run_result", json!("success")),
        (OUTCOME, "/ci_inputs_sha256", json!("0".repeat(64))),
        (
            "review/terminal_state.json",
            "/usable_model_lanes",
            json!(1),
        ),
        (
            "review/execution_accounting.json",
            "/tasks/0/authority",
            json!("Advisory"),
        ),
        ("review/proof_requests.json", "/0/required", json!(false)),
        (
            "review/claim_graph.json",
            "/revision/reviewed_commit",
            json!("e".repeat(40)),
        ),
        (
            "resolved-plan.json",
            "/proof_policy/matched_required",
            json!([]),
        ),
        ("resolved-profile.json", "/proof/required", json!([])),
        (
            "resolved-plan.json",
            "/selectors/except_tools",
            json!(["cargo-fmt"]),
        ),
        ("tool-status.json", "/tools/0/required", json!(true)),
        ("resolved-tools.json", "/tools/0/required_if", json!("all")),
        (
            "effective-config.json",
            "/tools/cargo-test/required",
            json!(true),
        ),
        (MANIFEST, "/policy/obligations", json!([])),
        (
            MANIFEST,
            "/ci_before_join/ci_evidence_result",
            json!("pass"),
        ),
        (MANIFEST, "/ci_before_join/obligations", json!([])),
        (
            MANIFEST,
            "/ci_before_join/ci_inputs_sha256",
            json!("a".repeat(64)),
        ),
        (MANIFEST, "/facts/required", json!([])),
        (MANIFEST, "/facts/delivery", json!({"state":"confirmed"})),
        (
            MANIFEST,
            "/compatibility/conclusion_disagrees",
            json!(false),
        ),
    ] {
        let path = packet.join(file);
        let before = fs::read(&path)?;
        let mut altered = read_json(&path)?;
        let field = altered
            .pointer_mut(pointer)
            .with_context(|| format!("missing {file}{pointer}"))?;
        assert_ne!(*field, value, "{file}{pointer}");
        *field = value;
        let changed = serde_json::to_vec(&altered)?;
        fs::write(&path, &changed)?;
        if file != MANIFEST {
            let mut resealed = manifest.clone();
            let digest = json!(format!("{:x}", Sha256::digest(changed)));
            if file == OUTCOME {
                resealed["outcome_sha256"] = digest;
            } else {
                resealed["run_sources"][file] = digest;
            }
            fs::write(packet.join(MANIFEST), serde_json::to_vec(&resealed)?)?;
        }
        for reader in [TASKS, PACKET] {
            verify(&packet, reader, false)?;
        }
        fs::write(&path, before)?;
        fs::write(packet.join(MANIFEST), &original)?;
    }
    for file in [
        OUTCOME,
        MANIFEST,
        "review/execution_checkout.json",
        "review/task_ledger_snapshot.json",
        "review/model_stages.json",
        "model_stages.ndjson",
        "resolved-tools.json",
        "resolved-profile.json",
    ] {
        let path = packet.join(file);
        let before = fs::read(&path)?;
        fs::remove_file(&path)?;
        if matches!(file, OUTCOME | MANIFEST | "review/execution_checkout.json") {
            // The protected workflow invokes this default mode. Removing
            // only a shadow file must never change its enforced result.
            let legacy = Command::new("python3")
                .args(["-I", "-B"])
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("scripts")
                        .join(PACKET),
                )
                .args(["--expected-repo-kind", "rust"])
                .arg(&packet)
                .output()?;
            assert!(
                legacy.status.success(),
                "{file} {}",
                String::from_utf8_lossy(&legacy.stderr)
            );
        }
        for reader in [TASKS, PACKET] {
            verify(&packet, reader, false)?;
        }
        fs::write(path, before)?;
    }
    verify(&packet, TASKS, true)?;
    verify(&packet, PACKET, true)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn action_only_projects_verified_current_revision_and_legacy_gate_stays_separate() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    run_required_impact_fixture(
        temp.path(),
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let packet = temp.path().join("packet");
    let verified = verify(&packet, TASKS, true)?;
    assert_eq!(verified["finalized_outcome"]["ci_evidence_result"], "pass");
    assert_eq!(
        verified["finalized_outcome"]["review_availability"],
        "disabled"
    );
    let action = include_str!("../../action.yml");
    let (_, rest) = action
        .split_once("- name: Verify shadow outcome")
        .context("shadow step")?;
    let (_, script) = rest.split_once("      run: |\n").context("shell")?;
    let (script, _) = script.split_once("    # ").context("next step")?;
    let out = temp.path().join("shadow-output");
    for (build, head, mode, preset, pass, event, positive) in [
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "",
            "manual",
            "pull_request",
            true,
        ),
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "",
            "auto",
            "merge_group",
            true,
        ),
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "",
            "auto",
            "pull_request",
            false,
        ),
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "",
            "opened",
            "merge_group",
            false,
        ),
        (
            "failure",
            "HEAD",
            "intelligent-ci",
            "",
            "manual",
            "push",
            false,
        ),
        (
            "success",
            "HEAD~1",
            "intelligent-ci",
            "",
            "manual",
            "push",
            false,
        ),
        (
            "success",
            "HEAD",
            "review-byok",
            "",
            "manual",
            "push",
            false,
        ),
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "gate",
            "manual",
            "push",
            false,
        ),
        (
            "success",
            "HEAD",
            "intelligent-ci",
            "strict",
            "manual",
            "push",
            false,
        ),
        ("success", "HEAD", "", "", "manual", "push", false),
    ] {
        let result = isolated_command("bash", temp.path())
            .args(["-c", script])
            .env("PACKET_OUTCOME", build)
            .env("POST_OUTCOME", "skipped")
            .env("PACKET_PATH", &packet)
            .env("REPO_ROOT", temp.path().join("repo"))
            .env("BASE_REF", "HEAD~1")
            .env("REVIEW_REF", head)
            .env("PR_HEAD", "")
            .env("TRUSTED_HEAD", "")
            .env("TRUSTED_TREE", "")
            .env("POSTING", "artifact-only")
            .env("MODEL_MODE", "off")
            .env("RUN_MODE", mode)
            .env("REVIEW_MODE", preset)
            .env("RUN_PASS", pass)
            .env("GITHUB_EVENT_NAME", event)
            .env("EVENT_ACTION", "opened")
            .env("GITHUB_ACTION_PATH", env!("CARGO_MANIFEST_DIR"))
            .env("GITHUB_OUTPUT", &out)
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let data = fs::read_to_string(&out)?;
        assert_eq!(data.lines().count(), 8);
        assert!(
            data.contains(&format!("shadow-verified={positive}\n")),
            "{data}"
        );
        assert!(data.contains(if positive {
            "shadow-ci-evidence-result=pass\n"
        } else {
            "shadow-ci-evidence-result=not_proven\n"
        }));
        fs::remove_file(&out)?;
    }
    Ok(())
}

#[test]
fn current_failing_assertion_survives_missing_evidence_and_legacy_check_enforcement() -> Result<()>
{
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    // Cargo prints the same package-relative harness label on both sides
    // of this workspace. Only the member's assertion fails on head.
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"required-case\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\nmembers = [\"member\"]\n",
    )?;
    write_file(
        &repo.join("member/Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nrequired-case = { path = \"..\" }\n",
    )?;
    write_file(
        &repo.join("tests/case.rs"),
        "#[test]\nfn stable_value() { assert_eq!(required_case::answer(), 42); }\n",
    )?;
    write_file(
        &repo.join("member/tests/case.rs"),
        "#[test]\nfn stable_value() { assert_eq!(required_case::answer(), 41); }\n",
    )?;
    run(&repo, "cargo", &["generate-lockfile", "--offline"])?;
    init_minimal_repo(&repo)?;
    run(
        &repo,
        "cargo",
        &[
            "test",
            "--locked",
            "--offline",
            "-p",
            "required-case",
            "--test",
            "case",
            "stable_value",
            "--",
            "--exact",
        ],
    )?;
    let config = dir.join("profile.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[tools.cargo-test]
required = true
default = "always"
[[proof.required]]
id = "answer"
command = "cargo test --locked --offline -p member --test=case stable_value -- --exact"
reason = "Require the committed value."
cost = "focused-test"
required = true
"#,
    )?;
    let packet = dir.join("packet");
    run(
        dir,
        BIN,
        &[
            "run",
            "--root",
            path_str(&repo)?,
            "--config",
            path_str(&config)?,
            "--head",
            "HEAD",
            "--base",
            "HEAD~1",
            "--out",
            path_str(&packet)?,
            "--model-mode",
            "off",
            "--mode",
            "intelligent-ci",
            "--posting",
            "artifact-only",
            "--no-github-summary",
            "--fail-on-gate",
            "false",
            "--tools",
            "cargo-allow",
        ],
    )?;
    let outcome = read_json(&packet.join(OUTCOME))?;
    assert_eq!(outcome["ci_evidence_result"], "fail");
    assert_eq!(outcome["run_result"], "code_failure");
    assert_eq!(
        outcome["obligations"],
        json!([
            {"id":"proof-policy:answer","result":"violation"},
            {"id":"sensor:cargo-test","result":{"unavailable":"missing"}}
        ])
    );
    let report = verify(&packet, TASKS, true)?;
    assert_eq!(
        report["finalized_outcome"]["obligations"],
        outcome["obligations"]
    );
    for saved in [false, true] {
        if saved {
            run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        }
        let text = fs::read_to_string(packet.join("running-summary.md"))?;
        assert!(
            text.contains("`stable_value` in Cargo test target `case` of package `member` failed on the reviewed commit."),
            "{text}"
        );
        assert!(
            text.contains("`review/proof_receipts.json#/0/commands/0`"),
            "{text}"
        );
        assert!(!text.contains("in `tests/case.rs`"), "{text}");
        assert!(!text.contains("passed on the reviewed commit"), "{text}");
    }
    let status = isolated_command(BIN, dir)
        .args([
            "gate-check",
            "--gate-outcome",
            path_str(&packet.join("review/gate_outcome.json"))?,
            "--mode",
            "intelligent-ci",
            "--fail-on-gate",
            "true",
        ])
        .output()?;
    assert_eq!(status.status.code(), Some(1));
    Ok(())
}

#[test]
fn final_follow_up_surfaces_and_model_availability_do_not_rewrite_missing_ci() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let config = dir.join("profile.toml");
    let tools = "tokmd,cargo-allow,ripr,unsafe-review,ast-grep,actionlint,coverage";
    let mut policy = String::from(
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
[review_body]
summary_only_body = "post_all"
[[lanes]]
id = "correctness"
role = "Correctness"
focus = "Inspect the changed answer"
[tools.cargo-fmt]
enabled = true
required = true
default = "always"
"#,
    );
    // This selector omits a Required tool. The configured obligation must
    // survive even when a model supplies an otherwise usable clean review.
    for tool in tools.split(',') {
        policy.push_str(&format!(
            "[tools.{tool}]\nenabled = false\nrequired = false\n"
        ));
    }
    write_file(&config, &policy)?;
    let empty =
        json!({"summary":"fake provider ok","inline_comments":[],"summary_only_findings":[]});
    let reason = "Add a regression test for the changed answer";
    let finding = json!({"summary":reason,"inline_comments":[],"summary_only_findings":[{
        "severity":"medium","confidence":"high","reason":reason,
        "evidence":"src/lib.rs changes answer from 41 to 42 without updating a test."
    }]});
    let mut clear = empty.clone();
    clear["verdict"] = json!("clear");
    clear["distillation"] = json!("Checked the answer.");
    let mut frozen = BTreeSet::new();
    for (label, calls, budget, content) in [
        ("not_proven", 0, "6", &empty),
        ("limited", 2, "1", &empty),
        ("clean", 5, "6", &empty),
        ("findings", 6, "6", &finding),
        ("reported", 5, "6", &clear),
    ] {
        let packet = dir.join(label);
        let expected = if label == "reported" {
            write_file(
                &config,
                &format!("{policy}\n[gate]\nreview_forward = true\n"),
            )?;
            "clean"
        } else {
            label
        };
        let mut args = vec![
            "run",
            "--root",
            path_str(&repo)?,
            "--config",
            path_str(&config)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&packet)?,
            "--mode",
            "intelligent-ci",
            "--posting",
            "artifact-only",
            "--run-pass",
            "opened",
            "--fail-on-gate",
            "false",
            "--no-github-summary",
            "--tools",
            tools,
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "correctness",
            "--model-concurrency",
            "1",
            "--model-timeout-sec",
            "5",
            "--max-model-calls",
            budget,
            "--model-mode",
        ];
        if calls == 0 {
            args.push("off");
            run(dir, BIN, &args)?;
        } else {
            args.push("auto");
            let mut responses = vec![content.to_string(); calls];
            responses[0] = empty.to_string();
            let (url, provider) = super::spawn_fake_openai_provider_with_contents(responses)?;
            super::run_with_env(
                dir,
                BIN,
                &args,
                &[
                    ("UB_REVIEW_MINIMAX_API_KEY", "local-test-only"),
                    ("UB_REVIEW_MINIMAX_API_URL", &url),
                ],
            )?;
            assert_eq!(super::join_fake_provider(provider)?.len(), calls);
        }
        let manifest = read_json(&packet.join(MANIFEST))?;
        let outcome = read_json(&packet.join(OUTCOME))?;
        assert_eq!(outcome["ci_evidence_result"], "not_proven");
        assert_eq!(
            outcome["obligations"],
            json!([{"id":"sensor:cargo-fmt","result":{"unavailable":"missing"}}])
        );
        assert_eq!(outcome["review_result"], expected);
        assert_eq!(
            outcome["ci_inputs_sha256"],
            manifest["ci_before_join"]["ci_inputs_sha256"]
        );
        frozen.insert(serde_json::to_vec(&manifest["ci_before_join"])?);
        let report = verify(&packet, TASKS, true)?;
        assert_eq!(report["finalized_outcome"]["review_result"], expected);
        if label == "reported" {
            check_reporter_replay(&packet)?;
        }
        if label == "clean" {
            let review = packet.join("review");
            let metrics = read_json(&review.join("metrics.json"))?;
            let terminal = read_json(&review.join("terminal_state.json"))?;
            let skipped = read_json(&review.join("github-review-skip.json"))?;
            assert_eq!(metrics["summary_only_findings"], 1);
            assert_eq!(terminal["summary_only_findings"], 2);
            assert_eq!(terminal["substantive_summary_only_findings"], 0);
            assert_eq!(skipped["summary_only_findings"], 2);
            verify(&packet, PACKET, true)?;
        }
    }
    assert_eq!(frozen.len(), 1);
    Ok(())
}

fn check_reporter_replay(packet: &Path) -> Result<()> {
    let observation = read_json(&packet.join("review/reporter_resolution.json"))?;
    assert_eq!(observation["selected"]["verdict"], "clear");
    let turn = json_str_field(&observation["selected"], "receipt")?;
    let manifest = read_json(&packet.join(MANIFEST))?;
    for (file, field, value) in [
        (turn, "response_summary", json!("different conclusion")),
        (turn, "routed_evidence_refs", json!([false])),
        (turn, "prompt_packet_path", json!(false)),
        (
            "review/threads/reporter/thread.json",
            "latest_conclusion",
            json!("different conclusion"),
        ),
        (
            "review/threads/reporter/thread.json",
            "terminal_reason",
            Value::Null,
        ),
        (
            "review/threads/reporter/thread.json",
            "cohort_id",
            Value::Null,
        ),
        (
            "review/threads/reporter/thread.json",
            "turns",
            json!([1, "turn-000"]),
        ),
    ] {
        let path = packet.join(file);
        let original = fs::read(&path)?;
        let mut changed = read_json(&path)?;
        assert_ne!(changed[field], value);
        changed[field] = value;
        let raw = serde_json::to_vec(&changed)?;
        let mut resealed = manifest.clone();
        resealed["run_sources"][file] = json!(format!("{:x}", Sha256::digest(&raw)));
        fs::write(&path, &raw)?;
        fs::write(packet.join(MANIFEST), serde_json::to_vec(&resealed)?)?;
        verify(packet, TASKS, false)?;
        fs::write(&path, &original)?;
    }
    fs::write(packet.join(MANIFEST), serde_json::to_vec(&manifest)?)?;
    verify(packet, TASKS, true)?;
    Ok(())
}

#[test]
fn missing_reporter_keeps_current_findings_partial_and_has_a_real_receipt() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let config = dir.join("config.toml");
    let out = dir.join("packet");
    write_file(
        &config,
        r#"[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
[gate]
review_forward = true
[review_body]
summary_only_body = "post_all"
[[lanes]]
id = "correctness"
role = "Correctness"
focus = "Check the answer"
[tools.tokmd]
enabled = false
required = false
"#,
    )?;
    let reason = "Add a regression test for the changed answer";
    let finding = json!({"summary":reason,"inline_comments":[],"summary_only_findings":[{
        "severity":"medium","confidence":"high","reason":reason,
        "evidence":"src/lib.rs changes answer from 41 to 42 without updating a test."
    }]});
    let (url, provider) = super::spawn_fake_openai_provider_with_contents(vec![
        super::fake_openai_lane_content(),
        finding.to_string(),
    ])?;
    super::run_with_env(
        dir,
        BIN,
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
            "--run-pass",
            "opened",
            "--posting",
            "review",
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--lanes",
            "correctness",
            "--tools",
            "tokmd",
            "--fail-on-gate",
            "false",
            "--model-timeout-sec",
            "5",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "local-test-only"),
            ("UB_REVIEW_MINIMAX_API_URL", &url),
        ],
    )?;
    assert_eq!(super::join_fake_provider(provider)?.len(), 2);
    let row = read_json(&out.join(OUTCOME))?;
    assert_eq!(row["review_result"], "findings");
    assert_eq!(row["review_availability"], "partial");
    let gate = read_json(&out.join("review/gate_outcome.json"))?;
    let gap = json_array_field(&gate, "reasons")?
        .iter()
        .find(|r| r["id"] == "reporter-absent")
        .context("missing reporter gap")?;
    assert_eq!(gap["receipt"], "review/reporter_resolution.json");
    let receipt = out.join("review/reporter_resolution.json");
    let mut observed = read_json(&receipt)?;
    assert_eq!(observed["selected"]["state"], "absent");
    assert_eq!(observed["revision"], row["revision"]);
    verify(&out, TASKS, true)?;
    observed["selected"] = json!({"state":"selected","verdict":"clear","receipt":"review/threads/reporter/turn-000.json"});
    fs::write(&receipt, serde_json::to_vec(&observed)?)?;
    verify(&out, TASKS, false)?;
    Ok(())
}

#[test]
fn distinct_workspace_binaries_can_run_the_same_unit_case() -> Result<()> {
    use super::FixtureCommandExt;

    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    write_file(
        &repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
    )?;
    for name in ["alpha", "beta"] {
        let package = repo.join(name);
        write_file(
            &package.join("Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )?;
        write_file(
            &package.join("src/main.rs"),
            "fn main() {}\n#[test]\nfn shared() { assert_eq!(1, 1); }\n",
        )?;
    }
    run(&repo, "cargo", &["generate-lockfile", "--offline"])?;
    init_minimal_repo(&repo)?;
    let config = dir.join("profile.toml");
    let inventory = "tokmd,cargo-allow,ripr,unsafe-review,ast-grep,actionlint,coverage";
    let mut profile = r#"profile = "gh-runner"
[repo]
kind = "rust"
ledger = ""
[tools.cargo-test]
enabled = true
required = true
default = "always"
"#
    .to_owned();
    for name in inventory.split(',') {
        profile.push_str(&format!(
            "\n[tools.{name}]\nenabled = false\nrequired = false\n"
        ));
    }
    write_file(&config, &profile)?;
    // Resolve the test's real toolchain without giving sensors a home directory.
    let toolchain = Path::new(env!("CARGO")).parent().context("toolchain")?;
    let path = std::env::var_os("PATH").context("PATH")?;
    let tools = std::env::join_paths(
        std::iter::once(toolchain.to_owned()).chain(std::env::split_paths(&path)),
    )?;
    for (value, expected, result) in [("2", "pass", "satisfied"), ("3", "fail", "violation")] {
        write_file(
            &repo.join("beta/src/main.rs"),
            &format!("fn main() {{}}\n#[test]\nfn shared() {{ assert_eq!(1 + 1, {value}); }}\n"),
        )?;
        run(&repo, "git", &["add", "beta"])?;
        run(&repo, "git", &["commit", "-m", "check the sum"])?;
        let packet = dir.join(expected);
        let output = isolated_command(BIN, dir)
            .env("PATH", &tools)
            .args([
                "run",
                "--root",
                path_str(&repo)?,
                "--config",
                path_str(&config)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&packet)?,
                "--mode",
                "intelligent-ci",
                "--model-mode",
                "off",
                "--posting",
                "artifact-only",
                "--no-github-summary",
                "--fail-on-gate",
                "false",
                "--tools",
                &format!("{inventory},cargo-test"),
            ])
            .fixture_output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sensor = packet.join("sensors/cargo-test");
        let stderr = fs::read_to_string(sensor.join("stderr.txt"))?.replace('\\', "/");
        assert_eq!(
            stderr.matches("Running unittests src/main.rs").count(),
            2,
            "{} {stderr}",
            read_json(&sensor.join("ub-review-sensor-status.json"))?
        );
        for name in ["alpha", "beta"] {
            assert!(stderr.contains(&format!("debug/deps/{name}-")), "{stderr}");
        }
        let stdout = fs::read_to_string(sensor.join("stdout.txt"))?;
        assert_eq!(stdout.matches("test shared ... ").count(), 2, "{stdout}");
        let outcome = read_json(&packet.join(OUTCOME))?;
        assert_eq!(
            outcome["ci_evidence_result"], expected,
            "{}",
            outcome["obligations"]
        );
        assert_eq!(
            outcome["obligations"],
            json!([{"id":"sensor:cargo-test", "result":result}])
        );
        assert_eq!(outcome["review_availability"], "disabled");
        for script in [TASKS, PACKET] {
            verify(&packet, script, true)?;
        }
    }
    Ok(())
}

// A changed integration module and an unrelated unit hunk can be cleanly
// separated even when the Cargo test root itself did not change.
#[test]
fn changed_integration_module_requires_the_compiled_case_and_a_clean_split() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let module = "tests/cli/checks.rs";
    let assertion = "#[test]\nfn answer() { assert_eq!(example::answer(), 42); }\n";
    for case in ["compiled", "unused", "mixed", "production"] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let repo = dir.join("repo");
        let packet = dir.join("packet");
        write_file(&repo.join(".gitignore"), "/target/\n")?;
        write_file(
            &repo.join("Cargo.toml"),
            "[package]\nname='example'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        write_file(
            &repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"example\"\nversion = \"0.1.0\"\n",
        )?;
        init_minimal_repo(&repo)?;
        let harness = if case == "unused" {
            format!("mod checks {{\n{assertion}}}\n")
        } else {
            "#[path = \"cli/checks.rs\"] mod checks;\n".to_owned()
        };
        write_file(&repo.join("tests/cli.rs"), &harness)?;
        let extra = if case == "production" {
            "#[path = \"../tests/cli/checks.rs\"] mod shared;\n"
        } else {
            ""
        };
        let commit = |answer: usize, test: &str| -> Result<()> {
            write_file(
                &repo.join("src/lib.rs"),
                &format!(
                    "{extra}pub fn answer() -> usize {{\n    {answer}\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn unit() {{\n        assert_eq!(super::answer(), {answer});\n    }}\n}}\n"
                ),
            )?;
            write_file(&repo.join(module), test)?;
            run(&repo, "git", &["add", "."])?;
            run(&repo, "git", &["commit", "-m", &format!("return {answer}")])
        };
        commit(41, "// existing module\n")?;
        if case == "mixed" {
            write_file(
                &repo.join("src/mixed.rs"),
                "pub fn value() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn unit() { assert_eq!(super::value(), 1); }\n}\n",
            )?;
        }
        commit(42, assertion)?;
        let config = dir.join("config.toml");
        write_file(
            &config,
            r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "answer"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --test cli checks::answer -- --exact"
reason = "Compare the exact changed case."
cost = "focused-test"
timeout_sec = 60
required = true
"#,
        )?;
        super::run_offline_cargo_proof(dir, &config)?;
        let receipts = read_json(&packet.join("review/proof_receipts.json"))?;
        let proof = &receipts[0];
        let commands = json_array_field(proof, "commands")?;
        assert_eq!(commands[0]["exit_code"], 0, "{case}: {proof}");
        let policy = read_json(&packet.join(OUTCOME))?;
        let obligation = json_array_field(&policy, "obligations")?
            .iter()
            .find(|row| row["id"] == "proof-policy:answer")
            .context("answer policy")?;
        let base = packet.join(json_str_field(&commands[1], "stderr")?);
        let selection = read_json(&base.with_file_name("base-plus-tests-selection.json"))?;
        if case == "mixed" {
            assert_eq!(proof["result"], "base_patch_failed", "{proof}");
            assert_eq!(commands[1]["exit_code"], Value::Null);
            assert!(json_str_field(&selection, "refusal")?.contains("src/mixed.rs"));
        } else {
            assert_eq!(commands[1]["exit_code"], 101, "{case}: {proof}");
            let output = fs::read_to_string(packet.join(json_str_field(&commands[1], "stdout")?))?;
            assert!(
                output.contains("test checks::answer ... FAILED"),
                "{case}: {output}"
            );
            if case == "compiled" {
                assert_eq!(proof["result"], "discriminating", "{}", proof["reason"]);
                assert_eq!(selection["cargo_integration"], "tests/cli.rs");
                assert_eq!(selection["cargo_test_module"], module);
                let patch = fs::read_to_string(base.with_file_name("base-plus-tests.patch"))?;
                assert!(patch.contains(module) && !patch.contains("src/lib.rs"));
                let inventory = read_json(&base.with_file_name("cargo-test-inputs.json"))?;
                assert_eq!(inventory["transplanted_paths"], json!([module]));
                assert!(inventory["inputs"][module].is_string());
            } else {
                assert_eq!(
                    proof["result"], "test_execution_unproven",
                    "{case}: {proof}"
                );
                if case == "production" {
                    assert!(
                        json_str_field(proof, "reason")?
                            .contains("production input tests/cli/checks.rs")
                    );
                }
            }
        }
        assert_eq!(
            obligation["result"] == "satisfied",
            case == "compiled",
            "{case}"
        );
        verify(&packet, TASKS, true)?;
        verify(&packet, PACKET, true)?;
        let statement = "`checks::answer` in Cargo test target `cli` failed on the baseline with the selected tests and passed on the reviewed commit.";
        for saved in [false, true] {
            if saved {
                run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
            }
            let summary = fs::read_to_string(packet.join("running-summary.md"))?;
            assert_eq!(
                summary.contains(statement),
                case == "compiled",
                "{case}: {summary}"
            );
            assert_eq!(
                summary.contains("`review/proof_receipts.json#/0/commands`"),
                case == "compiled",
                "{case}: {summary}"
            );
            assert!(
                !summary.contains("failed on the reviewed commit"),
                "{case}: {summary}"
            );
        }
        if case == "compiled" {
            let mut altered = receipts.clone();
            altered[0]["commands"][1]["command"] = json!("cargo test --locked --test other");
            fs::write(
                packet.join("review/proof_receipts.json"),
                serde_json::to_vec(&altered)?,
            )?;
            run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
            let summary = fs::read_to_string(packet.join("running-summary.md"))?;
            assert!(!summary.contains(statement), "{summary}");
            assert!(
                summary.contains("Recorded evidence unavailable."),
                "{summary}"
            );
        }
    }
    Ok(())
}

// The sensor is a local stand-in. Exercise both CLI projections from an
// admitted run, including the original stdout, threshold and sealed sources.
#[cfg(unix)]
#[test]
fn explain_only_verified_incomplete_ripr_coverage() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    for (count, skipped, ci, explanation) in [
        (0, json!(["python"]), "not_proven", "RIPR skipped Python."),
        (
            2,
            json!(["python"]),
            "fail",
            "At least 2 unsuppressed exposure gaps.",
        ),
        (
            0,
            json!(["python", "[injected](url)\n# forged"]),
            "not_proven",
            "RIPR skipped preview languages.",
        ),
        (0, json!([]), "pass", ""),
    ] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let repo = dir.join("repo");
        init_minimal_repo(&repo)?;
        let badge = json!({
            "schema_version":"0.6",
            "counts":{"unsuppressed_exposure_gaps":count},
            "preview_skipped": skipped,
        });
        let tool = dir.join("ripr");
        super::write_executable_fixture(&tool, &format!("#!/bin/sh\nprintf '%s\\n' '{badge}'\n"))?;
        let config = dir.join("profile.toml");
        write_file(
            &config,
            &format!(
                r#"profile = "gh-runner"
[repo]
kind = "rust"
ledger = ""
[tools.ripr]
enabled = true
command = "{}"
default = "always"
required = true
[tools.ripr.gate]
scope = "on-diff"
max_new_unsuppressed = 0
"#,
                path_str(&tool)?
            ),
        )?;
        let packet = dir.join("packet");
        run(
            dir,
            BIN,
            &[
                "run",
                "--root",
                path_str(&repo)?,
                "--config",
                path_str(&config)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&packet)?,
                "--mode",
                "intelligent-ci",
                "--model-mode",
                "off",
                "--posting",
                "artifact-only",
                "--no-github-summary",
                "--fail-on-gate",
                "false",
                "--tools",
                "ripr",
            ],
        )?;
        let outcome = read_json(&packet.join(OUTCOME))?;
        assert_eq!(outcome["ci_evidence_result"], ci, "{outcome}");
        let path = packet.join("running-summary.md");
        let pointer = "sensors/ripr/gate-decision.json#/preview_skipped";
        for saved in [false, true] {
            if saved {
                run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
            }
            let summary = fs::read_to_string(&path)?;
            assert!(summary.contains(explanation), "{summary}");
            assert_eq!(summary.contains(pointer), ci != "pass", "{summary}");
            assert_eq!(summary.contains("At least "), count > 0, "{summary}");
            assert!(!summary.contains("[injected]"), "{summary}");
            assert_eq!(read_json(&packet.join(OUTCOME))?, outcome);
        }
        if ci != "pass" {
            let mut changed = badge;
            changed["preview_skipped"] = json!(["perl"]);
            write_file(
                &packet.join("sensors/ripr/gate-decision.json"),
                &changed.to_string(),
            )?;
            run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
            let summary = fs::read_to_string(&path)?;
            assert!(!summary.contains(pointer), "{summary}");
            assert!(!summary.contains("Shadow CI "), "{summary}");
        }
    }
    Ok(())
}

#[test]
fn posting_permission_follows_the_admitted_pass_even_after_policy_rehash() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let config = dir.join("policy.toml");
    write_file(
        &config,
        "profile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\n[gate]\npost_review_on = [\"opened\"]\n",
    )?;
    for (pass, posting, denied) in [
        ("opened", "review", false),
        ("synchronize", "review", true),
        ("pull_request_other", "review", true),
        ("manual", "review", false),
        ("synchronize", "artifact-only", false),
    ] {
        let packet = dir.join(format!("{pass}-{posting}"));
        run(
            dir,
            BIN,
            &[
                "run",
                "--root",
                path_str(&repo)?,
                "--config",
                path_str(&config)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&packet)?,
                "--mode",
                "intelligent-ci",
                "--model-mode",
                "off",
                "--posting",
                posting,
                "--fail-on-gate",
                "false",
                "--run-pass",
                pass,
                "--dry-run",
                "--no-github-summary",
            ],
        )?;
        let skip = read_json(&packet.join("review/github-review-skip.json"))?;
        let metrics = read_json(&packet.join("review/metrics.json"))?;
        let terminal = read_json(&packet.join("review/terminal_state.json"))?;
        assert_eq!(metrics["run_pass"], pass);
        if pass == "pull_request_other" {
            assert_eq!(
                skip["reason"],
                "This pull request event has no eligible posting action. Its review remains in the artifacts."
            );
        }
        assert_eq!(
            metrics["review_payload_status"],
            terminal["review_payload_status"]
        );
        assert_eq!(
            skip["review_payload_status"],
            metrics["review_payload_status"]
        );
        assert_eq!(
            skip["review_payload_status"] == "skipped_pass_policy",
            denied
        );
        for script in [TASKS, PACKET] {
            verify(&packet, script, true)?;
        }

        // Reverse pass membership without changing the start or the recorded
        // payload decision. Manual, catch-all and artifact-only retain their
        // normal bypass or unconditional refusal.
        let mut manifest = read_json(&packet.join(MANIFEST))?;
        for name in [
            "effective-config.json",
            "resolved-plan.json",
            "resolved-profile.json",
        ] {
            let mut value = read_json(&packet.join(name))?;
            assert_eq!(value["gate"]["post_review_on"], json!(["opened"]));
            value["gate"]["post_review_on"] = json!(["synchronize", "pull_request_other"]);
            let raw = serde_json::to_vec_pretty(&value)?;
            fs::write(packet.join(name), &raw)?;
            manifest["run_sources"][name] = json!(format!("{:x}", Sha256::digest(&raw)));
        }
        fs::write(packet.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
        let same = posting == "artifact-only" || matches!(pass, "manual" | "pull_request_other");
        let report = verify(&packet, TASKS, same)?;
        if !same {
            assert!(
                json_array_field(&report, "issues")?
                    .iter()
                    .any(|item| item["code"] == "posting_policy_mismatch")
            );
        }
        verify(&packet, PACKET, same)?;
        run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        let markdown = fs::read_to_string(packet.join("running-summary.md"))?;
        assert_eq!(markdown.contains("Shadow CI "), same, "{pass} {posting}");
        assert_eq!(markdown.contains("Recorded evidence unavailable"), !same);
    }
    Ok(())
}

fn gate_source_digest(mut gate: Value) -> Result<Value> {
    let source = gate.as_object_mut().context("gate")?;
    for key in [
        "publication_result",
        "gate_result",
        "delivery_result",
        "delivery_reason",
        "delivery_attempt",
        "delivery_receipt_sha256",
        "delivery_review_sha256",
    ] {
        source.remove(key);
    }
    gate["not_proven_reasons"]
        .as_array_mut()
        .context("gate reasons")?
        .retain(|v| !v.as_str().is_some_and(|s| s.starts_with("publication:")));
    let raw = serde_json::to_vec(&gate)?;
    Ok(json!(format!("{:x}", Sha256::digest(&raw))))
}

fn write_bound_source(packet: &Path, path: &str, data: &Value) -> Result<Value> {
    let raw = serde_json::to_vec_pretty(data)?;
    fs::write(packet.join(path), &raw)?;
    Ok(json!(format!("{:x}", Sha256::digest(&raw))))
}

#[test]
fn quiet_model_off_packet_cannot_claim_reviewer_value_or_a_prepared_body() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    historical_policy_packet(dir)?;
    let packet = dir.join("packet");
    let terminal_path = "review/terminal_state.json";
    let review_path = "review/review.json";
    let metrics_path = "review/metrics.json";
    let gate_path = "review/gate_outcome.json";
    let skip = "review/github-review-skip.json";
    let payload = "review/github-review.json";
    let mut terminal = read_json(&packet.join(terminal_path))?;
    let mut review = read_json(&packet.join(review_path))?;
    let mut metrics = read_json(&packet.join(metrics_path))?;
    let mut manifest = read_json(&packet.join(MANIFEST))?;
    let original = verify(&packet, TASKS, true)?;
    assert_eq!(
        original["finalized_outcome"]["review_availability"],
        "disabled"
    );
    assert_eq!(terminal["status"], "artifact-only");
    assert_eq!(terminal["reviewer_value_present"], false);
    let store = |name: &str, data: &Value| write_bound_source(&packet, name, data);
    let refuse = |expected: &str| -> Result<()> {
        let report = verify(&packet, TASKS, false)?;
        assert!(
            json_array_field(&report, "issues")?
                .iter()
                .any(|issue| issue["code"] == expected),
            "{:?}",
            report["issues"]
        );
        verify(&packet, PACKET, false)?;
        run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        let summary = fs::read_to_string(packet.join("running-summary.md"))?;
        assert!(
            summary.contains("Recorded evidence unavailable."),
            "{summary}"
        );
        assert!(!summary.contains("Shadow CI "), "{summary}");
        Ok(())
    };
    // Give both copies and their raw hashes the same impossible value.
    terminal["reviewer_value_present"] = json!(true);
    review["terminal_state"] = terminal.clone();
    manifest["run_sources"][terminal_path] = store(terminal_path, &terminal)?;
    manifest["run_sources"][review_path] = store(review_path, &review)?;
    store(MANIFEST, &manifest)?;
    refuse("invalid_terminal_state_combination")?;

    // Now construct a self-consistent prepared summary, preserving the real
    // admission of a model-off run and the original frozen CI evidence.
    let body = "## Verification questions\nCheck the changed branch.";
    terminal["status"] = json!("needs-reviewer-attention");
    terminal["review_payload_status"] = json!("prepared");
    terminal["reason"] = json!("A grouped PR review was prepared.");
    review["terminal_state"] = terminal.clone();
    metrics["terminal_state"] = terminal["status"].clone();
    metrics["review_payload_status"] = json!("prepared");
    metrics["prepared_review_body"] = json!(true);
    metrics["github_review_body_bytes"] = json!(body.len());
    let events = packet.join("events.ndjson");
    let mut stream = Vec::new();
    for row in serde_json::Deserializer::from_slice(&fs::read(&events)?).into_iter::<Value>() {
        let mut event = row?;
        if event["kind"] == "terminal_state" {
            event["payload"] =
                json!({"status":terminal["status"],"review_payload_status":"prepared"});
        }
        serde_json::to_writer(&mut stream, &event)?;
        stream.push(b'\n');
    }
    fs::write(events, stream)?;
    fs::remove_file(packet.join(skip))?;
    manifest["run_sources"]
        .as_object_mut()
        .context("run sources")?
        .remove(skip)
        .context("skip source")?;
    let prepared = json!({"event":"COMMENT","body":body,"comments":[]});
    for (name, item) in [
        (payload, &prepared),
        (terminal_path, &terminal),
        (review_path, &review),
        (metrics_path, &metrics),
    ] {
        manifest["run_sources"][name] = store(name, item)?;
    }
    let mut gate = read_json(&packet.join(gate_path))?;
    gate["prepared_delivery"] =
        json!({"kind":"prepared","sha256":manifest["run_sources"][payload]});
    gate["terminal_status"] = terminal["status"].clone();
    gate["delivery_result"] = json!("prepared");
    gate["delivery_reason"] = json!("post_confirmation_unavailable");
    gate["publication_result"] = json!("not_proven");
    gate["gate_result"] = json!("not_proven");
    manifest["delivery_sources"][gate_path] = store(gate_path, &gate)?;
    manifest["gate_source_sha256"] = gate_source_digest(gate)?;
    manifest["facts"]["delivery"] = json!({"state":"prepared"});
    manifest["compatibility"]["delivery_result"] = json!("prepared");
    let outcome = fs::read_to_string(packet.join(OUTCOME))?.replace(
        "\"delivery_result\": \"not_needed\"",
        "\"delivery_result\": \"prepared\"",
    );
    fs::write(packet.join(OUTCOME), &outcome)?;
    manifest["outcome_sha256"] = json!(format!("{:x}", Sha256::digest(outcome.as_bytes())));
    store(MANIFEST, &manifest)?;
    refuse("posting_policy_mismatch")
}

#[test]
fn suppressed_body_preserves_the_exact_prepared_inline_review() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    init_minimal_repo(&repo)?;
    let config = dir.join("profile.toml");
    let tools = "tokmd,cargo-allow,ripr,unsafe-review,ast-grep,actionlint,coverage";
    let mut policy = String::from(
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
posting_engine = "artifact"
[review_body]
summary_only_body = "suppress"
[[lanes]]
id = "correctness"
role = "Correctness"
focus = "Inspect the changed answer"
"#,
    );
    for tool in tools.split(',') {
        policy.push_str(&format!(
            "[tools.{tool}]\nenabled = false\nrequired = false\n"
        ));
    }
    write_file(&config, &policy)?;
    let packet = dir.join("packet");
    let finding = "The answer changed from 41 to 42 but the caller still expects 41. Restore the stable value or update the caller";
    let responses = [
        json!({"summary":"ok","inline_comments":[],"summary_only_findings":[]}),
        json!({"observations":[{"claim":finding,"status":"confirmed","kind":"bug","severity":"high",
            "confidence":"high","path":"src/lib.rs","line":2,"dedupe_key":"changed-answer",
            "evidence":["The return value changed without a matching contract change."]}],
            "candidate_findings":[{"path":"src/lib.rs","line":2,"body":finding,"severity":"high",
                "confidence":"high","evidence":"src/lib.rs:2 now returns 42.","suggestion":"    41"}],
            "summary_only_findings":[{"severity":"medium","confidence":"high",
                "reason":"The current contract is still 41 while the example about the lane roster declares 42.",
                "evidence":"In src/lib.rs the published constant and the changed response are inconsistent."}]}),
        json!({"observations":[],"candidate_findings":[],"summary_only_findings":[],"proof_requests":[]}),
        json!({"decisions":[{"path":"src/lib.rs","line":2,"disposition":"inline",
            "confidence":"high","reason":"The current source and local expectation disagree."}]}),
    ];
    let (url, provider) = super::spawn_fake_openai_provider_with_contents(
        responses.iter().map(Value::to_string).collect(),
    )?;
    super::run_with_env(
        dir,
        BIN,
        &[
            "run",
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&packet)?,
            "--config",
            path_str(&config)?,
            "--mode",
            "intelligent-ci",
            "--posting",
            "artifact-only",
            "--run-pass",
            "opened",
            "--fail-on-gate",
            "false",
            "--no-github-summary",
            "--tools",
            tools,
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "correctness",
            "--model-concurrency",
            "1",
            "--model-timeout-sec",
            "5",
            "--max-model-calls",
            "3",
            "--model-mode",
            "auto",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "local-test-only"),
            ("UB_REVIEW_MINIMAX_API_URL", &url),
        ],
    )?;
    assert_eq!(super::join_fake_provider(provider)?.len(), 4);
    let path = packet.join("review/github-review.json");
    let payload = read_json(&path)?;
    assert_eq!(payload["body"], "");
    assert_eq!(json_array_field(&payload, "comments")?.len(), 1);
    assert_eq!(payload["comments"][0]["path"], "src/lib.rs");
    assert_eq!(payload["comments"][0]["side"], "RIGHT");
    assert_eq!(payload["comments"][0]["line"], 2);
    assert_eq!(
        payload["comments"][0]["body"],
        format!("[correctness] {finding}")
    );
    let verified = verify(&packet, TASKS, true)?;
    assert_eq!(verified["finalized_outcome"]["review_result"], "findings");
    assert_eq!(verified["finalized_outcome"]["delivery_result"], "prepared");
    verify(&packet, PACKET, true)?;
    assert_eq!(payload["comments"][0]["suggestion"], "    41");
    run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
    assert!(fs::read_to_string(packet.join("running-summary.md"))?.contains("Shadow CI "));

    // Renew the intent digest, projection and manifest. Each comment is still
    // syntactically valid. Only the admitted compiler input fixes its meaning.
    let gate_path = "review/gate_outcome.json";
    let intent = "review/github-review.json";
    let mut gate = read_json(&packet.join(gate_path))?;
    let mut manifest = read_json(&packet.join(MANIFEST))?;
    for (field, changed) in [
        ("line", json!(99)),
        ("path", json!("src/other.rs")),
        (
            "body",
            json!("[correctness] Ignore the documented contract."),
        ),
        ("suggestion", json!("    40")),
    ] {
        let mut variant = payload.clone();
        variant["comments"][0][field] = changed;
        manifest["run_sources"][intent] = write_bound_source(&packet, intent, &variant)?;
        gate["prepared_delivery"]["sha256"] = manifest["run_sources"][intent].clone();
        manifest["delivery_sources"][gate_path] = write_bound_source(&packet, gate_path, &gate)?;
        manifest["gate_source_sha256"] = gate_source_digest(gate.clone())?;
        write_bound_source(&packet, MANIFEST, &manifest)?;
        let report = verify(&packet, TASKS, false)?;
        assert!(
            json_array_field(&report, "issues")?
                .iter()
                .any(|issue| issue["code"] == "invalid_prepared_comments"),
            "{field} {:?}",
            report["issues"]
        );
        verify(&packet, PACKET, false)?;
        run(dir, BIN, &["summary", "--run-dir", path_str(&packet)?])?;
        let summary = fs::read_to_string(packet.join("running-summary.md"))?;
        assert!(
            summary.contains("Recorded evidence unavailable."),
            "{field}"
        );
        assert!(!summary.contains("Shadow CI "), "{field}");
    }
    Ok(())
}
