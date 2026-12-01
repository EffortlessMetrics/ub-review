//! The real CLI must distinguish configured, disabled lanes from lost evidence.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[path = "common/cli_run.rs"]
mod common;

fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

enum Obligation {
    None,
    Sensor,
    UnsupportedProof,
    FailedProof,
    DeterministicFailure,
}

fn run_model_packet(root: &Path, obligation: Obligation, model_mode: &str) -> Result<PathBuf> {
    let repo = root.join("repo");
    fs::create_dir_all(&repo)?;
    common::init_minimal_repo(&repo)?;
    let mut config = String::from(
        r#"profile = "gh-runner"
[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
[[lanes]]
id = "configured-first"
role = "First configured review lane"
focus = "Check source changes"
[[lanes]]
id = "provider-preflight"
role = "Second configured review lane"
focus = "Check test evidence"
"#,
    );
    // No installed tools or Cargo subprocesses are needed for this obligation.
    for tool in [
        "tokmd",
        "cargo-allow",
        "ast-grep",
        "ripr",
        "unsafe-review",
        "semgrep",
        "actionlint",
        "zizmor",
        "gitleaks",
        "cargo-fmt",
        "cargo-check",
        "cargo-test",
        "cargo-clippy",
        "cargo-doc",
        "artifact-verifier",
        "coverage",
        "osv-scanner",
        "cargo-audit",
        "cargo-deny",
        "shellcheck",
        "cppcheck",
        "test",
        "build",
        "miri",
        "cargo-mutants",
    ] {
        config.push_str(&format!(
            "\n[tools.{tool}]\nenabled = false\nrequired = {}\n",
            matches!(obligation, Obligation::Sensor) && tool == "tokmd"
        ));
    }
    if matches!(obligation, Obligation::FailedProof) {
        config.push_str(
            r#"
[[proof.required]]
id = "required-change-check"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo check --workspace --locked"
cost = "focused-build"
required = true
enabled = true
[profiles.gh-runner.limits]
builds = 1
"#,
        );
    }
    if matches!(obligation, Obligation::UnsupportedProof) {
        config.push_str(
            r#"
[[proof.required]]
id = "required-unavailable-proof"
languages = ["rust"]
diff_classes = ["all"]
command = "unsupported-proof-command"
cost = "focused-test"
reason = "Required proof remains owed when model review is disabled"
required = true
enabled = true
"#,
        );
    }
    if matches!(obligation, Obligation::DeterministicFailure) {
        config.push_str(
            r#"
[tools.changed-source-policy]
id = "changed-source-policy"
command = "changed-source-policy"
class = "static"
default = "always"
enabled = true
required = true
timeout_sec = 10
[profiles.gh-runner.guards]
min_free_mem_mb = 0
min_free_disk_mb = 0
max_load_1m = 1000000.0
"#,
        );
    }
    let config_path = root.join("config.toml");
    fs::write(&config_path, config)?;
    let fake_bin = root.join("fake-bin");
    fs::create_dir_all(&fake_bin)?;
    let curl = fake_bin.join("curl");
    fs::write(
        &curl,
        "#!/bin/sh\nprintf called > \"$MODEL_OFF_CURL_MARKER\"\nexit 99\n",
    )?;
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755))?;
    let source_policy = fake_bin.join("changed-source-policy");
    fs::write(
        &source_policy,
        "#!/bin/sh\nexec git diff --exit-code HEAD~1 HEAD -- src/lib.rs\n",
    )?;
    fs::set_permissions(&source_policy, fs::Permissions::from_mode(0o755))?;
    if matches!(obligation, Obligation::FailedProof) {
        // Stand in for the configured Cargo check with a deterministic nonzero result.
        let cargo = fake_bin.join("cargo");
        fs::write(
            &cargo,
            "#!/bin/sh\nexec git diff --exit-code HEAD~1 HEAD -- src/lib.rs\n",
        )?;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))?;
    }
    let marker = root.join("provider-called");
    let search_path = std::env::join_paths(std::iter::once(fake_bin).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let out = root.join("packet");
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ub-review"));
    command.env_clear();
    // Off must suppress even a configured transport. Auto has no credentials.
    if model_mode == "off" {
        command.env("UB_REVIEW_MINIMAX_API_KEY", "synthetic-never-send");
        command.env("UB_REVIEW_OPENCODE_API_KEY", "synthetic-never-send");
    }
    let output = command
        .current_dir(root)
        .env("HOME", root)
        .args([
            "run",
            "--config",
            common::path_str(&config_path)?,
            "--root",
            common::path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            common::path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--model-mode",
            model_mode,
            "--lanes",
            "configured-first,provider-preflight",
            "--posting",
            "artifact-only",
            "--fail-on-gate",
            "false",
            "--no-github-summary",
        ])
        .env("PATH", search_path)
        .env("MODEL_OFF_CURL_MARKER", &marker)
        .output()?;
    ensure!(
        output.status.success(),
        "model CLI failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(!marker.exists(), "invoked provider transport");
    let metrics = read_json(&out.join("review/metrics.json"))?;
    for pointer in [
        "/models/provider_preflight_calls_attempted",
        "/models/model_lane_calls_attempted",
        "/follow_up_results/calls_attempted",
    ] {
        assert_eq!(metrics.pointer(pointer), Some(&json!(0)), "{pointer}");
    }
    let verifier =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify-bun-review-artifacts.py");
    common::run(
        root,
        "python3",
        &[
            common::path_str(&verifier)?,
            common::path_str(&out)?,
            "--expected-repo-kind",
            "rust",
            "--expected-review-profile",
            "bun-ub-v0",
        ],
    )?;
    Ok(out)
}

struct Packet {
    _temp: tempfile::TempDir,
    out: PathBuf,
    gate: Value,
}

impl Packet {
    fn run(mode: &str, obligation: Obligation) -> Result<Self> {
        let _guard = common::cli_subprocess_test_lock()?;
        let temp = tempfile::tempdir()?;
        let out = run_model_packet(temp.path(), obligation, mode)?;
        let gate = read_json(&out.join("review/gate_outcome.json"))?;
        let review = read_json(&out.join("review/review.json"))?;
        let terminal = read_json(&out.join("review/terminal_state.json"))?;
        assert_eq!(terminal["model_mode"], mode);
        assert_eq!(terminal["usable_model_lanes"], 0);
        assert_eq!(review["terminal_state"], terminal);
        let lanes = review["model_lanes"].as_array().context("lane receipts")?;
        assert_eq!(terminal["model_lanes"], lanes.len());
        assert_eq!(gate["model_coverage"]["lanes_total"], lanes.len());
        assert_eq!(gate["model_coverage"]["lanes_usable"], 0);
        assert_eq!(gate["model_coverage"]["budget_exhausted"], false);
        let summary = fs::read_to_string(out.join("running-summary.md"))?;
        let missing = summary
            .split("## Missing or failed model evidence\n")
            .nth(1)
            .context("missing evidence section")?
            .split("\n## ")
            .next()
            .context("section content")?;
        for id in ["configured-first", "provider-preflight"] {
            ensure!(lanes.iter().any(|lane| lane["lane"] == id));
            ensure!(summary.contains(&format!("| `{id}` |")));
        }
        let issues = review["missing_or_failed_model_evidence"]
            .as_array()
            .context("model issues")?;
        let reasons = gate["not_proven_reasons"]
            .as_array()
            .context("unproven reasons")?;
        if mode == "off" {
            assert_eq!(lanes.len(), 2);
            ensure!(lanes.iter().all(|r| r["status"] == "skipped"));
            ensure!(issues.is_empty(), "{issues:?}");
            ensure!(
                missing.contains("Model review was disabled and was not performed."),
                "{missing}"
            );
            ensure!(
                !missing.contains("configured-first") && !missing.contains("provider-preflight")
            );
            ensure!(summary.contains("Model review: disabled (not performed)"));
            let body = fs::read_to_string(out.join("review/review.md"))?;
            ensure!(
                body.contains("Model review was disabled and was not performed."),
                "{body}"
            );
            ensure!(
                !body.contains("after bounded review")
                    && !body.contains("survived the bounded lane run")
            );
            ensure!(!out.join("review/github-review.json").exists());
            assert_eq!(gate["model_coverage"]["disposition"], "disabled");
            let model_reasons: Vec<_> = reasons
                .iter()
                .filter_map(Value::as_str)
                .filter(|reason| reason.starts_with("model-coverage:"))
                .collect();
            assert_eq!(
                model_reasons,
                ["model-coverage: model review was disabled and was not performed"]
            );
        } else {
            assert_eq!(gate["model_coverage"]["disposition"], "unavailable");
            ensure!(!issues.is_empty());
            ensure!(
                missing.matches("Provider preflight `minimax`").count() == 1,
                "{missing}"
            );
            ensure!(
                missing.matches("Lane `provider-preflight`").count() == 1,
                "{missing}"
            );
            ensure!(
                missing.contains("missing_key") && missing.contains("preflight_failed"),
                "{missing}"
            );
            ensure!(reasons.iter().any(|r| {
                r.as_str()
                    .is_some_and(|s| s.starts_with("model-coverage: 0 of "))
            }));
        }
        Ok(Self {
            _temp: temp,
            out,
            gate,
        })
    }

    fn check_gate(
        &self,
        conclusion: &str,
        analysis: &str,
        result: &str,
        blocker: Option<(&str, &str)>,
    ) -> Result<()> {
        assert_eq!(self.gate["conclusion"], conclusion);
        assert_eq!(self.gate["analysis_result"], analysis);
        assert_eq!(self.gate["gate_result"], result);
        let gate_file = self.out.join("review/gate_outcome.json");
        let output = common::isolated_command(env!("CARGO_BIN_EXE_ub-review"), &self.out)
            .args([
                "gate-check",
                "--gate-outcome",
                common::path_str(&gate_file)?,
                "--fail-on-gate",
                "true",
                "--mode",
                "intelligent-ci",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(i32::from(blocker.is_some())));
        if let Some((kind, id)) = blocker {
            ensure!(String::from_utf8_lossy(&output.stdout).contains(id));
            ensure!(
                self.gate["reasons"]
                    .as_array()
                    .context("gate reasons")?
                    .iter()
                    .any(|r| r["kind"] == kind && r["id"] == id)
            );
        }
        Ok(())
    }
}

#[test]
fn off_with_configured_lanes() -> Result<()> {
    let packet = Packet::run("off", Obligation::None)?;
    packet.check_gate("pass", "not_proven", "not_proven", None)?;
    // The full verifier must reject a contradictory disposition on these same bytes.
    let mut changed = packet.gate;
    changed["model_coverage"]["disposition"] = json!("unavailable");
    reject_gate(&packet.out, &changed, "model_coverage.disposition")
}

fn reject_gate(out: &Path, changed: &Value, expected: &str) -> Result<()> {
    fs::write(
        out.join("review/gate_outcome.json"),
        serde_json::to_vec(changed)?,
    )?;
    let verifier =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify-bun-review-artifacts.py");
    let error = common::run_expect_failure(
        out,
        "python3",
        &[
            common::path_str(&verifier)?,
            common::path_str(out)?,
            "--expected-repo-kind",
            "rust",
            "--expected-review-profile",
            "bun-ub-v0",
        ],
    )?;
    ensure!(error.contains(expected), "{error}");
    Ok(())
}

#[test]
fn verifier_checks_legacy_coverage_against_terminal_counts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let out = run_model_packet(temp.path(), Obligation::None, "off")?;
    let mut gate = read_json(&out.join("review/gate_outcome.json"))?;
    gate["model_coverage"]
        .as_object_mut()
        .context("model coverage")?
        .remove("disposition");
    gate["model_coverage"]["lanes_total"] = json!(3);
    reject_gate(&out, &gate, "terminal lane counts")
}

#[test]
fn verifier_checks_off_explanation_even_with_a_required_gap() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let out = run_model_packet(temp.path(), Obligation::Sensor, "off")?;
    let mut gate = read_json(&out.join("review/gate_outcome.json"))?;
    let reasons = gate["not_proven_reasons"]
        .as_array_mut()
        .context("not-proven reasons")?;
    let reason = reasons
        .iter_mut()
        .find(|r| r.as_str().is_some_and(|s| s.starts_with("model-coverage:")))
        .context("model coverage explanation")?;
    *reason = json!("model-coverage: 0 of 2 model lanes produced usable output");
    reject_gate(&out, &gate, "model-coverage: reason")
}

#[test]
fn auto_without_keys() -> Result<()> {
    Packet::run("auto", Obligation::None)?.check_gate("pass", "not_proven", "not_proven", None)
}

#[test]
fn off_with_missing_required_tokmd() -> Result<()> {
    let packet = Packet::run("off", Obligation::Sensor)?;
    assert_eq!(packet.gate["sensor_coverage"]["required_total"], 1);
    assert_eq!(packet.gate["sensor_coverage"]["required_completed"], 0);
    packet.check_gate(
        "inconclusive",
        "not_proven",
        "not_proven",
        Some(("required-sensor", "tokmd")),
    )
}

#[test]
fn off_with_demonstrated_required_failure() -> Result<()> {
    let packet = Packet::run("off", Obligation::DeterministicFailure)?;
    let receipt = read_json(
        &packet
            .out
            .join("sensors/changed-source-policy/ub-review-sensor-status.json"),
    )?;
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["exit_code"], 1);
    packet.check_gate(
        "fail",
        "findings",
        "not_proven",
        Some(("sensor-finding", "changed-source-policy")),
    )
}

#[test]
fn off_with_unsupported_required_proof() -> Result<()> {
    let packet = Packet::run("off", Obligation::UnsupportedProof)?;
    assert_eq!(
        packet.gate["required_proof"],
        json!({"matched": 1, "passed": 0, "failed": 0, "skipped": 1})
    );
    ensure!(
        packet.gate["not_proven_reasons"]
            .as_array()
            .context("unproven reasons")?
            .iter()
            .any(|r| r.as_str()
                == Some(
                    "required-proof: 1 of 1 required proof requests produced no passing receipt"
                ))
    );
    packet.check_gate("pass", "not_proven", "not_proven", None)
}

#[test]
fn off_with_failed_required_proof() -> Result<()> {
    let packet = Packet::run("off", Obligation::FailedProof)?;
    assert_eq!(
        packet.gate["required_proof"],
        json!({"matched": 1, "passed": 0, "failed": 1, "skipped": 0})
    );
    let receipts = read_json(&packet.out.join("review/proof_receipts.json"))?;
    ensure!(
        receipts
            .as_array()
            .context("proof receipts")?
            .iter()
            .any(|r| r["result"] == "head_failed"
                && r["commands"][0]["side"] == "head"
                && r["commands"][0]["exit_code"] == 1)
    );
    packet.check_gate(
        "fail",
        "findings",
        "finding",
        Some(("required-proof", "required-change-check")),
    )
}
