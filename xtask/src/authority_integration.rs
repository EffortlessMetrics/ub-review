//! Retain #962's offline pilot only after the build and verifier inputs
//! are independently joined to the checkout that requested it.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{git_bytes, reject_extra_args};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn source(root: &Path) -> Result<Value> {
    let git = |args: &[&str]| git_bytes(root, &[&["--no-replace-objects"][..], args].concat());
    let checkout = String::from_utf8(git(&["rev-parse", "--show-toplevel"])?)?;
    ensure!(
        Path::new(checkout.trim_end()).canonicalize()? == root.canonicalize()?,
        "authority command must run at the selected checkout root"
    );
    // Do not label a hidden worktree change clean. A diagnostic run may
    // proceed but cannot populate a clean build or qualify a revision.
    let visible = git(&["ls-files", "-v", "-z"])?
        .split(|byte| *byte == 0)
        .all(|line| line.is_empty() || line.starts_with(b"H "));
    let clean = visible
        && env::var_os("GIT_INDEX_FILE").is_none()
        && git(&["status", "--porcelain", "-z", "--untracked-files=all"])?.is_empty();
    let commit = String::from_utf8(git(&["rev-parse", "HEAD"])?)?;
    let tree = String::from_utf8(git(&["rev-parse", "HEAD^{tree}"])?)?;
    Ok(json!({"commit":commit.trim(), "tree":tree.trim(), "clean":clean}))
}

fn build_key(root: &Path, before: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"ub-review.authority-build.v1\0");
    hash.update(root.canonicalize()?.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(serde_json::to_vec(before)?);
    Ok(format!("{:x}", hash.finalize()))
}

// The same relative Cargo inputs in another worktree may be older than
// the existing build. Give each source its own target and intermediate
// artifacts on the operator's selected volume. A repeat uses the warm build.
fn target_directory(root: &Path, key: &str) -> Result<PathBuf> {
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version=1",
        ])
        .output()?;
    ensure!(output.status.success(), "cargo metadata failed");
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let parent = metadata["target_directory"]
        .as_str()
        .context("missing Cargo target")?;
    Ok(Path::new(parent).join("authority-integration").join(key))
}

fn engine_path(messages: &[u8], target: &Path) -> Result<PathBuf> {
    let mut binary = None;
    let mut complete = false;
    for line in messages.split(|b| *b == b'\n') {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if record["reason"] == "build-finished" {
            complete = record["success"] == true;
            break;
        }
        if record["reason"] == "compiler-artifact"
            && record["target"]["kind"] == json!(["bin"])
            && record["target"]["name"] == "ub-review"
            && record["profile"]["test"] == false
        {
            let path = Path::new(
                record["executable"]
                    .as_str()
                    .context("missing CLI executable")?,
            )
            .canonicalize()?;
            ensure!(
                path.starts_with(target.canonicalize()?) && binary.is_none(),
                "foreign or ambiguous CLI artifact"
            );
            binary = Some(path);
        }
    }
    ensure!(complete, "missing completed Cargo build");
    binary.context("missing CLI build record")
}

fn verify_inputs(
    root: &Path,
    receipt: &Value,
    invocation: &Value,
    engine: &Path,
    key: &str,
    receipt_hash: &str,
) -> Result<()> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(engine)?, &mut hash)?;
    ensure!(
        invocation["build_key"] == key
            && invocation["engine_sha256"] == format!("{:x}", hash.finalize())
            && invocation["receipt_sha256"] == receipt_hash,
        "integration invocation differs from the selected build or receipt"
    );
    let mut expected = serde_json::Map::new();
    for name in [
        "test-task-projections.py",
        "reconcile-task-projections.py",
        "verify-bun-review-artifacts.py",
        "reconcile-publication-boundaries.py",
        "reconcile-publication-boundaries-core.py",
    ] {
        let hash = digest(&fs::read(root.join("scripts").join(name))?);
        expected.insert(name.to_owned(), Value::String(hash));
    }
    ensure!(
        receipt["verifiers"] == Value::Object(expected)
            && receipt["incident_manifest_sha256"]
                == digest(&fs::read(
                    root.join("fixtures/authority-incidents/manifest.json")
                )?),
        "integration verifier inputs differ from this checkout"
    );
    Ok(())
}

pub(super) fn run(root: &Path, mut args: impl Iterator<Item = String>) -> Result<()> {
    const USAGE: &str = "usage: cargo xtask authority-integration --out <new directory>";
    if args.next().as_deref() != Some("--out") {
        bail!(USAGE);
    }
    let out = root.join(args.next().context(USAGE)?);
    reject_extra_args(args)?;
    if out.try_exists()? {
        bail!("choose a new authority integration directory");
    }
    let before = source(root)?;
    let key = build_key(root, &before)?;
    let target = target_directory(root, &key)?;
    fs::create_dir_all(out.parent().context("missing output parent")?)?;
    let result = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .env("UB_REVIEW_AUTHORITY_INTEGRATION_OUT", &out)
        .env("UB_REVIEW_AUTHORITY_BUILD", &key)
        .env("CARGO_BUILD_BUILD_DIR", &target)
        .args(["test", "--target-dir"])
        .arg(&target)
        .args([
            "--locked",
            "--offline",
            "--message-format=json-render-diagnostics",
            "-p",
            "ub-review",
            "--test",
            "authority_integration",
            "--",
            "verify_candidate_and_merge_authority_offline",
            "--exact",
        ])
        .output()?;
    if !result.status.success() {
        for line in result
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.starts_with(b"{"))
        {
            eprintln!("{}", String::from_utf8_lossy(line));
        }
        bail!(
            "authority integration failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let engine = engine_path(&result.stdout, &target)?;
    let bytes = fs::read(out.join("authority_integration_receipt.json"))?;
    let invocation = fs::read(out.join("invocation.json"))?;
    let receipt_hash = digest(&bytes);
    verify_inputs(
        root,
        &serde_json::from_slice(&bytes)?,
        &serde_json::from_slice(&invocation)?,
        &engine,
        &key,
        &receipt_hash,
    )?;
    let after = source(root)?;
    if before["commit"] != after["commit"] || before["tree"] != after["tree"] {
        bail!("workspace revision changed during authority integration");
    }
    let source_record = json!({
        "schema":"ub-review.authority_integration_source.v1", "authority":"shadow-only",
        "before":before, "after":after, "build_key":key,
        "invocation_sha256":digest(&invocation),
        "receipt_sha256":receipt_hash
    });
    fs::write(
        out.join("source.json"),
        serde_json::to_vec_pretty(&source_record)?,
    )?;
    if before["clean"] != true || after["clean"] != true {
        eprintln!(
            "The working tree contains changes. This exercise does not qualify the recorded commit."
        );
    }
    println!(
        "Offline shadow integration receipt at {}",
        out.join("authority_integration_receipt.json").display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_a_target_cannot_join_another_worktree_or_revision() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let before = json!({"commit":"a","tree":"t","clean":true});
        let key = build_key(root, &before)?;
        assert_eq!(key, build_key(&root.join("."), &before)?);
        assert_ne!(key, build_key(&root.join("src"), &before)?);
        for (field, change) in [
            ("tree", json!("u")),
            ("commit", json!("b")),
            ("clean", json!(false)),
        ] {
            let mut after = before.clone();
            after[field] = change;
            assert_ne!(key, build_key(root, &after)?, "{field}");
        }
        Ok(())
    }

    #[test]
    fn require_one_selected_executable_and_completed_build() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = root.join("Cargo.toml").canonicalize()?;
        let artifact = json!({"reason":"compiler-artifact", "target":{"name":"ub-review","kind":["bin"]},
            "profile":{"test":false},"executable":file});
        let done = json!({"reason":"build-finished","success":true});
        let complete = format!("{artifact}\n{done}\n");
        assert_eq!(engine_path(complete.as_bytes(), root)?, file);
        for messages in [
            format!("{artifact}"),
            format!("{done}\n{artifact}"),
            format!("{artifact}\n{artifact}\n{done}"),
            complete.replace("true", "false"),
            complete.replace("ub-review", "xtask-only"),
            complete.replace("\"test\":false", "\"test\":true"),
        ] {
            assert!(engine_path(messages.as_bytes(), root).is_err());
        }
        assert!(engine_path(complete.as_bytes(), &root.join("src")).is_err());
        Ok(())
    }

    #[test]
    fn reject_a_receipt_from_another_cli_or_reader() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .context("checkout")?;
        let cli = root.join("Cargo.toml");
        let actual = digest(&fs::read(&cli)?);
        let mut receipt = json!({"incident_manifest_sha256":digest(&fs::read(root.join("fixtures/authority-incidents/manifest.json"))?)});
        for name in [
            "reconcile-publication-boundaries.py",
            "reconcile-publication-boundaries-core.py",
            "reconcile-task-projections.py",
            "test-task-projections.py",
            "verify-bun-review-artifacts.py",
        ] {
            receipt["verifiers"][name] = json!(digest(&fs::read(root.join("scripts").join(name))?));
        }
        let invocation =
            json!({"build_key":"selected","engine_sha256":actual,"receipt_sha256":"ok"});
        let check =
            |record: &Value, run: &Value| verify_inputs(root, record, run, &cli, "selected", "ok");
        check(&receipt, &invocation)?;
        for field in ["build_key", "engine_sha256", "receipt_sha256"] {
            let mut other = invocation.clone();
            other[field] = json!("stale");
            assert!(check(&receipt, &other).is_err(), "{field}");
        }
        for name in receipt["verifiers"]
            .as_object()
            .context("verifiers")?
            .keys()
        {
            let mut other = receipt.clone();
            other["verifiers"][name] = json!("stale");
            assert!(check(&other, &invocation).is_err(), "{name}");
        }
        receipt["incident_manifest_sha256"] = json!("stale");
        assert!(check(&receipt, &invocation).is_err());
        Ok(())
    }
}
