//! #962. Exercise the installed CLI surface with real Git revisions, Cargo
//! processes and per-side comparisons. Replay copies offline with both readers.
//! No remote, model, scheduler migration or publication authority is involved.
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_ub-review");
const RECEIPT: &str = "authority_integration_receipt.json";
const RETAIN: &str = "UB_REVIEW_AUTHORITY_INTEGRATION_OUT";

fn sha(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn local(dir: &Path, tool: &str) -> Result<Command> {
    let mut command = Command::new(tool);
    command.current_dir(dir).env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    // An instrumented CLI writes a raw profile at exit. Preserve the
    // coverage collector's location so it reaches LCOV without dirtying
    // the reviewed checkout or ignoring any untracked files there.
    if tool == BIN
        && let Some(profile) = env::var_os("LLVM_PROFILE_FILE")
    {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    // Sensor subprocesses deliberately omit Rustup settings. Resolve
    // cargo and rustc from this test's toolchain without forwarding
    // unrelated environment variables or asking Rustup to install one.
    let compiler = Path::new(env!("CARGO"))
        .parent()
        .context("Cargo bin directory")?;
    let path = env::var_os("PATH").context("missing PATH")?;
    let paths = std::iter::once(compiler.to_owned()).chain(env::split_paths(&path));
    command
        .env("PATH", env::join_paths(paths)?)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_TERM_COLOR", "never")
        // Only this temporary Git subject is synthetic. User ignores,
        // signing preferences and filters must not alter its commits.
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_AUTHOR_DATE", "2026-12-25T07:01:00Z")
        .env("GIT_COMMITTER_DATE", "2026-12-25T07:01:00Z");
    Ok(command)
}

fn run(dir: &Path, tool: &str, args: &[&str]) -> Result<Vec<u8>> {
    let result = local(dir, tool)?
        .args(args)
        .output()
        .with_context(|| format!("start {tool}"))?;
    ensure!(
        result.status.success(),
        "{tool} {}: {}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
            .chars()
            .take(1600)
            .collect::<String>()
    );
    Ok(result.stdout)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = vec![
        "-c",
        "user.name=UB Review local exercise",
        "-c",
        "user.email=local@example.invalid",
        "-c",
        "core.autocrlf=false",
    ];
    command.extend_from_slice(args);
    Ok(String::from_utf8(run(dir, "git", &command)?)?
        .trim()
        .to_owned())
}

fn commit(repo: &Path, message: &str) -> Result<String> {
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-q", "-m", message])?;
    git(repo, &["rev-parse", "HEAD"])
}

struct Revisions {
    candidate_base: String,
    head: String,
    merge_base: String,
    merge: String,
}

fn subject(repo: &Path) -> Result<Revisions> {
    fs::create_dir(repo)?;
    fs::create_dir(repo.join("src"))?;
    fs::create_dir(repo.join("tests"))?;
    git(repo, &["init", "-q", "-b", "feature"])?;
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname=\"price\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )?;
    fs::write(repo.join(".gitignore"), "/target/\n")?;
    let library = repo.join("src/lib.rs");
    fs::write(
        &library,
        "pub fn cents(unit: u32, count: u32) -> u32 {\n    unit + count\n}\n",
    )?;
    let tests = repo.join("tests/contract.rs");
    let initial =
        "use price::cents;\n\n#[test]\nfn no_units() {\n    assert_eq!(cents(0, 0), 0);\n}\n";
    fs::write(&tests, initial)?;
    fs::write(
        repo.join("tests/long.rs"),
        r#"#[test]
fn bounded() {
    std::thread::sleep(std::time::Duration::from_millis(2300));
    assert_eq!(price::cents(0, 0), 0);
}
"#,
    )?;
    run(repo, "cargo", &["generate-lockfile", "--offline"])?;
    let candidate_base = commit(repo, "Add unit price helper and zero check")?;
    fs::write(
        library,
        "pub fn cents(unit: u32, count: u32) -> u32 {\n    unit * count\n}\n",
    )?;
    fs::write(
        tests,
        format!("{initial}\n#[test]\nfn multiples() {{\n    assert_eq!(cents(17, 3), 51);\n}}\n"),
    )?;
    let head = commit(repo, "Multiply unit price by the number of items")?;
    git(repo, &["switch", "-qc", "base", &candidate_base])?;
    fs::write(repo.join("README.md"), "Unit prices are integer cents.\n")?;
    let merge_base = commit(repo, "Describe price units")?;
    git(
        repo,
        &["merge", "-q", "--no-ff", "-m", "Integration preview", &head],
    )?;
    let merge = git(repo, &["rev-parse", "HEAD"])?;
    ensure!(
        git(repo, &["rev-parse", "HEAD^@"])?
            .lines()
            .eq([&merge_base[..], &head[..]])
            && git(repo, &["rev-parse", "HEAD^{tree}"])?
                != git(repo, &["rev-parse", "feature^{tree}"])?,
        "pilot must review an actual two-parent merge with a distinct tree"
    );
    Ok(Revisions {
        candidate_base,
        head,
        merge_base,
        merge,
    })
}

fn config() -> String {
    let mut text =
        String::from("profile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\n");
    for (id, command, cost, timeout) in [
        (
            "multiples",
            "cargo test --locked --offline --test contract multiples -- --exact",
            "focused-test",
            45,
        ),
        (
            "bounded",
            "cargo test --locked --offline --test long bounded -- --exact",
            "focused-test",
            1,
        ),
        (
            "optional-tree",
            "cargo tree --locked --offline",
            "focused-build",
            15,
        ),
    ] {
        text.push_str(&format!(
            r#"
[[proof.required]]
id = "{id}"
languages = ["rust"]
diff_classes = ["all"]
command = "{command}"
cost = "{cost}"
reason = "Record the actual {id} disposition and preserve its consumer."
timeout_sec = {timeout}
enabled = true
required = true
"#
        ));
    }
    text.push_str(
        r#"
[tools.cargo-fmt]
enabled = true
class = "build"
required = true
phase = "fast"
default = "always"
requires_lease = false

[tools.cargo-check]
enabled = true
required = true
default = "always"
class = "build"
phase = "late"
requires_lease = false
"#,
    );
    disable_other_tools(&mut text);
    text
}

fn disable_other_tools(text: &mut String) {
    // Only this miniature subject has a reduced tool set. Keep the entire
    // inventory, including the status of each deliberately disabled tool.
    for tool in [
        "tokmd",
        "cargo-doc",
        "cargo-test",
        "cargo-clippy",
        "artifact-verifier",
        "ripr",
        "cargo-allow",
        "unsafe-review",
        "ast-grep",
        "actionlint",
        "coverage",
        "semgrep",
        "gitleaks",
        "osv-scanner",
        "zizmor",
        "cargo-audit",
        "cargo-deny",
        "build",
        "test",
        "cargo-mutants",
        "cppcheck",
        "miri",
        "shellcheck",
    ] {
        text.push_str(&format!(
            "\n[tools.{tool}]\nenabled = false\nrequired = false\n"
        ));
    }
}

fn path(path: &Path) -> Result<&str> {
    path.to_str().context("pilot path is not UTF-8")
}

fn replay(root: &Path, out: &Path, pins: &Revisions) -> Result<Vec<u8>> {
    run(
        root,
        "python3",
        &[
            "-I",
            "-B",
            "scripts/test-task-projections.py",
            "--authority-integration",
            path(out)?,
            "--candidate-base",
            &pins.candidate_base,
            "--pr-head",
            &pins.head,
            "--merge-base",
            &pins.merge_base,
            "--merge-result",
            &pins.merge,
        ],
    )
}

#[test]
fn verify_candidate_and_merge_authority_offline() -> Result<()> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
    ensure!(
        workspace.canonicalize()? == env::current_dir()?.canonicalize()?,
        "authority test harness belongs to another checkout"
    );
    let key = option_env!("UB_REVIEW_AUTHORITY_BUILD");
    if env::var_os(RETAIN).is_some() {
        ensure!(
            key.is_some() && key == env::var("UB_REVIEW_AUTHORITY_BUILD").ok().as_deref(),
            "authority test harness belongs to another build"
        );
    }
    // The profile measures the actual execution volume. Cargo provides
    // scratch on its target volume even when /tmp is a small memory disk.
    let volume = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(volume)?;
    let scratch = tempfile::tempdir_in(volume)?;
    let repo = scratch.path().join("subject");
    let out = env::var_os(RETAIN)
        .map(PathBuf::from)
        .unwrap_or_else(|| scratch.path().join("output"));
    fs::create_dir(&out).context("authority integration needs a new output directory")?;
    let out = out.canonicalize()?;
    let pins = subject(&repo)?;
    let bundle = out.join("subject.bundle");
    git(
        &repo,
        &[
            "bundle",
            "create",
            path(&bundle)?,
            "refs/heads/feature",
            "refs/heads/base",
        ],
    )?;
    git(&repo, &["bundle", "verify", path(&bundle)?])?;
    let profile = out.join("settings.toml");
    fs::write(&profile, config())?;
    let binary = sha(Path::new(BIN))?;
    let mut runs = Vec::new();
    for (name, base, reviewed) in [
        ("candidate", &pins.candidate_base, &pins.head),
        ("merge", &pins.merge_base, &pins.merge),
    ] {
        git(&repo, &["switch", "-q", "--detach", reviewed])?;
        let clean = || -> Result<()> {
            ensure!(
                git(&repo, &["rev-parse", "HEAD"])? == *reviewed
                    && git(&repo, &["status", "--porcelain"])?.is_empty(),
                "pilot checkout changed"
            );
            Ok(())
        };
        clean()?;
        let dest = out.join(name);
        let args = [
            "run",
            "--root",
            ".",
            "--config",
            path(&profile)?,
            "--base",
            base,
            "--head",
            reviewed,
            "--pr-head-sha",
            &pins.head,
            "--out",
            path(&dest)?,
            "--mode",
            "intelligent-ci",
            "--model-mode",
            "off",
            "--posting",
            "artifact-only",
            "--fail-on-gate",
            "false",
            "--run-pass",
            "opened",
            "--no-github-summary",
        ];
        run(&repo, BIN, &args)?;
        clean()?;
        let proofs: Value =
            serde_json::from_slice(&fs::read(dest.join("review/proof_receipts.json"))?)?;
        let id = proofs
            .as_array()
            .context("proof array")?
            .iter()
            .find(|row| row["result"] == "discriminating")
            .and_then(|row| row["id"].as_str())
            .context("discriminating receipt")?;
        ensure!(
            id.starts_with("proof-red-green-")
                && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "unexpected proof id"
        );
        let side = dest.join("proof").join(id);
        let green = fs::read_to_string(side.join("head/stdout.txt"))?;
        let red = fs::read_to_string(side.join("base-plus-tests/stdout.txt"))?;
        assert!(green.contains("test multiples ... ok"), "{name}");
        assert!(
            red.contains("test multiples ... FAILED")
                && red.contains("left: 20")
                && red.contains("right: 51"),
            "{name}"
        );
        runs.push(json!({"packet": name, "base":base, "reviewed":reviewed, "pr_head":pins.head,
            "repair_receipt":id, "mode":"intelligent-ci", "model_mode":"off", "posting":"artifact-only",
            "exit_code":0}));
    }
    ensure!(sha(Path::new(BIN))? == binary, "CLI changed during pilot");
    let receipt = replay(workspace, &out, &pins)?;
    let verified: Value = serde_json::from_slice(&receipt)?;
    assert_eq!(verified["authority"], "shadow-only");
    assert_eq!(
        verified["schema"],
        "ub-review.authority_integration_receipt.v1"
    );
    for (name, base, reviewed) in [
        ("candidate", &pins.candidate_base, &pins.head),
        ("merge", &pins.merge_base, &pins.merge),
    ] {
        let row = &verified["runs"][name];
        // Verify actual trees from the still-live Git repository. A pair of
        // internally consistent packet labels alone cannot establish this.
        let identity = row["identity_canonical"]
            .as_str()
            .context("canonical identity")?;
        for (role, oid) in [("base", base), ("head", &pins.head), ("reviewed", reviewed)] {
            let tree = git(&repo, &["rev-parse", &format!("{oid}^{{tree}}")])?;
            let binding = format!("{role}={oid} {tree}");
            assert!(
                identity.lines().any(|line| line == binding),
                "{name} {role}"
            );
        }
        // Invoke the same offline output command used in action.yml, using
        // the Git pins above, independently of the packet's own claims.
        let packet = out.join(name);
        let outputs = |head: &str, pass: &str, execution: &str| -> Result<std::process::Output> {
            Ok(local(workspace, "python3")?
                .args([
                    "-I",
                    "-B",
                    "scripts/reconcile-task-projections.py",
                    "--require-finalized-outcome",
                    "--action-outputs",
                    "--expected-base",
                    base,
                    "--expected-reviewed",
                    reviewed,
                    "--expected-pr-head",
                    head,
                    "--expected-posting",
                    "artifact-only",
                    "--post-outcome",
                    "skipped",
                    "--expected-model-mode",
                    "off",
                    "--expected-mode",
                    "intelligent-ci",
                    "--expected-run-pass",
                    pass,
                    "--expected-execution",
                    execution,
                    "--",
                    path(&packet)?,
                ])
                .output()?)
        };
        let action = outputs(&pins.head, "opened", "executed")?;
        assert!(action.status.success());
        assert_eq!(
            row["action_projection"]["sha256"],
            format!("{:x}", Sha256::digest(&action.stdout))
        );
        assert!(
            String::from_utf8(action.stdout)?
                .lines()
                .any(|line| line == "shadow-ci-evidence-result=not_proven")
        );
        for wrong in [
            outputs(
                if name == "merge" { reviewed } else { base },
                "opened",
                "executed",
            )?,
            outputs(&pins.head, "opened", "objects_only")?,
            outputs(&pins.head, "synchronize", "executed")?,
            outputs(&pins.head, "", "executed")?,
            outputs(&pins.head, "opened", "")?,
        ] {
            assert_eq!(wrong.status.code(), Some(2));
            assert!(wrong.stdout.is_empty());
        }
        let counts = &row["counts"];
        assert_eq!(counts["worker_tasks"], 0);
        assert_eq!(counts["proof_leases"], 4);
        assert_eq!(counts["executed_proof_command_tasks"], 5);
        assert_eq!(counts["released_tasks"], counts["admitted_tasks"]);
        assert_eq!(
            counts["admitted_tasks"].as_u64().context("admissions")?,
            counts["executed_sensor_tasks"]
                .as_u64()
                .context("sensors")?
                + 5
        );
        assert_eq!(row["verification"]["task_replay"], "coherent");
        assert_eq!(row["finalized_outcome"]["ci_evidence_result"], "not_proven");
        assert_eq!(
            row["negative_controls"]
                .as_array()
                .context("controls")?
                .len(),
            13
        );
        assert_eq!(
            row["action_projection"]["wrong_run_pass"],
            "wrong_action_pass"
        );
        assert_eq!(
            row["action_projection"]["wrong_execution"],
            "wrong_action_execution"
        );
        for key in ["wrong_mode", "wrong_review_mode"] {
            assert_eq!(row["action_projection"][key], "wrong_action_mode");
        }
        assert!(
            !row["observations"]
                .as_array()
                .context("observations")?
                .iter()
                .any(|item| matches!(
                    item["code"].as_str(),
                    Some("executed_sensor_missing_from_fill" | "compatibility_identity_mismatch")
                ))
        );
    }
    assert_eq!(
        verified["incidents"].as_array().context("incidents")?.len(),
        3
    );
    ensure!(
        receipt == replay(workspace, &out, &pins)?,
        "offline verification is not repeatable"
    );
    fs::write(
        out.join("invocation.json"),
        serde_json::to_vec_pretty(&json!({
            "schema":"ub-review.authority_integration_invocation.v1", "authority":"shadow-only",
            "build_key":key, "engine_sha256":binary, "profile_sha256":sha(&profile)?, "subject_bundle_sha256":sha(&bundle)?,
            "runs":runs, "receipt_sha256":format!("{:x}", Sha256::digest(&receipt))
        }))?,
    )?;
    fs::write(out.join(RECEIPT), receipt)?;
    Ok(())
}

// The same real rustfmt check can finish with three different review states.
// Keep the terminal projections, prepared policy and deterministic result separate.
#[test]
fn a_passing_check_cannot_disable_a_required_but_unavailable_review() -> Result<()> {
    let volume = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(volume)?;
    let dir = tempfile::tempdir_in(volume)?;
    let repo = dir.path().join("subject");
    let pins = subject(&repo)?;
    git(&repo, &["switch", "-q", "--detach", &pins.head])?;
    let config = dir.path().join("fmt.toml");
    let mut text = String::from(
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
[[lanes]]
id = "correctness"
role = "Correctness"
focus = "Check the price calculation"
[tools.cargo-fmt]
enabled = true
required = true
default = "always"
[tools.cargo-check]
enabled = false
"#,
    );
    disable_other_tools(&mut text);
    fs::write(&config, text)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut digests = std::collections::BTreeSet::new();
    for (name, mode, model, expected) in [
        ("disabled", "review-byok", "off", "success"),
        ("required", "review-byok", "auto", "evidence_unavailable"),
        ("advisory", "intelligent-ci", "auto", "success"),
    ] {
        let packet = dir.path().join(name);
        // local() clears all provider inputs. No remote request is made.
        run(
            &repo,
            BIN,
            &[
                "run",
                "--root",
                ".",
                "--base",
                &pins.candidate_base,
                "--head",
                &pins.head,
                "--out",
                path(&packet)?,
                "--config",
                path(&config)?,
                "--mode",
                mode,
                "--model-mode",
                model,
                "--posting",
                "artifact-only",
                "--provider-policy",
                "minimax-only",
                "--lanes",
                "correctness",
                "--run-pass",
                "opened",
                "--no-github-summary",
                "--fail-on-gate",
                "false",
            ],
        )?;
        let verify = |reason: Option<&str>| -> Result<()> {
            for reader in [
                "scripts/reconcile-task-projections.py",
                "scripts/verify-bun-review-artifacts.py",
            ] {
                let mut cmd = local(workspace, "python3")?;
                cmd.args(["-I", "-B", reader, "--require-finalized-outcome"]);
                if reader.contains("verify-bun") {
                    cmd.args(["--expected-repo-kind", "rust"]);
                }
                let result = cmd.arg(&packet).output()?;
                let diagnostic = format!(
                    "{}{}",
                    String::from_utf8_lossy(&result.stdout),
                    String::from_utf8_lossy(&result.stderr)
                );
                assert_eq!(
                    result.status.success(),
                    reason.is_none(),
                    "{reader} {diagnostic}"
                );
                if let Some(token) = reason {
                    assert!(diagnostic.contains(token), "{reader} {diagnostic}");
                }
            }
            Ok(())
        };
        verify(None)?;
        let manifest_path = packet.join("review/finalization_sources.json");
        let outcome_path = packet.join("review/finalized_outcome.json");
        let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
        let mut result: Value = serde_json::from_slice(&fs::read(&outcome_path)?)?;
        assert_eq!(result["ci_evidence_result"], "pass", "{name} {result}");
        assert_eq!(
            result["obligations"],
            json!([{"id":"sensor:cargo-fmt","result":"satisfied"}])
        );
        assert_eq!(
            result["ci_inputs_sha256"],
            manifest["ci_before_join"]["ci_inputs_sha256"]
        );
        digests.insert(serde_json::to_vec(&manifest["ci_before_join"])?);
        assert_eq!(result["run_result"], expected);
        if model == "off" {
            assert_eq!(manifest["facts"]["review"], json!({"state":"disabled"}));
            continue;
        }
        assert_eq!(
            manifest["facts"]["review"],
            json!({"state":"unavailable","reason":"provider_unavailable","policy":name})
        );
        if name == "required" {
            // Keep CI identical. Recompute even the outcome and manifest hashes.
            let reseal = |mut changed: Value, result: &Value| -> Result<()> {
                fs::write(&outcome_path, serde_json::to_vec_pretty(result)?)?;
                changed["outcome_sha256"] = json!(sha(&outcome_path)?);
                fs::write(&manifest_path, serde_json::to_vec_pretty(&changed)?)?;
                Ok(())
            };
            result["run_result"] = json!("success");
            let mut disabled = manifest.clone();
            disabled["facts"]["review"] = json!({"state":"disabled"});
            let mut forged = result.clone();
            forged["review_availability"] = json!("disabled");
            reseal(disabled, &forged)?;
            verify(Some("finalization_sources_mismatch"))?;
            let mut advisory = manifest;
            advisory["facts"]["review"]["policy"] = json!("advisory");
            for file in ["review/review.json", "review/metrics.json"] {
                let raw = packet.join(file);
                let mut data: Value = serde_json::from_slice(&fs::read(&raw)?)?;
                data["mode"] = json!("intelligent-ci");
                fs::write(&raw, serde_json::to_vec_pretty(&data)?)?;
                advisory["run_sources"][file] = json!(sha(&raw)?);
            }
            reseal(advisory, &result)?;
            verify(Some("run_policy_mismatch"))?;
        }
    }
    assert_eq!(digests.len(), 1);
    Ok(())
}
