//! Real CLI controls owned by #1557; version pins/grammar remain with #1067.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::path::Path;

struct Harness {
    temp: tempfile::TempDir,
    fixture: PathBuf,
}

fn cli_command(mut environment: impl FnMut(&str) -> Option<OsString>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ub-review"));
    cmd.env_clear();
    // Keep coverage output in its owned directory, plus the keys needed for
    // cache-warm's local git tree lookup and Windows process startup.
    for key in [
        "LLVM_PROFILE_FILE",
        "PATH",
        "SystemRoot",
        "SYSTEMROOT",
        "WINDIR",
        "TMP",
        "TEMP",
    ] {
        if let Some(value) = environment(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

#[test]
fn cli_environment_preserves_coverage_and_platform_keys_only() {
    use std::{collections::BTreeMap, ffi::OsStr};

    let preserved = [
        (
            "LLVM_PROFILE_FILE",
            "/owned coverage/ub-review-%p-%m.profraw",
        ),
        ("PATH", "/tools/bin"),
        ("SystemRoot", "C:\\Windows"),
        ("SYSTEMROOT", "C:\\Windows"),
        ("WINDIR", "C:\\Windows"),
        ("TMP", "C:\\Temp"),
        ("TEMP", "C:\\Temp"),
    ];
    let supplied: BTreeMap<_, _> = preserved
        .into_iter()
        .chain([
            ("GITHUB_TOKEN", "synthetic-github-secret"),
            ("OPENAI_API_KEY", "synthetic-provider-secret"),
            ("UNRELATED_SECRET", "synthetic-unrelated-secret"),
        ])
        .collect();
    let cmd = cli_command(|key| supplied.get(key).map(|value| OsString::from(*value)));
    // Windows merges case variants such as SystemRoot and SYSTEMROOT.
    let normalize_key = |key: &str| {
        if cfg!(windows) {
            key.to_ascii_uppercase()
        } else {
            key.to_owned()
        }
    };
    let actual: BTreeMap<_, _> = cmd
        .get_envs()
        .map(|(key, value)| (normalize_key(&key.to_string_lossy()), value))
        .collect();
    let expected: BTreeMap<_, _> = preserved
        .into_iter()
        .map(|(key, value)| (normalize_key(key), Some(OsStr::new(value))))
        .collect();
    assert_eq!(actual, expected);
}

impl Harness {
    fn new() -> Result<Self> {
        // Reap this harness's adopted held-pipe fixtures, rather than relying on
        // PID 1 in a container. This does not alter production process ownership.
        #[cfg(target_os = "linux")]
        rustix::process::set_child_subreaper(Some(rustix::process::getpid()))?;
        let temp = tempfile::tempdir()?;
        let fixture = temp
            .path()
            .join(format!("probe{}", std::env::consts::EXE_SUFFIX));
        let compiled = Command::new("rustc")
            .args(["--edition=2024", "tests/fixtures/version_probe.rs", "-o"])
            .arg(&fixture)
            .output()?;
        ensure!(
            compiled.status.success(),
            "fixture compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let h = Self { temp, fixture };
        let mut config = String::from("profile = \"gh-runner\"\n");
        for (tool, version) in [
            ("tokmd", "1.15.0"),
            ("cargo-allow", "0.1.8"),
            ("ripr", "0.10.0"),
            ("unsafe-review", "0.3.4"),
            ("ast-grep", "0.51.1"),
            ("actionlint", "1.7.12"),
        ] {
            let path = if tool == "tokmd" {
                h.fixture.clone()
            } else {
                let path = h
                    .temp
                    .path()
                    .join(format!("{tool}{}", std::env::consts::EXE_SUFFIX));
                fs::copy(&h.fixture, &path)?;
                fs::write(
                    format!("{}.state", path.display()),
                    format!("version:{tool} {version}"),
                )?;
                path
            };
            config.push_str(&format!(
                "\n[tools.{tool}]\ncommand = {:?}\n",
                path.to_string_lossy()
            ));
        }
        fs::write(h.temp.path().join("config.toml"), config)?;
        Ok(h)
    }

    fn cache_tree(&self) -> Result<String> {
        let repo = self.temp.path();
        ensure!(
            Command::new("git")
                .current_dir(repo)
                .args(["init", "--quiet"])
                .status()?
                .success(),
            "could not initialize the cache fixture"
        );
        // Empty tree object, requiring no commit or identity.
        let tree = Command::new("git")
            .current_dir(repo)
            .args(["mktree"])
            .stdin(Stdio::null())
            .output()
            .context("create empty cache tree")?;
        ensure!(
            tree.status.success(),
            "git mktree failed: {}",
            String::from_utf8_lossy(&tree.stderr)
        );
        let tree = String::from_utf8(tree.stdout)?;
        let tree = tree.trim();
        ensure!(
            matches!(tree.len(), 40 | 64) && tree.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "unexpected empty tree id {tree:?}"
        );
        Ok(tree.to_owned())
    }

    fn state_path(&self, extension: &str) -> PathBuf {
        PathBuf::from(format!("{}.{}", self.fixture.display(), extension))
    }

    fn mode(&self, mode: &str) -> Result<()> {
        fs::write(self.state_path("state"), mode)?;
        Ok(())
    }

    fn invoke(&self, args: &[&str]) -> Result<(Output, Duration)> {
        let started = Instant::now();
        let out = self.temp.path().join("cli.out");
        let err = self.temp.path().join("cli.err");
        let mut cmd = cli_command(|key| std::env::var_os(key));
        cmd.current_dir(self.temp.path());
        let mut child = cmd
            .args(args)
            .args(["--config", "config.toml"])
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(fs::File::create(&err)?)
            .spawn()?;
        let deadline = started + Duration::from_secs(6);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                // Clean fixtures before killing doctor so baseline RED does not orphan a child.
                self.cleanup();
                child.kill()?;
                child.wait()?;
                anyhow::bail!("CLI exceeded harness deadline");
            }
            thread::sleep(Duration::from_millis(5));
        };
        Ok((
            Output {
                status,
                stdout: fs::read(out)?,
                stderr: fs::read(err)?,
            },
            started.elapsed(),
        ))
    }

    fn cleanup(&self) {
        for extension in ["descendant", "pid"] {
            if let Ok(text) = fs::read_to_string(self.state_path(extension))
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                #[cfg(target_os = "linux")]
                if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
                    // Avoid signalling a recycled PID after doctor reaped it.
                    if fs::read_link(format!("/proc/{}/exe", pid.as_raw_nonzero()))
                        .ok()
                        .as_deref()
                        == Some(self.fixture.as_path())
                    {
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                    }
                    let deadline = Instant::now() + Duration::from_secs(1);
                    loop {
                        match rustix::process::waitpid(
                            Some(pid),
                            rustix::process::WaitOptions::NOHANG,
                        ) {
                            Ok(None) if Instant::now() < deadline => {
                                thread::sleep(Duration::from_millis(5))
                            }
                            _ => break,
                        }
                    }
                }
                #[cfg(all(unix, not(target_os = "linux")))]
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                #[cfg(windows)]
                let _ = Command::new("taskkill")
                    .args(["/F", "/PID", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn doctor_probe_states_and_recovery() -> Result<()> {
    let h = Harness::new()?;
    for (mode, expected) in [
        ("stdout", "valid"),
        ("stderr", "valid"),
        ("nonzero", "nonzero"),
        ("blank", "unknown"),
        ("malformed", "unknown"),
        ("oversized", "output-limit"),
        ("oversized-stdout", "output-limit"),
        ("oversized-stderr", "output-limit"),
        ("sleep", "timeout"),
        ("stdout", "valid"),
    ] {
        h.mode(mode)?;
        let (output, elapsed) = h.invoke(&["doctor"])?;
        let diagnostic = text(&output);
        ensure!(
            output.status.success(),
            "advisory doctor failed: {diagnostic}"
        );
        ensure!(
            elapsed < Duration::from_secs(4),
            "probe exceeded total bound: {elapsed:?}"
        );
        ensure!(
            diagnostic.contains("Providers:") && diagnostic.contains("Fixes:"),
            "remaining diagnostics absent"
        );
        let row = diagnostic
            .lines()
            .find(|line| line.trim_start().starts_with("tokmd "))
            .context("missing tool row")?;
        ensure!(
            row.contains(&format!("probe={expected}")),
            "{mode}: wrong probe state: {row}"
        );
        ensure!(
            !diagnostic.contains("SECRET_SENTINEL")
                && !diagnostic.contains("\x1b")
                && !diagnostic.contains("::error::"),
            "raw diagnostic leaked"
        );
        let (required, _) = h.invoke(&["doctor", "--require-core-tools"])?;
        ensure!(
            required.status.success() == (expected == "valid"),
            "{mode}: required result incorrect: {}",
            text(&required)
        );
        if mode == "sleep" {
            ensure!(
                row.contains("cleanup=reaped"),
                "direct child not reaped: {row}"
            );
            #[cfg(target_os = "linux")]
            {
                let pid = fs::read_to_string(h.state_path("pid"))?;
                ensure!(
                    !Path::new(&format!("/proc/{}", pid.trim())).exists(),
                    "direct child remains"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn doctor_distinguishes_missing_and_spawn_failure() -> Result<()> {
    let h = Harness::new()?;
    h.mode("stdout")?;
    fs::remove_file(&h.fixture)?;
    let (out, _) = h.invoke(&["doctor"])?;
    ensure!(text(&out).contains("probe=missing"));
    fs::write(&h.fixture, "not executable")?;
    let (out, _) = h.invoke(&["doctor"])?;
    ensure!(text(&out).contains("probe=spawn-failed"));
    Ok(())
}

#[test]
fn required_doctor_rejects_failed_probe() -> Result<()> {
    let h = Harness::new()?;
    h.mode("nonzero")?;
    let (output, _) = h.invoke(&["doctor", "--require-core-tools"])?;
    let diagnostic = text(&output);
    ensure!(!output.status.success());
    ensure!(diagnostic.contains("probe=nonzero") && diagnostic.contains("version unknown:"));
    ensure!(!diagnostic.contains("version=tokmd 1.15.0"));
    Ok(())
}

#[test]
fn doctor_matches_the_warmed_tree_profile_and_current_tool_versions() -> Result<()> {
    let h = Harness::new()?;
    let tree = h.cache_tree()?;
    h.mode("stderr")?;
    let warm = || -> Result<()> {
        let (output, _) = h.invoke(&["cache", "warm", "--base", &tree, "--out", "cache"])?;
        ensure!(output.status.success(), "{}", text(&output));
        Ok(())
    };
    let inspect = |profile: &str, base_hit: bool, rule_hit: bool| -> Result<()> {
        let (output, _) = h.invoke(&[
            "doctor",
            "--base",
            &tree,
            "--profile",
            profile,
            "--cache-dir",
            "cache",
        ])?;
        let report = text(&output);
        ensure!(output.status.success(), "{report}");
        let tokmd = report
            .lines()
            .find(|line| line.trim_start().starts_with("tokmd "))
            .context("tokmd status")?;
        let base_status = if base_hit { "hit" } else { "miss" };
        let rule_status = if rule_hit { "hit" } else { "miss" };
        ensure!(
            report.contains(&format!("Base cache: {base_status} {tree}")),
            "expected base {base_status} for {profile}: {report}"
        );
        ensure!(
            tokmd.contains(&format!("rule-cache={rule_status}")),
            "expected rule {rule_status}: {tokmd}"
        );
        Ok(())
    };
    inspect("gh-runner", false, false)?;
    warm()?;
    inspect("gh-runner", true, true)?;
    inspect("gh-runner-full", false, false)?;
    for (extra, base_status, rule) in [
        (&[][..], None, "rule-cache=hit"),
        (
            &["--base", "missing-revision"][..],
            Some("Base cache: unknown"),
            "rule-cache=miss",
        ),
    ] {
        let mut args = vec!["doctor", "--cache-dir", "cache"];
        args.extend_from_slice(extra);
        let (output, _) = h.invoke(&args)?;
        let report = text(&output);
        ensure!(output.status.success(), "{report}");
        let actual = report.lines().find(|l| l.starts_with("Base cache:"));
        assert_eq!(
            actual.map(|s| s.split(" (").next().unwrap_or(s)),
            base_status
        );
        let tokmd = report
            .lines()
            .find(|line| line.trim_start().starts_with("tokmd "))
            .context("tokmd status")?;
        ensure!(tokmd.contains(rule), "expected {rule}: {tokmd}");
    }
    h.mode("version:tokmd 1.14.0")?;
    inspect("gh-runner", false, false)?;
    h.mode("nonzero")?;
    inspect("gh-runner", false, false)?;
    warm()?;
    inspect("gh-runner", false, false)?;
    h.mode("stderr")?;
    warm()?;
    inspect("gh-runner", true, true)?;
    let cache = h.temp.path().join("cache");
    let base = cache.join("bases").join(&tree);
    for (path, base_hit, rule_hit) in [
        (base.join("manifest.json"), false, true),
        (base.join("tokmd/manifest.json"), false, true),
        (cache.join("rules/tokmd/manifest.json"), true, false),
    ] {
        let original = fs::read(&path)?;
        fs::write(&path, b"{")?;
        inspect("gh-runner", base_hit, rule_hit)?;
        assert_eq!(fs::read(&path)?, b"{");
        fs::write(&path, original)?;
    }
    inspect("gh-runner", true, true)?;
    let config = h.temp.path().join("config.toml");
    let original = fs::read_to_string(&config)?;
    let aliases = original.replace("[tools.ripr]", "[tools.ripr]\nid = \"tokmd\"");
    fs::write(&config, aliases)?;
    warm()?;
    inspect("gh-runner", false, false)?;
    fs::write(&config, original)?;
    warm()?;
    inspect("gh-runner", true, true)?;
    Ok(())
}

#[test]
fn cache_warm_keeps_failed_versions_unavailable() -> Result<()> {
    let h = Harness::new()?;
    let tree = h.cache_tree()?;
    for (mode, expected) in [
        ("nonzero", "nonzero"),
        ("blank", "unknown"),
        ("malformed", "unknown"),
        ("stderr", "valid"),
        ("oversized", "output-limit"),
        ("oversized-stdout", "output-limit"),
        ("oversized-stderr", "output-limit"),
        ("sleep", "timeout"),
        ("stdout", "valid"),
    ] {
        h.mode(mode)?;
        let (output, elapsed) = h.invoke(&[
            "cache",
            "warm",
            "--root",
            ".",
            "--base",
            tree.trim(),
            "--out",
            "cache",
        ])?;
        ensure!(
            output.status.success(),
            "cache warm failed: {}",
            text(&output)
        );
        ensure!(elapsed < Duration::from_secs(4));
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(
            h.temp.path().join("cache/rules/tokmd/manifest.json"),
        )?)?;
        ensure!(manifest["probe_status"] == expected, "{mode}: {manifest}");
        if expected == "valid" {
            ensure!(manifest["version"] == "tokmd 1.15.0");
        } else {
            ensure!(
                manifest["version"].is_null(),
                "failure cached as a version: {manifest}"
            );
        }
    }
    Ok(())
}

#[test]
fn doctor_sleep_deadline_reaps_direct_child() -> Result<()> {
    let h = Harness::new()?;
    h.mode("sleep")?;
    let (output, elapsed) = h.invoke(&["doctor"])?;
    ensure!(elapsed < Duration::from_secs(4));
    ensure!(text(&output).contains("probe=timeout cleanup=reaped"));
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string(h.state_path("pid"))?;
        ensure!(
            !Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "direct child still exists"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn exited_leader_with_held_pipe_is_bounded_for_both_callers() -> Result<()> {
    let h = Harness::new()?;
    ensure!(
        Command::new("git")
            .arg("-C")
            .arg(h.temp.path())
            .args(["init", "--quiet"])
            .status()?
            .success()
    );
    let git = Command::new("git")
        .arg("-C")
        .arg(h.temp.path())
        .args(["hash-object", "-t", "tree", "--stdin", "-w"])
        .stdin(Stdio::null())
        .output()?;
    ensure!(git.status.success());
    let tree = String::from_utf8(git.stdout)?;
    for cache in [false, true] {
        h.mode("held")?;
        let args = if cache {
            vec![
                "cache",
                "warm",
                "--root",
                ".",
                "--base",
                tree.trim(),
                "--out",
                "cache",
            ]
        } else {
            vec!["doctor"]
        };
        let (output, elapsed) = h.invoke(&args)?;
        ensure!(output.status.success());
        ensure!(elapsed < Duration::from_secs(4));
        if cache {
            let manifest: serde_json::Value = serde_json::from_slice(&fs::read(
                h.temp.path().join("cache/rules/tokmd/manifest.json"),
            )?)?;
            ensure!(
                manifest["version"].is_null()
                    && manifest["probe_status"] == "timeout"
                    && manifest["probe_cleanup"] == "reaped",
                "{manifest}"
            );
        } else {
            ensure!(
                text(&output).contains("probe=timeout cleanup=reaped"),
                "{}",
                text(&output)
            );
        }
        let leader = fs::read_to_string(h.state_path("pid"))?;
        let descendant = fs::read_to_string(h.state_path("descendant"))?;
        ensure!(
            !Path::new(&format!("/proc/{}", leader.trim())).exists(),
            "leader not reaped"
        );
        ensure!(
            Path::new(&format!("/proc/{}", descendant.trim())).exists(),
            "test did not hold an inherited pipe"
        );
        // The product owns only the direct child. The subreaper harness owns
        // and kills/reaps the descendant on success and through Drop on errors.
        h.cleanup();
        ensure!(
            !Path::new(&format!("/proc/{}", descendant.trim())).exists(),
            "fixture descendant not reaped"
        );
        h.mode("stdout")?;
        let (recovered, _) = h.invoke(&["doctor", "--require-core-tools"])?;
        ensure!(recovered.status.success() && text(&recovered).contains("probe=valid"));
    }
    Ok(())
}
