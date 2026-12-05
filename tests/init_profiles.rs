//! Executable init-profile contracts for issue #1556.

use std::fs;

use anyhow::{Context, Result};

#[path = "common/cli_run.rs"]
mod common;
use common::*;

#[test]
fn init_custom_profile_refuses_before_creating_or_overwriting_outputs() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    for no_guide in [false, true] {
        for force in [false, true] {
            for existing in [false, true] {
                let temp = tempfile::tempdir()?;
                let config = temp.path().join("custom.toml");
                let guide = temp.path().join("custom-guide.md");
                if existing {
                    write_file(&config, "config sentinel\n")?;
                    write_file(&guide, "guide sentinel\n")?;
                }
                let mut args = vec![
                    "init",
                    "--profile",
                    "custom",
                    "--path",
                    path_str(&config)?,
                    "--guide-out",
                    path_str(&guide)?,
                ];
                if no_guide {
                    args.push("--no-guide");
                }
                if force {
                    args.push("--force");
                }
                let diagnostic = run_expect_failure(temp.path(), bin, &args)?;
                assert_eq!(
                    diagnostic,
                    "\nError: `init --profile custom` cannot generate a valid starter without a \
                     [profiles.custom] definition; use a built-in --profile value or author the \
                     config manually with [profiles.custom] before running `ub-review doctor`\n",
                    "custom init must return the specific recovery diagnostic without reporting writes"
                );
                if existing {
                    anyhow::ensure!(fs::read(&config)? == b"config sentinel\n");
                    anyhow::ensure!(fs::read(&guide)? == b"guide sentinel\n");
                } else {
                    anyhow::ensure!(!config.exists(), "rejected init created its config");
                    anyhow::ensure!(!guide.exists(), "rejected init created its guide");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn init_builtin_profiles_and_config_owned_custom_remain_usable() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    for profile in [
        "gh-runner",
        "gh-runner-standard",
        "gh-runner-full",
        "cx23",
        "cx33",
        "cx43",
        "auto",
    ] {
        let config = temp.path().join(format!("{profile}.toml"));
        run(
            &repo,
            bin,
            &[
                "init",
                "--profile",
                profile,
                "--path",
                path_str(&config)?,
                "--no-guide",
            ],
        )?;
        let text = fs::read_to_string(&config)?;
        let parsed: toml::Value = toml::from_str(&text)?;
        anyhow::ensure!(parsed.get("profile").and_then(toml::Value::as_str) == Some(profile));
        run(
            &repo,
            bin,
            &[
                "plan",
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD^",
                "--head",
                "HEAD",
                "--config",
                path_str(&config)?,
            ],
        )?;
    }

    let built_in = fs::read_to_string(temp.path().join("gh-runner.toml"))?;
    let mut custom: toml::Value = toml::from_str(&built_in)?;
    let table = custom.as_table_mut().context("starter is not a table")?;
    table.insert(
        "profile".to_owned(),
        toml::Value::String("custom".to_owned()),
    );
    let profiles = table
        .get_mut("profiles")
        .and_then(toml::Value::as_table_mut)
        .context("starter has no profile definitions")?;
    let mut definition = profiles
        .get("gh-runner")
        .cloned()
        .context("starter has no gh-runner definition")?;
    let definition_table = definition
        .as_table_mut()
        .context("profile definition is not a table")?;
    // The table key selects the profile even when the embedded name is omitted.
    definition_table.remove("name");
    let limits = definition_table
        .get_mut("limits")
        .and_then(toml::Value::as_table_mut)
        .context("profile definition has no limits")?;
    limits.insert("llm_in_flight".to_owned(), toml::Value::Integer(1));
    profiles.insert("custom".to_owned(), definition);
    let config = temp.path().join("defined-custom.toml");
    write_file(&config, &toml::to_string_pretty(&custom)?)?;
    let out = temp.path().join("custom-plan");
    let output = isolated_command(bin, &repo)
        .args([
            "plan",
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD^",
            "--head",
            "HEAD",
            "--config",
            path_str(&config)?,
            "--runtime-profile",
            "custom",
            "--write",
            "--out",
            path_str(&out)?,
        ])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "custom plan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.lines().any(|line| line == "Profile: custom"),
        "plan did not select the custom profile: {stdout}"
    );
    let effective: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("effective-config.json"))?)?;
    assert_eq!(effective["profile"], "custom");
    assert!(effective.get("policy_errors").is_none());
    let resolved: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-profile.json"))?)?;
    assert_eq!(resolved["selected_runtime_profile"], "custom");
    assert_eq!(resolved["profile"]["name"], "custom");
    assert_eq!(resolved["profile"]["limits"]["llm_in_flight"], 1);
    Ok(())
}

#[test]
fn plan_preserves_explicit_builtin_sensor_timeout_zero() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    for (name, timeout, expected) in [
        ("profile", "", 720),
        ("zero", "timeout_sec = 0\n", 1),
        ("explicit", "timeout_sec = 123\n", 123),
    ] {
        let config = temp.path().join(format!("{name}.toml"));
        write_file(
            &config,
            &format!("profile = \"gh-runner\"\n[tools.ripr]\ndefault = \"always\"\n{timeout}"),
        )?;
        let out = temp.path().join(name);
        run(
            &repo,
            bin,
            &[
                "plan",
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD^",
                "--head",
                "HEAD",
                "--config",
                path_str(&config)?,
                "--write",
                "--out",
                path_str(&out)?,
            ],
        )?;
        let plan: serde_json::Value = serde_json::from_slice(&fs::read(out.join("plan.json"))?)?;
        let sensors = plan["sensors"].as_array().context("plan sensors missing")?;
        let ripr = sensors
            .iter()
            .find(|sensor| sensor["id"] == "ripr")
            .context("ripr missing")?;
        assert_eq!(ripr["timeout_sec"], expected, "case {name}");
    }
    Ok(())
}

#[test]
fn gh_runner_starter_discovers_the_repository_verifier_and_respects_explicit_policy() -> Result<()>
{
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let config = repo.join(".ub-review.toml");
    run(&repo, bin, &["init", "--profile", "gh-runner"])?;
    let mut starter: toml::Value = toml::from_str(&fs::read_to_string(&config)?)?;
    assert!(starter["tools"].get("artifact-verifier").is_none());
    // Host load and available disk are unrelated to this applicability test.
    let guards = &mut starter["profiles"]["gh-runner"]["guards"];
    guards["max_load_1m"] = toml::Value::Float(f64::from(f32::MAX));
    guards["min_free_mem_mb"] = toml::Value::Integer(0);
    guards["min_free_disk_mb"] = toml::Value::Integer(0);
    let inherited = toml::to_string(&starter)?;
    let out = temp.path().join("plan");
    let check = |selected: bool, should_run: bool| -> Result<()> {
        let mut args = vec![
            "plan",
            "--base",
            "HEAD^",
            "--head",
            "HEAD",
            "--write",
            "--out",
            path_str(&out)?,
        ];
        if selected {
            args.extend(["--tools", "artifact-verifier"]);
        }
        run(&repo, bin, &args)?;
        let plan: serde_json::Value = serde_json::from_slice(&fs::read(out.join("plan.json"))?)?;
        let sensor = plan["sensors"]
            .as_array()
            .context("missing plan sensors")?
            .iter()
            .find(|s| s["id"] == "artifact-verifier")
            .context("missing verifier")?;
        assert_eq!(sensor["run"], should_run, "{sensor}");
        Ok(())
    };
    write_file(&config, &inherited)?;
    check(false, false)?;
    check(true, true)?;

    let script = repo.join("scripts/verify-bun-review-artifacts.py");
    write_file(&script, "# repository verifier\n")?;
    check(false, false)?; // untracked files are outside the reviewed tree
    run(
        &repo,
        "git",
        &["add", "scripts/verify-bun-review-artifacts.py"],
    )?;
    run(&repo, "git", &["commit", "-m", "Add repository verifier"])?;
    check(false, true)?;
    fs::remove_file(script)?;
    check(false, true)?; // tracked but unavailable remains applicable
    run(
        &repo,
        "git",
        &["commit", "-am", "Remove repository verifier"],
    )?;
    check(false, false)?;
    write_file(
        &config,
        &format!("{inherited}\n[tools.artifact-verifier]\nenabled = true\n"),
    )?;
    check(false, true)?;
    write_file(
        &config,
        &format!("{inherited}\n[tools.artifact-verifier]\nenabled = false\n"),
    )?;
    check(true, false)?;
    Ok(())
}

#[test]
fn linked_verifier_directory_is_reported_as_missing_evidence() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    write_file(
        &repo.join("tools/verify-bun-review-artifacts.py"),
        "# verifier\n",
    )?;
    // Build an actual Git symlink entry without depending on whether the
    // host can materialize a symlink. Only the committed tree owns discovery.
    write_file(&repo.join("link-target"), "tools")?;
    let object = isolated_command("git", &repo)
        .args(["hash-object", "-w", "link-target"])
        .output()?;
    anyhow::ensure!(object.status.success(), "could not store the symlink blob");
    let oid = String::from_utf8(object.stdout)?;
    run(&repo, "git", &["add", "tools"])?;
    run(
        &repo,
        "git",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{},scripts", oid.trim()),
        ],
    )?;
    run(&repo, "git", &["commit", "-m", "Link verifier directory"])?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(&repo, bin, &["init", "--profile", "gh-runner"])?;
    assert_inherited_verifier_indeterminate(&repo, bin, &temp.path().join("packet"))
}

#[test]
fn verifier_filename_that_is_a_directory_is_missing_evidence() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    write_file(
        &repo.join("scripts/verify-bun-review-artifacts.py/README.txt"),
        "inert documentation, not a verifier script\n",
    )?;
    run(&repo, "git", &["add", "scripts"])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "Add inert verifier-named directory"],
    )?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(&repo, bin, &["init", "--profile", "gh-runner"])?;
    assert_inherited_verifier_indeterminate(&repo, bin, &temp.path().join("packet"))
}

fn assert_inherited_verifier_indeterminate(
    repo: &std::path::Path,
    bin: &str,
    out: &std::path::Path,
) -> Result<()> {
    run(
        repo,
        bin,
        &[
            "run",
            "--base",
            "HEAD^",
            "--head",
            "HEAD",
            "--dry-run",
            "--model-mode",
            "off",
            "--posting",
            "artifact-only",
            "--out",
            path_str(out)?,
        ],
    )?;
    let receipt: serde_json::Value = serde_json::from_slice(&fs::read(
        out.join("sensors/artifact-verifier/ub-review-sensor-status.json"),
    )?)?;
    assert_eq!(receipt["status"], "skipped");
    assert!(
        receipt["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("indeterminate"))
    );
    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    let missing = summary
        .split_once("## Missing evidence\n")
        .context("missing evidence section")?
        .1
        .split("\n## ")
        .next()
        .context("empty summary")?;
    assert!(
        missing
            .lines()
            .any(|line| line.contains("artifact-verifier") && line.contains("indeterminate"))
    );
    Ok(())
}
