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

const VERIFY_PACKET: &[&str] = &[
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/verify-bun-review-artifacts.py"
    ),
    ".",
    "--expected-repo-kind",
    "rust",
    "--expected-review-profile",
    "bun-ub-v0",
];

fn run_model_packet(root: &Path, out: &Path, obligation: Obligation, mode: &str) -> Result<Value> {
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
    let mut scripts = vec![(
        "curl",
        "#!/bin/sh\nprintf called > \"$MODEL_OFF_CURL_MARKER\"\nexit 99\n",
    )];
    // The changed source gives a deterministic exit code of 1 for either witness.
    let failure = "#!/bin/sh\nexec git diff --exit-code HEAD~1 HEAD -- src/lib.rs\n";
    if matches!(obligation, Obligation::DeterministicFailure) {
        scripts.push(("changed-source-policy", failure));
    }
    if matches!(obligation, Obligation::FailedProof) {
        scripts.push(("cargo", failure));
    }
    for (name, script) in scripts {
        let path = fake_bin.join(name);
        fs::write(&path, script)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    let marker = root.join("provider-called");
    let system_path = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(fake_bin).chain(std::env::split_paths(&system_path));
    let search_path = std::env::join_paths(paths)?;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ub-review"));
    command.env_clear();
    // Off must suppress even a configured transport. Auto has no credentials.
    if mode == "off" {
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
            common::path_str(out)?,
            "--mode",
            "intelligent-ci",
            "--model-mode",
            mode,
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
    common::run(out, "python3", VERIFY_PACKET)?;
    read_json(&out.join("review/gate_outcome.json"))
}

struct Packet {
    out: PathBuf,
    gate: Value,
}

fn with_packet(mode: &str, obligation: Obligation, check: fn(Packet) -> Result<()>) -> Result<()> {
    // No concurrent child may inherit a writable executable descriptor.
    // Hold the fixture lock through gate-check and verifier launches.
    let _guard = common::cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let out = temp.path().join("packet");
    let gate = run_model_packet(temp.path(), &out, obligation, mode)?;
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
    let lane_ids = lanes
        .iter()
        .filter_map(|lane| lane["lane"].as_str())
        .collect::<Vec<_>>();
    for id in ["configured-first", "provider-preflight"] {
        assert!(lane_ids.contains(&id), "{lane_ids:?}");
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
        for lane in lanes {
            assert_eq!(lane["status"], "skipped");
            assert_eq!(lane["reason"], "model-mode off");
        }
        ensure!(issues.is_empty(), "{issues:?}");
        ensure!(
            missing.contains("Model review was disabled and was not performed."),
            "{missing}"
        );
        ensure!(!missing.contains("configured-first") && !missing.contains("provider-preflight"));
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
        assert_eq!(
            missing.matches("Provider preflight `minimax`").count(),
            1,
            "{missing}"
        );
        assert_eq!(
            missing.matches("Lane `provider-preflight`").count(),
            1,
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
    check(Packet { out, gate })
}

impl Packet {
    fn check_gate(
        &self,
        conclusion: &str,
        analysis: &str,
        result: &str,
        blocker: Option<(&str, &str)>,
    ) -> Result<i32> {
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
        output
            .status
            .code()
            .context("gate-check must exit normally")
    }
}

#[test]
fn off_with_configured_lanes() -> Result<()> {
    with_packet("off", Obligation::None, |packet| {
        assert_eq!(
            packet.check_gate("pass", "not_proven", "not_proven", None)?,
            0
        );
        // The full verifier must reject a contradictory disposition on these same bytes.
        let mut gate = packet.gate;
        gate["model_coverage"]["disposition"] = json!("unavailable");
        let error = reject_gate(&packet.out, &gate)?;
        assert!(error.contains("model_coverage.disposition"), "{error}");
        Ok(())
    })
}

fn reject_gate(out: &Path, changed: &Value) -> Result<String> {
    fs::write(
        out.join("review/gate_outcome.json"),
        serde_json::to_vec(changed)?,
    )?;
    common::run_expect_failure(out, "python3", VERIFY_PACKET)
}

#[test]
fn verifier_checks_legacy_coverage_against_terminal_counts() -> Result<()> {
    with_packet("off", Obligation::None, |packet| {
        let mut gate = packet.gate;
        gate["model_coverage"]
            .as_object_mut()
            .context("model coverage")?
            .remove("disposition");
        gate["model_coverage"]["lanes_total"] = json!(3);
        let error = reject_gate(&packet.out, &gate)?;
        assert!(error.contains("terminal lane counts"), "{error}");
        Ok(())
    })
}

#[test]
fn verifier_checks_off_explanation_even_with_a_required_gap() -> Result<()> {
    with_packet("off", Obligation::Sensor, |packet| {
        let mut gate = packet.gate;
        let reasons = gate["not_proven_reasons"]
            .as_array_mut()
            .context("not-proven reasons")?;
        let reason = reasons
            .iter_mut()
            .find(|r| r.as_str().is_some_and(|s| s.starts_with("model-coverage:")))
            .context("model coverage explanation")?;
        *reason = json!("model-coverage: 0 of 2 model lanes produced usable output");
        let error = reject_gate(&packet.out, &gate)?;
        assert!(error.contains("model-coverage: reason"), "{error}");
        Ok(())
    })
}

#[test]
fn auto_without_keys() -> Result<()> {
    with_packet("auto", Obligation::None, |packet| {
        let body = fs::read_to_string(packet.out.join("review/review.md"))?;
        ensure!(
            body.contains("No usable model lane output was available."),
            "{body}"
        );
        for claim in [
            "after bounded review",
            "No blocking finding after checking",
            "survived the bounded lane run",
        ] {
            ensure!(!body.contains(claim), "{claim}");
        }
        ensure!(body.contains("missing_key") && body.contains("preflight_failed"));
        assert_eq!(
            packet.check_gate("pass", "not_proven", "not_proven", None)?,
            0
        );
        Ok(())
    })
}

#[test]
fn off_with_missing_required_tokmd() -> Result<()> {
    with_packet("off", Obligation::Sensor, |packet| {
        assert_eq!(packet.gate["sensor_coverage"]["required_total"], 1);
        assert_eq!(packet.gate["sensor_coverage"]["required_completed"], 0);
        let exit = packet.check_gate(
            "inconclusive",
            "not_proven",
            "not_proven",
            Some(("required-sensor", "tokmd")),
        )?;
        assert_eq!(exit, 1);
        Ok(())
    })
}

#[test]
fn off_with_demonstrated_required_failure() -> Result<()> {
    with_packet("off", Obligation::DeterministicFailure, |packet| {
        let receipt = read_json(
            &packet
                .out
                .join("sensors/changed-source-policy/ub-review-sensor-status.json"),
        )?;
        assert_eq!(receipt["status"], "failed");
        assert_eq!(receipt["exit_code"], 1);
        let exit = packet.check_gate(
            "fail",
            "findings",
            "not_proven",
            Some(("sensor-finding", "changed-source-policy")),
        )?;
        assert_eq!(exit, 1);
        Ok(())
    })
}

#[test]
fn off_with_unsupported_required_proof() -> Result<()> {
    with_packet("off", Obligation::UnsupportedProof, |packet| {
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
        assert_eq!(
            packet.check_gate("pass", "not_proven", "not_proven", None)?,
            0
        );
        Ok(())
    })
}

#[test]
fn off_with_failed_required_proof() -> Result<()> {
    with_packet("off", Obligation::FailedProof, |packet| {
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
        let exit = packet.check_gate(
            "fail",
            "findings",
            "finding",
            Some(("required-proof", "required-change-check")),
        )?;
        assert_eq!(exit, 1);
        Ok(())
    })
}
