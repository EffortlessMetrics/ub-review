//! Bind the code rustc actually compiled into the selected integration
//! harness. A module path, cfg_attr or include macro can reach outside
//! tests/. A different helper or expected value is not a regression.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::git_text_owned;

mod production;
pub(crate) mod recorded;

type Inputs = BTreeMap<String, String>;

#[derive(Clone)]
pub(super) struct Observed {
    harness: Inputs,
    production: Inputs,
    transplant: BTreeSet<String>,
}

fn regular_path(root: &Path, path: &str) -> Result<PathBuf> {
    let mut relative = PathBuf::new();
    let source = Path::new(path);
    let path = if source.is_absolute() {
        source.strip_prefix(root).context("non-local Cargo input")?
    } else {
        source
    };
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        match part {
            Component::CurDir => continue,
            Component::ParentDir if relative.pop() => continue,
            Component::Normal(name) if name != ".git" => relative.push(name),
            _ => bail!("unsafe Cargo input path"),
        }
        let item = root.join(&relative).symlink_metadata()?;
        ensure!(
            if parts.peek().is_none() {
                item.is_file()
            } else {
                item.is_dir()
            },
            "non-regular Cargo input"
        );
    }
    ensure!(!relative.as_os_str().is_empty(), "empty Cargo input");
    Ok(relative)
}

// Only the conventional local debug-profile spelling is supported. Never
// trust arbitrary paths or filenames printed by a command on stderr.
fn dep_file(root: &Path, target: &str, diagnostics: &str) -> Result<PathBuf> {
    let exe = executable(target, diagnostics)?;
    Ok(root.join(regular_path(root, &format!("{exe}.d"))?))
}

fn executable<'a>(target: &str, diagnostics: &'a str) -> Result<&'a str> {
    let mut rows = diagnostics
        .lines()
        .filter_map(|s| s.trim_start().strip_prefix("Running "))
        // Empty unit harnesses can precede a filtered integration run.
        // Both witnesses must independently establish the only active one.
        .filter(|s| !s.starts_with("unittests "));
    let (label, exe) = rows
        .next()
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.rsplit_once(" ("))
        .context("missing Cargo integration executable")?;
    ensure!(
        label == target && rows.next().is_none(),
        "ambiguous Cargo executable"
    );
    let exe = exe.strip_suffix(".exe").unwrap_or(exe);
    let (name, hash) = exe
        .strip_prefix("target/debug/deps/")
        .and_then(|s| s.rsplit_once('-'))
        .context("unsupported Cargo output location")?;
    let expected = target
        .strip_prefix("tests/")
        .and_then(|s| s.strip_suffix(".rs"))
        .context("unsupported integration target")?;
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && (name == expected || name == expected.replace('-', "_"))
            && hash.len() == 16
            && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid Cargo integration executable"
    );
    Ok(exe)
}

/// Cargo compiles production dependencies separately from the test harness.
/// A clean checkout at some *other* commit could therefore pass a test for
/// a repair which is entirely absent from the reviewed commit.
pub(super) fn require_reviewed_inputs(
    root: &Path,
    revision: &str,
    ledger: Option<&crate::ProofTaskLedger>,
) -> Result<()> {
    let selected = git_text_owned(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    let reviewed = selected.trim();
    if let Some(ledger) = ledger {
        ensure!(
            !ledger.dirty_at_admission(),
            "dirty checkout at admission. Run the integration proof in a clean worktree."
        );
        ensure!(
            reviewed == ledger.reviewed_commit(),
            "reviewed revision moved after admission"
        );
    }
    crate::revision_admission::require_execution_checkout(root, reviewed)?;
    // The packet and target directory can be untracked by now. The
    // admission covers pre-existing dirt. Check tracked drift again just
    // before the grant, including staged changes and submodule changes.
    // Status can report a clean checkout for a modified production module
    // marked assume-unchanged or skip-worktree. Sparse checkouts are outside
    // this bounded comparison. Never include the file list in diagnostics.
    let tracked = git_text_owned(root, &["ls-files", "-z", "-v", "--", ":/"])?;
    ensure!(
        tracked
            .split_terminator('\0')
            .all(|row| row.starts_with("H ")),
        "Cargo comparison requires fully tracked inputs without hidden index entries"
    );
    let changed = git_text_owned(
        root,
        &[
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--ignore-submodules=none",
        ],
    )?;
    ensure!(
        changed.is_empty(),
        "tracked checkout changed before the Cargo integration proof"
    );
    Ok(())
}

/// Pin both source trees before the corresponding commands. A test can
/// refresh a fixture (or even the index) after rustc consumed the old bytes.
pub(super) fn snapshot(root: &Path, revision: Option<&str>) -> Option<String> {
    let oid = match revision {
        Some(revision) => git_text_owned(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{tree}}"),
            ],
        ),
        None => git_text_owned(root, &["write-tree"]),
    }
    .ok()?;
    let oid = oid.trim();
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| oid.to_owned())
}

fn read_stream(path: &Path) -> Result<Vec<u8>> {
    let stream = path.symlink_metadata()?;
    ensure!(
        stream.is_file()
            && stream.len() <= super::super::command::PROOF_COMMAND_STREAM_MAX_BYTES as u64,
        "unsupported Cargo diagnostic stream"
    );
    Ok(fs::read(path)?)
}

#[derive(Debug, PartialEq, Eq)]
enum CargoOutput {
    Executable,
    EmptyCheck,
    Other,
}

fn output(dep: &Path, info: &str, sources: &str) -> Result<CargoOutput> {
    let mut lines = info.lines();
    let Some(row) = lines.nth(2) else {
        return Ok(CargoOutput::Other);
    };
    let Some(name) = row.strip_suffix(sources).and_then(|s| s.strip_suffix(": ")) else {
        return Ok(CargoOutput::Other);
    };
    // An executable is a separate target, including a workspace tool.
    let executable = dep.with_extension("");
    if Path::new(name) == executable || Path::new(name) == executable.with_extension("exe") {
        return Ok(CargoOutput::Executable);
    }
    // A prior cargo check --all-targets leaves an empty .rmeta for test
    // executables, with no linked output. Require the exact matching rule,
    // no other outputs and a regular empty file. A library under tests/ or
    // an rlib with a companion metadata rule still belongs to production.
    let stem = dep
        .file_stem()
        .and_then(|s| s.to_str())
        .context("invalid Cargo output name")?;
    let metadata = dep.with_file_name(format!("lib{stem}.rmeta"));
    if Path::new(name) == metadata
        && lines.all(|s| {
            s.is_empty() || s.starts_with("# env-dep:") || (s.ends_with(':') && !s.contains(": "))
        })
        && fs::symlink_metadata(metadata).is_ok_and(|m| m.is_file() && m.len() == 0)
    {
        return Ok(CargoOutput::EmptyCheck);
    }
    Ok(CargoOutput::Other)
}

fn rule(dep: &Path) -> Result<(String, CargoOutput)> {
    ensure!(dep.metadata()?.len() <= 1024 * 1024, "large Cargo dep-info");
    let info = fs::read_to_string(dep)?;
    let sources = info
        .lines()
        .next()
        .and_then(|s| s.strip_prefix(dep.to_str()?))
        .and_then(|s| s.strip_prefix(": "))
        .context("unexpected Cargo dep-info rule")?;
    ensure!(
        !sources.contains(['\\', '\t', '\r']),
        "unsupported Cargo dep-info escape"
    );
    Ok((sources.to_owned(), output(dep, &info, sources)?))
}

// A similarly named, unused file must not authorize a narrower patch.
pub(super) fn compiled_module(
    root: &Path,
    target: &str,
    stderr: &Path,
    tree: Option<&str>,
    module: &str,
) -> bool {
    let read = || -> Result<Inputs> {
        let diagnostics = read_stream(stderr)?;
        collect(
            root,
            target,
            std::str::from_utf8(&diagnostics)?,
            tree.context("missing admitted tree")?,
        )
    };
    read().is_ok_and(|inputs| inputs.contains_key(module))
}

fn collect(root: &Path, target: &str, diagnostics: &str, tree: &str) -> Result<Inputs> {
    let root = root.canonicalize()?;
    let dep = dep_file(&root, target, diagnostics)?;
    let (sources, kind) = rule(&dep)?;
    ensure!(
        kind == CargoOutput::Executable,
        "missing linked Cargo test executable rule"
    );
    let mut inputs = Inputs::new();
    for item in sources.split(' ') {
        let path = regular_path(&root, item)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid Cargo input name"))?;
        inputs.insert(path, String::new());
    }
    ensure!(
        inputs.contains_key(target),
        "missing integration root in Cargo dep-info"
    );
    verify_blobs(&root, tree, &mut inputs)?;
    Ok(inputs)
}

fn verify_blobs(root: &Path, tree: &str, inputs: &mut Inputs) -> Result<()> {
    let names: Vec<_> = inputs.keys().cloned().collect();
    for chunk in names.chunks(64) {
        let mut hash = vec!["hash-object", "--no-filters", "--"];
        hash.extend(chunk.iter().map(String::as_str));
        let objects = git_text_owned(root, &hash)?;
        ensure!(
            objects.lines().count() == chunk.len(),
            "missing Cargo input digest"
        );
        for (key, value) in chunk.iter().zip(objects.lines()) {
            inputs.insert(key.clone(), value.to_owned());
        }
        let mut show = vec!["--literal-pathspecs", "ls-tree", "-z", tree, "--"];
        show.extend(chunk.iter().map(String::as_str));
        let listed = git_text_owned(root, &show)?;
        let mut count = 0;
        for record in listed.split_terminator('\0') {
            let (info, path) = record
                .split_once('\t')
                .context("invalid Cargo input entry")?;
            let (mode, oid) = info.split_once(" blob ").context("non-blob Cargo input")?;
            ensure!(
                matches!(mode, "100644" | "100755")
                    && inputs.get(path).is_some_and(|actual| actual == oid),
                "Cargo input differs from the pre-command tree"
            );
            count += 1;
        }
        ensure!(count == chunk.len(), "uncommitted Cargo input");
    }
    Ok(())
}

/// Capture only repo-relative paths and blob IDs. The raw dep-info can
/// contain absolute machine paths and environment values.
pub(super) fn capture(
    root: &Path,
    target: &str,
    stderr: &Path,
    tree: Option<&str>,
    base: bool,
    digest: &mut Option<String>,
) -> Result<Observed> {
    let mut record = serde_json::json!({"target":target,"inputs":null});
    let selection = if base {
        let bytes = fs::read(stderr.with_file_name("base-plus-tests-selection.json"))
            .context("read Cargo base-plus-tests selection")?;
        record["selection_sha256"] = crate::sha256_hex(&bytes).into();
        Some(bytes)
    } else {
        None
    };
    let result = (|| -> Result<Observed> {
        let tree = tree.context("pre-command tree unavailable")?;
        let diagnostic_bytes = read_stream(stderr)?;
        let stdout_bytes = read_stream(&stderr.with_file_name("stdout.txt"))?;
        let mut harness = collect(root, target, std::str::from_utf8(&diagnostic_bytes)?, tree)?;
        let production = production::collect(root, tree, &mut harness)?;
        let transplant = if let Some(selection) = &selection {
            let actual = production::transplant(root, tree, selection, &harness)?;
            record["transplanted_paths"] = serde_json::to_value(&actual)?;
            actual
        } else {
            BTreeSet::new()
        };
        record["inputs"] = serde_json::to_value(&harness)?;
        record["production_inputs"] = serde_json::to_value(&production)?;
        record["tree"] = tree.into();
        record["stdout_sha256"] = crate::sha256_hex(&stdout_bytes).into();
        record["stderr_sha256"] = crate::sha256_hex(&diagnostic_bytes).into();
        Ok(Observed {
            harness,
            production,
            transplant,
        })
    })();
    let bytes = serde_json::to_vec_pretty(&record)?;
    fs::write(stderr.with_file_name("cargo-test-inputs.json"), &bytes)?;
    *digest = Some(crate::sha256_hex(&bytes));
    result
}

fn require_module<'a>(
    module: &str,
    transplant: &BTreeSet<String>,
    harness: &'a Inputs,
) -> Result<&'a str> {
    ensure!(
        transplant.len() == 1 && transplant.contains(module),
        "unexpected Cargo test transplant for {module}"
    );
    harness
        .get(module)
        .map(String::as_str)
        .with_context(|| format!("module {module} absent from Cargo harness"))
}

pub(super) fn check(head: Result<Observed>, base: Option<Result<Observed>>) -> Result<()> {
    let head = head.context("head integration inputs unavailable")?;
    let base = base.context("base integration evidence missing")??;
    for path in &base.transplant {
        ensure!(
            !head.production.contains_key(path) && !base.production.contains_key(path),
            "test transplant changes Cargo production input {path}"
        );
    }
    for path in head.harness.keys().chain(base.harness.keys()) {
        if base.harness.get(path) != head.harness.get(path) {
            bail!("Cargo integration input {path} differs between head and base plus tests");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(root: &Path, target: &str, stderr: &Path, head: Option<&str>) -> Result<Observed> {
        let mut digest = None;
        let selection = stderr.with_file_name("base-plus-tests-selection.json");
        let staged = snapshot(root, None);
        let data = serde_json::to_vec(&serde_json::json!({"base": staged, "files": []}))?;
        fs::write(&selection, &data)?;
        let result = super::capture(
            root,
            target,
            stderr,
            head.or(staged.as_deref()),
            head.is_none(),
            &mut digest,
        );
        let bytes = fs::read(stderr.with_file_name("cargo-test-inputs.json"))?;
        assert_eq!(digest, Some(crate::sha256_hex(&bytes)));
        if head.is_none() {
            let record: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(record["selection_sha256"], crate::sha256_hex(&data));
        }
        result
    }

    #[test]
    fn only_a_matching_empty_metadata_rule_is_an_unused_check_output() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dep = temp.path().join("example-0123456789abcdef.d");
        let metadata = dep.with_file_name("libexample-0123456789abcdef.rmeta");
        let classify = |path: &Path, last: &str| {
            let info = format!("header\n\n{}: tests/example.rs\n{last}", path.display());
            output(&dep, &info, "tests/example.rs")
        };
        assert_eq!(classify(&metadata, "")?, CargoOutput::Other);
        fs::write(&metadata, b"")?;
        assert_eq!(
            classify(&metadata, "tests/example.rs:\n")?,
            CargoOutput::EmptyCheck
        );
        assert_eq!(
            classify(&metadata, "lib.rlib: tests/example.rs\n")?,
            CargoOutput::Other
        );
        assert_eq!(
            classify(&metadata.with_extension("rlib"), "")?,
            CargoOutput::Other
        );
        assert_eq!(
            classify(&dep.with_extension(""), "")?,
            CargoOutput::Executable
        );
        fs::write(&metadata, b"linked")?;
        assert_eq!(classify(&metadata, "")?, CargoOutput::Other);
        Ok(())
    }

    #[test]
    fn a_compiled_module_is_both_a_harness_input_and_the_only_transplant() -> Result<()> {
        let module = "tests/cli/checks.rs";
        let harness = Inputs::from([(module.to_owned(), "a".repeat(40))]);
        let actual = BTreeSet::from([module.to_owned()]);
        let blob = "a".repeat(40);
        assert_eq!(require_module(module, &actual, &harness)?, blob.as_str());
        let error = |transplant: &BTreeSet<String>, inputs: &Inputs| {
            require_module(module, transplant, inputs)
                .err()
                .map(|error| error.to_string())
        };
        assert_eq!(
            error(&actual, &Inputs::new()),
            Some(format!("module {module} absent from Cargo harness"))
        );
        for transplant in [
            BTreeSet::new(),
            BTreeSet::from(["tests/other.rs".to_owned()]),
            BTreeSet::from([module.to_owned(), "src/lib.rs".to_owned()]),
        ] {
            assert_eq!(
                error(&transplant, &harness),
                Some(format!("unexpected Cargo test transplant for {module}"))
            );
        }
        Ok(())
    }

    #[test]
    fn recorded_comparison_rechecks_tree_blobs_transplants_and_both_streams() -> Result<()> {
        use recorded::RecordedInputs;
        use serde_json::{Value, json};

        let target = "tests/smoke.rs";
        let oid = "a".repeat(40);
        let other = "b".repeat(40);
        let diagnostic = b"Running tests/smoke.rs (target/debug/deps/smoke-0123456789abcdef)";
        let head = json!({
            "target":target, "tree":oid, "stdout_sha256":"out", "stderr_sha256":"err",
            "inputs":{"Cargo.toml":oid, "tests/smoke.rs":oid, "fixture/lib.rs":oid, "fixture/Cargo.toml":oid},
            "production_inputs":{"Cargo.toml":oid, "src/lib.rs":oid, "fixture/lib.rs":oid, "fixture/Cargo.toml":oid},
        });
        let mut base = head.clone();
        base["tree"] = json!(other);
        base["production_inputs"]["src/lib.rs"] = json!(other);
        base["transplanted_paths"] = json!([target]);
        base["selection_sha256"] = json!("selection");
        let selected = BTreeSet::from([target.to_owned()]);
        let compare = |left: &Value, right: &Value| -> Result<()> {
            let left: RecordedInputs = serde_json::from_value(left.clone())?;
            let right: RecordedInputs = serde_json::from_value(right.clone())?;
            left.bind_streams("out", "err", diagnostic)?;
            right.bind_streams("out", "err", diagnostic)?;
            left.compare(right, target, &oid, &selected, None)
        };
        compare(&head, &base)?;
        for (key, bad) in [
            ("tree", json!(other)),
            ("tree", json!("0".repeat(40))),
            ("stdout_sha256", json!("other")),
            ("stderr_sha256", json!("other")),
            ("target", json!("tests/other.rs")),
            ("transplanted_paths", json!([])),
            ("inputs", Value::Null),
            ("production_inputs", json!({})),
        ] {
            let mut wrong = head.clone();
            wrong[key] = bad;
            assert!(compare(&wrong, &base).is_err(), "{key}");
        }
        for (field, path, replacement) in [
            ("inputs", target, other.as_str()),
            ("production_inputs", target, &oid),
            ("production_inputs", "src/lib.rs", "invalid"),
            ("production_inputs", "fixture/lib.rs", &other),
            ("production_inputs", "Cargo.toml", &other),
            ("production_inputs", "../not-local.rs", &oid),
        ] {
            let mut wrong = base.clone();
            wrong[field][path] = json!(replacement);
            assert!(compare(&head, &wrong).is_err(), "{field} {path}");
        }
        for paths in [json!([]), json!([target, target]), json!(["src/lib.rs"])] {
            let mut wrong = base.clone();
            wrong["transplanted_paths"] = paths;
            assert!(compare(&head, &wrong).is_err());
        }
        Ok(())
    }

    #[test]
    fn changed_integration_tests_require_the_admitted_checkout_before_launch() -> Result<()> {
        let worktree = tempfile::tempdir()?;
        let root = worktree.path();
        git_text_owned(root, &["init", "-q"])?;
        fs::write(root.join("lib.rs"), "baseline")?;
        git_text_owned(root, &["add", "lib.rs"])?;
        let commit = || {
            git_text_owned(
                root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "checkout",
                ],
            )
        };
        commit()?;
        let oid = git_text_owned(root, &["rev-parse", "HEAD"])?;
        let oid = oid.trim();
        let mut admission = crate::admit_revision(root, oid, oid, None, &[], "")?;
        let admitted = crate::RevisionRef::from_admission(&admission);
        let recorder = crate::TaskLedgerRecorder::new(&admitted, &std::time::Instant::now())?;
        admission.worktree_dirty = true;
        let dirty = crate::ProofTaskLedger::for_run(recorder.clone(), &admission)?;
        assert!(require_reviewed_inputs(root, oid, Some(&dirty)).is_err());
        admission.worktree_dirty = false;
        let clean = crate::ProofTaskLedger::for_run(recorder, &admission)?;
        assert_eq!(clean.admitted_base(), Some(oid));
        require_reviewed_inputs(root, "HEAD", Some(&clean))?;
        for (set, clear) in [
            ("--assume-unchanged", "--no-assume-unchanged"),
            ("--skip-worktree", "--no-skip-worktree"),
        ] {
            git_text_owned(root, &["update-index", set, "lib.rs"])?;
            assert!(require_reviewed_inputs(root, oid, Some(&clean)).is_err());
            git_text_owned(root, &["update-index", clear, "lib.rs"])?;
        }
        fs::write(root.join("lib.rs"), "changed")?;
        assert!(require_reviewed_inputs(root, oid, Some(&clean)).is_err());
        git_text_owned(root, &["add", "lib.rs"])?;
        assert!(require_reviewed_inputs(root, oid, Some(&clean)).is_err());
        commit()?;
        assert!(require_reviewed_inputs(root, oid, Some(&clean)).is_err());
        assert!(require_reviewed_inputs(root, "HEAD", Some(&clean)).is_err());
        Ok(())
    }

    #[test]
    fn cargo_inputs_keep_the_actual_modules_and_ignore_unrelated_sources() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path().canonicalize()?;
        let out = tempfile::tempdir()?;
        let stderr = out.path().join("stderr.txt");
        fs::write(out.path().join("stdout.txt"), b"case output")?;
        let target = "tests/limit.rs";
        let exe = "target/debug/deps/limit-0123456789abcdef";
        let dep = root.join(format!("{exe}.d"));
        let valid = format!("     Running {target} ({exe})\n");
        for path in ["target/debug/deps", "tests", "src", "docs"] {
            fs::create_dir_all(root.join(path))?;
        }
        for path in [
            target,
            "tests/unrelated.rs",
            "src/helper.rs",
            "docs/limit.txt",
        ] {
            fs::write(root.join(path), path)?;
        }
        git_text_owned(&root, &["init", "-q"])?;
        let production_dep = root.join("target/debug/deps/example-0123456789abcdef.d");
        fs::write(root.join("Cargo.toml"), "[package]\nname='example'\n")?;
        fs::write(root.join("src/lib.rs"), "mod helper;")?;
        fs::write(
            &production_dep,
            format!("{}: src/lib.rs\n", production_dep.display()),
        )?;
        git_text_owned(&root, &["add", "tests", "docs", "src", "Cargo.toml"])?;
        let tree = git_text_owned(&root, &["write-tree"])?;
        let tree = Some(tree.trim());
        let set_rule = |inputs: &str| {
            fs::write(
                &dep,
                format!(
                    "{}: {inputs}\n\n{}: {inputs}\n\n# env-dep:FOO=private\n",
                    dep.display(),
                    root.join(exe).display()
                ),
            )
        };
        fs::write(&stderr, &valid)?;
        set_rule(&format!(
            "{target} tests/../docs/limit.txt {}/src/helper.rs",
            root.display()
        ))?;
        let head = capture(&root, target, &stderr, tree)?;
        assert_eq!(
            head.harness.keys().map(String::as_str).collect::<Vec<_>>(),
            ["Cargo.toml", "docs/limit.txt", "src/helper.rs", target]
        );
        let recorded = fs::read_to_string(out.path().join("cargo-test-inputs.json"))?;
        assert!(!recorded.contains("private") && !recorded.contains(&*root.to_string_lossy()));
        let record: serde_json::Value = serde_json::from_str(&recorded)?;
        assert_eq!(record["inputs"], serde_json::to_value(&head.harness)?);
        assert_eq!(
            record["production_inputs"],
            serde_json::to_value(&head.production)?
        );
        let mut patched = head.clone();
        patched.transplant.insert("tests/unrelated.rs".to_owned());
        let mut production = head.clone();
        production
            .production
            .insert("tests/unrelated.rs".to_owned(), "blob".to_owned());
        assert!(check(Ok(production), Some(Ok(patched.clone()))).is_err());
        check(Ok(head.clone()), Some(Ok(patched.clone())))?;
        patched
            .production
            .insert("tests/unrelated.rs".to_owned(), "blob".to_owned());
        assert!(check(Ok(head.clone()), Some(Ok(patched))).is_err());
        // cargo check --all-targets emits a separate dep-info file and
        // an empty metadata placeholder for each integration executable.
        let scratch = root.join("target/debug/deps/limit-423456789abcdef0.d");
        let metadata = scratch.with_file_name("liblimit-423456789abcdef0.rmeta");
        let record = |output: &Path, suffix: &str| -> Result<()> {
            fs::write(
                &scratch,
                format!(
                    "{}: {target}\n\n{}: {target}\n\n{suffix}{target}:\n",
                    scratch.display(),
                    output.display(),
                ),
            )?;
            Ok(())
        };
        record(&metadata, "")?;
        // An unknown output, a real library or mismatched inputs cannot
        // borrow the empty integration-harness exception.
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::write(&metadata, b"nonempty metadata")?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::write(&metadata, b"")?;
        let checked = capture(&root, target, &stderr, tree)?;
        assert_eq!(checked.production, head.production);
        assert_eq!(checked.harness, head.harness);
        let lib = metadata.with_extension("rlib");
        record(&metadata, &format!("{}: {target}\n\n", lib.display()))?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        record(&lib, "")?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        let wrong = metadata.with_file_name("liblimit-123456789abcdef0.rmeta");
        fs::write(&wrong, b"")?;
        record(&wrong, "")?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::remove_file(scratch)?;
        // Nor can the executable named in stderr borrow a check artifact.
        let selected = dep.with_file_name("liblimit-0123456789abcdef.rmeta");
        fs::write(&selected, b"")?;
        let original = fs::read(&dep)?;
        fs::write(
            &dep,
            format!(
                "{}: {target}\n\n{}: {target}\n",
                dep.display(),
                selected.display()
            ),
        )?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::write(&dep, original)?;
        let tool = root.join("target/debug/deps/xtask-123456789abcdef0");
        fs::create_dir_all(root.join("xtask/src"))?;
        fs::write(root.join("xtask/src/main.rs"), "fn main() {}")?;
        let tool_dep = tool.with_extension("d");
        fs::write(
            &tool_dep,
            format!(
                "{}: xtask/src/main.rs\n\n{}: xtask/src/main.rs\n",
                tool_dep.display(),
                tool.display()
            ),
        )?;
        let warmed = capture(&root, target, &stderr, tree)?;
        assert_eq!(warmed.production, head.production);
        assert_eq!(warmed.harness, head.harness);
        fs::remove_file(tool_dep)?;
        let dependency = root.join("target/debug/deps/helper-123456789abcdef0.d");
        fs::write(
            &dependency,
            format!(
                "{}: tests/unrelated.rs\n\n{}: tests/unrelated.rs\n",
                dependency.display(),
                root.join("target/debug/deps/libhelper-123456789abcdef0.rlib")
                    .display()
            ),
        )?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::write(
            root.join("tests/Cargo.toml"),
            "[package]\nname='helper'\n[lib]\npath='unrelated.rs'\n",
        )?;
        fs::write(root.join("tests/README.md"), "shared documentation")?;
        fs::write(
            &production_dep,
            format!("{}: src/lib.rs tests/README.md\n", production_dep.display()),
        )?;
        git_text_owned(&root, &["add", "tests/Cargo.toml", "tests/README.md"])?;
        let with_dependency = capture(&root, target, &stderr, None)?;
        for name in ["tests/unrelated.rs", "tests/Cargo.toml", "tests/README.md"] {
            assert!(with_dependency.production.contains_key(name));
            assert_eq!(
                with_dependency.harness.get(name),
                with_dependency.production.get(name)
            );
        }
        fs::write(root.join("tests/README.md"), "different documentation")?;
        git_text_owned(&root, &["add", "tests/README.md"])?;
        let changed_data = capture(&root, target, &stderr, None)?;
        assert!(check(Ok(changed_data), Some(Ok(with_dependency.clone()))).is_err());
        fs::write(root.join("tests/README.md"), "shared documentation")?;
        git_text_owned(&root, &["add", "tests/README.md"])?;
        fs::write(root.join("tests/unrelated.rs"), "updated expectation")?;
        git_text_owned(&root, &["add", "tests/unrelated.rs"])?;
        let newer = capture(&root, target, &stderr, None)?;
        assert!(check(Ok(newer), Some(Ok(with_dependency.clone()))).is_err());
        assert!(
            with_dependency
                .production
                .contains_key("tests/unrelated.rs")
        );
        assert!(!with_dependency.production.contains_key(target));
        fs::remove_file(&dependency)?;
        fs::remove_file(&production_dep)?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        fs::write(
            &production_dep,
            format!("{}: src/lib.rs\n", production_dep.display()),
        )?;
        check(Ok(head.clone()), Some(Ok(head.clone())))?;
        fs::write(root.join("src/helper.rs"), "other")?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        git_text_owned(&root, &["add", "src/helper.rs"])?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        let changed = capture(&root, target, &stderr, None)?;
        let different = check(Ok(head.clone()), Some(Ok(changed)))
            .err()
            .context("different test inputs accepted")?;
        assert_eq!(
            different.to_string(),
            "Cargo integration input src/helper.rs differs between head and base plus tests"
        );
        set_rule(target)?;
        let fewer = capture(&root, target, &stderr, tree)?;
        assert!(check(Ok(head.clone()), Some(Ok(fewer.clone()))).is_err());
        assert!(check(Ok(fewer), Some(Ok(head.clone()))).is_err());
        assert!(check(Ok(head), None).is_err());
        for names in [
            "tests/../docs/limit.txt",
            "tests/limit.rs ../../file",
            "tests/limit.rs .git/config",
            "tests/limit.rs docs/missing",
            r"tests/limit.rs docs/limit\ text",
            "tests/limit.rs /outside",
        ] {
            set_rule(names)?;
            assert!(capture(&root, target, &stderr, tree).is_err(), "{names}");
        }
        set_rule(target)?;
        for row in [
            String::new(),
            valid.repeat(2),
            valid.replace("0123456789abcdef", "42"),
            valid.replace(exe, "../other"),
            valid.replace("deps/limit", "deps/other"),
            valid.replace(target, "tests/other.rs"),
        ] {
            fs::write(&stderr, &row)?;
            assert!(capture(&root, target, &stderr, tree).is_err(), "{row}");
        }
        fs::write(&stderr, &valid)?;
        fs::remove_file(&dep)?;
        assert!(capture(&root, target, &stderr, tree).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join(target), &dep)?;
            assert!(capture(&root, target, &stderr, tree).is_err());
        }
        let missing: serde_json::Value =
            serde_json::from_slice(&fs::read(out.path().join("cargo-test-inputs.json"))?)?;
        assert_eq!(
            missing,
            serde_json::json!({"target": target,"inputs": null})
        );
        Ok(())
    }
}
