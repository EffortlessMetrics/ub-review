//! The preview, persisted plan, lane packets, and model dispatch share a roster.

use super::common::{cli_subprocess_test_lock, init_minimal_repo, run, write_file};
use super::config_admission_command;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn command(root: &Path, mode: &str, out: &Path) -> Command {
    let mut cmd = config_admission_command(root);
    cmd.args([
        mode,
        "--base",
        "HEAD~1",
        "--head",
        "HEAD",
        "--config",
        ".ub-review.toml",
        "--out",
    ])
    .arg(out);
    if mode == "run" {
        cmd.args(["--model-mode", "off", "--dry-run", "--no-github-summary"]);
    }
    cmd
}

fn assert_roster(root: &Path, mode: &str, flags: &[&str], expected: &[&str]) -> Result<Value> {
    let out = tempfile::tempdir()?;
    let mut cmd = command(root, mode, out.path());
    if mode == "plan" {
        cmd.arg("--write");
    }
    let result = cmd.args(flags).output()?;
    ensure!(result.status.success(), "{cmd:?}: {result:?}");
    let stdout = String::from_utf8(result.stdout)?;
    let printed = stdout
        .split_once("Lanes:\n")
        .context("no lane list")?
        .1
        .lines()
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.split_whitespace().next())
        .collect::<Vec<_>>();
    assert_eq!(printed, expected, "{mode} {flags:?}");
    let read = |file: &str| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(out.path().join(file))?)?)
    };
    let plan = read("plan.json")?;
    let resolved = read("resolved-plan.json")?;
    assert_eq!(plan["lanes"], resolved["lanes"]);
    assert_eq!(
        plan["lanes"]
            .as_array()
            .context("planned lanes")?
            .iter()
            .map(|lane| lane["id"].as_str())
            .collect::<Option<Vec<_>>>()
            .context("lane IDs")?,
        expected
    );
    assert_eq!(
        resolved["selectors"]["effective_model_lanes"],
        json!(expected)
    );
    if mode == "run" {
        let review = read("review/review.json")?;
        let assigned = review["model_lanes"].as_array().context("assigned lanes")?;
        assert_eq!(
            assigned
                .iter()
                .map(|m| m["lane"].as_str())
                .collect::<Option<Vec<_>>>()
                .context("assigned lane IDs")?,
            expected,
        );
        for lane in assigned {
            assert_eq!(lane["status"], "skipped");
        }
        let mut packets = fs::read_dir(out.path().join("lanes"))?
            .map(|entry| entry.map(|file| file.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        packets.sort();
        let mut wanted: Vec<_> = expected
            .iter()
            .map(|id| std::ffi::OsString::from(format!("{id}.md")))
            .collect();
        wanted.sort();
        assert_eq!(packets, wanted);
        let metrics = read("review/metrics.json")?;
        assert_eq!(metrics["lane_packets"], expected.len());
    } else {
        assert!(!out.path().join("lanes").exists());
    }
    Ok(plan)
}

#[test]
fn preview_and_run_merge_repo_lanes_then_select_in_roster_order() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let root = tempfile::tempdir()?;
    init_minimal_repo(root.path())?;
    write_file(
        &root.path().join(".ub-review.toml"),
        r#"
        [[lanes]]
        id = "correctness"
        role = "Owner review"
        focus = "Check behavior"
        model = "custom:owner"
        [[lanes]]
        id = "local"
        focus = "Verify invariants"
        [[lanes]]
        id = "docs"
        focus = "Readme"
        diff_classes = ["docs-only"]
    "#,
    )?;
    for mode in ["plan", "run"] {
        let plan = assert_roster(
            root.path(),
            mode,
            &[
                "--lanes",
                "local, correctness,source-route,local",
                "--except-lanes",
                "source-route",
            ],
            &["correctness", "local"],
        )?;
        assert_eq!(plan["lanes"][0]["model"], "custom:owner");
        assert_eq!(
            plan["repo_lanes"].as_array().context("repo lanes")?.len(),
            2
        );
        assert_roster(
            root.path(),
            mode,
            &["--lanes", "local", "--except-lanes", "local"],
            &[],
        )?;
    }
    Ok(())
}

#[test]
fn native_preview_uses_the_standard_width_and_run_honors_disabled_defaults() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let root = tempfile::tempdir()?;
    let repo = root.path();
    init_minimal_repo(repo)?;
    write_file(&repo.join("src/ffi.rs"), "pub fn call() {}\n")?;
    run(repo, "git", &["add", "src/ffi.rs"])?;
    run(repo, "git", &["commit", "-m", "native seam"])?;
    let config = repo.join(".ub-review.toml");
    write_file(&config, "")?;
    let native = [
        "ub-memory-lifetime",
        "ub-active-view",
        "ub-worker-handoff",
        "tests-red-green",
        "tests-oracle",
        "source-route",
        "sibling-paths",
        "architecture",
        "security",
        "opposition",
    ];
    for mode in ["plan", "run"] {
        assert_roster(repo, mode, &[], &native)?;
    }
    write_file(
        &config,
        r#"
        [review]
        enable_default_lanes = false
        [[lanes]]
        id = "only"
        focus = "Check this repository"
    "#,
    )?;
    assert_roster(repo, "plan", &[], &["only"])?;
    for width in ["6", "10", "20"] {
        assert_roster(
            repo,
            "run",
            &[
                "--lane-width",
                width,
                "--provider-policy",
                "opencode-go-wide",
            ],
            &["only"],
        )?;
    }
    Ok(())
}

#[test]
fn unknown_or_disabled_lanes_fail_before_printing_or_writing() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let root = tempfile::tempdir()?;
    let repo = root.path();
    init_minimal_repo(repo)?;
    write_file(
        &repo.join(".ub-review.toml"),
        "[review]\nenable_default_lanes = false\n",
    )?;
    for mode in ["plan", "run"] {
        assert_roster(repo, mode, &[], &[])?;
        for (flag, id) in [("--lanes", "correctness"), ("--except-lanes", "unknown")] {
            let out = repo.join("must-not-exist");
            let mut cmd = command(repo, mode, &out);
            if mode == "plan" {
                cmd.arg("--write");
            }
            let result = cmd.args([flag, id]).output()?;
            let stderr = String::from_utf8(result.stderr)?;
            assert!(!result.status.success(), "{cmd:?}");
            assert!(result.stdout.is_empty());
            assert!(
                stderr.contains(&format!("unknown lane selector(s): {id}")),
                "{stderr}"
            );
            assert!(!out.exists());
        }
    }
    let plain = command(repo, "plan", &repo.join("unwritten"))
        .args(["--lanes", "unknown"])
        .output()?;
    assert!(!plain.status.success());
    assert!(plain.stdout.is_empty());
    assert!(String::from_utf8(plain.stderr)?.contains("unknown lane selector(s): unknown"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn static_preview_writes_to_the_exact_native_output_path() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let _guard = cli_subprocess_test_lock()?;
    let root = tempfile::tempdir()?;
    let repo = root.path();
    init_minimal_repo(repo)?;
    write_file(&repo.join(".ub-review.toml"), "")?;
    let out = repo.join(std::ffi::OsStr::from_bytes(b"report-\xff"));
    let result = command(repo, "plan", &out)
        .args(["--lanes", "correctness", "--write"])
        .output()?;
    ensure!(result.status.success(), "{result:?}");
    let resolved: Value = serde_json::from_slice(&fs::read(out.join("resolved-plan.json"))?)?;
    assert_eq!(
        resolved["selectors"]["effective_model_lanes"],
        json!(["correctness"])
    );
    assert!(out.join("plan.json").is_file());
    assert!(!repo.join("report-\u{fffd}").exists());
    Ok(())
}

#[test]
fn reused_output_contains_only_current_packets_and_preserves_other_files() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let root = tempfile::tempdir()?;
    let repo = root.path();
    init_minimal_repo(repo)?;
    write_file(
        &repo.join(".ub-review.toml"),
        "[[lanes]]\nid='team.review'\nfocus='Check the contract'\n",
    )?;
    let out = tempfile::tempdir()?;
    let packets = out.path().join("lanes");
    let check = |selected: &str, count: usize| -> Result<()> {
        let result = command(repo, "run", out.path())
            .args(["--lanes", selected])
            .output()?;
        ensure!(result.status.success(), "{result:?}");
        let metrics: Value =
            serde_json::from_slice(&fs::read(out.path().join("review/metrics.json"))?)?;
        assert_eq!(metrics["lane_packets"], count);
        Ok(())
    };
    check("team.review,correctness", 2)?;
    assert!(packets.join("team~2Ereview.md").is_file());
    fs::write(packets.join("local.txt"), "preserve me")?;
    check("source-route", 1)?;
    assert!(!packets.join("correctness.md").exists());
    assert!(!packets.join("team~2Ereview.md").exists());
    assert!(packets.join("source-route.md").is_file());
    assert_eq!(
        fs::read_to_string(packets.join("local.txt"))?,
        "preserve me"
    );

    let resolved = out.path().join("resolved-plan.json");
    let original = fs::read(&resolved)?;
    let events = out.path().join("events.ndjson");
    let prior_events = fs::read(&events)?;
    let prior = fs::read_to_string(packets.join("source-route.md"))?;
    let edited = prior.replacen("## Focus", "## Notes", 1);
    assert_ne!(prior, edited);
    fs::write(packets.join("source-route.md"), &edited)?;
    let result = command(repo, "run", out.path())
        .args(["--lanes", "correctness"])
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("source-route.md"));
    assert_eq!(fs::read_to_string(packets.join("source-route.md"))?, edited);
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read(&resolved)?, original);
    assert_eq!(fs::read(&events)?, prior_events);
    assert!(!packets.join("correctness.md").exists());
    fs::write(packets.join("source-route.md"), prior)?;
    let empty = command(repo, "run", out.path())
        .args(["--lanes", "source-route", "--except-lanes", "source-route"])
        .output()?;
    ensure!(empty.status.success(), "{empty:?}");
    assert!(!packets.join("source-route.md").exists());
    assert_eq!(
        fs::read_to_string(packets.join("local.txt"))?,
        "preserve me"
    );
    let metrics: Value =
        serde_json::from_slice(&fs::read(out.path().join("review/metrics.json"))?)?;
    assert_eq!(metrics["lane_packets"], 0);
    Ok(())
}
