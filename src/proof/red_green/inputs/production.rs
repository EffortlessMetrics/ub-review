//! Integration harnesses link separate production targets. Test-looking paths
//! are not proof of isolation: a library may include fixtures as Rust or data.
//! Use local rustc dep-info for both builds and the actual staged transplant.

use super::{Inputs, regular_path, rule, verify_blobs};
use crate::git_text_owned;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Default)]
struct ProductionRoots {
    mandatory: BTreeSet<String>,
    conditional: BTreeSet<String>,
}

impl ProductionRoots {
    fn feature_gated(&mut self, path: String) {
        self.mandatory.remove(&path);
        self.conditional.insert(path);
    }

    fn witnessed(&self, found: &BTreeSet<String>) -> bool {
        self.mandatory.is_subset(found)
            && (!self.mandatory.is_empty() || !self.conditional.is_disjoint(found))
    }
}

fn production_roots(root: &Path, tree: &str) -> Result<ProductionRoots> {
    let manifest = git_text_owned(root, &["show", &format!("{tree}:Cargo.toml")])?;
    let manifest: toml::Value = toml::from_str(&manifest)?;
    let package = manifest
        .get("package")
        .context("expected a root Cargo package")?;
    let files = git_text_owned(
        root,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            tree,
            "--",
            "src/lib.rs",
            "src/main.rs",
            "src/bin",
            "build.rs",
        ],
    )?;
    // Generated inputs and a package build script require a separate
    // compiler witness. They must not silently disappear from this check.
    ensure!(
        package
            .get("build")
            .is_none_or(|v| v.as_bool() == Some(false))
            && (!files.split_terminator('\0').any(|p| p == "build.rs")
                || package.get("build").is_some()),
        "unsupported Cargo build script"
    );
    let mut roots = ProductionRoots::default();
    let automatic = |key: &str| package.get(key).and_then(toml::Value::as_bool) != Some(false);
    for path in files.split_terminator('\0') {
        if (path == "src/lib.rs" && automatic("autolib"))
            || (automatic("autobins")
                && (path == "src/main.rs"
                    || (path.starts_with("src/bin/")
                        && path.ends_with(".rs")
                        && (path.ends_with("/main.rs") || path.matches('/').count() == 2))))
        {
            roots.mandatory.insert(path.to_owned());
        }
    }
    for entry in manifest.get("lib").into_iter().chain(
        manifest
            .get("bin")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten(),
    ) {
        if let Some(path) = entry.get("path").and_then(toml::Value::as_str) {
            ensure!(
                path.starts_with("src/") && path.ends_with(".rs"),
                "nonstandard Cargo production target"
            );
            if entry.get("required-features").is_some() {
                roots.feature_gated(path.to_owned());
            } else {
                roots.mandatory.insert(path.to_owned());
            }
        } else if let Some(name) = entry.get("name").and_then(toml::Value::as_str)
            && entry.get("required-features").is_some()
        {
            roots.feature_gated(format!("src/bin/{name}.rs"));
            roots.feature_gated(format!("src/bin/{name}/main.rs"));
            if package.get("name").and_then(toml::Value::as_str) == Some(name) {
                roots.feature_gated("src/main.rs".to_owned());
            }
        }
    }
    Ok(roots)
}

pub(super) fn collect(root: &Path, tree: &str) -> Result<Inputs> {
    let root = root.canonicalize()?;
    let expected = production_roots(&root, tree)?;
    let mut found = BTreeSet::new();
    let mut production = Inputs::new();
    let mut bytes = 0_u64;
    // The harness dependency path was checked before reaching this directory.
    // Scan conservatively across local variants. Reusing a stale superset can
    // only withhold credit. Never record host paths or rustc environment lines.
    for (index, entry) in fs::read_dir(root.join("target/debug/deps"))?.enumerate() {
        ensure!(index < 16384, "too many Cargo dependency entries");
        let entry = entry?;
        let file = entry.path();
        if file.extension().is_none_or(|ext| ext != "d") {
            continue;
        }
        ensure!(entry.file_type()?.is_file(), "non-regular Cargo dep-info");
        bytes = bytes.saturating_add(entry.metadata()?.len());
        ensure!(bytes <= 32 * 1024 * 1024, "large Cargo dependency set");
        let (text, executable) = rule(&file)?;
        let first = text
            .split(' ')
            .next()
            .context("empty Cargo dependency rule")?;
        if Path::new(first).is_absolute() && !Path::new(first).starts_with(&root) {
            continue;
        }
        let source = regular_path(&root, first)?;
        let source = source.to_str().context("non-UTF8 Cargo dependency")?;
        // A library may use a nonstandard crate root and include a fixture
        // outside its package. Exempt only actual integration executables.
        if executable && source.starts_with("tests/") {
            continue;
        }
        found.insert(source.to_owned());
        for item in text.split(' ') {
            let path = regular_path(&root, item)?;
            let key = path.to_str().context("non-UTF8 Cargo input")?;
            production.insert(key.to_owned(), String::new());
        }
    }
    ensure!(
        expected.witnessed(&found),
        "missing Cargo production dependency evidence"
    );
    verify_blobs(&root, tree, &mut production)?;
    Ok(production)
}

pub(super) fn transplant(root: &Path, tree: &str, selection: &[u8]) -> Result<BTreeSet<String>> {
    let decision: serde_json::Value = serde_json::from_slice(selection)?;
    let base = decision["base"].as_str().context("missing base revision")?;
    ensure!(
        matches!(base.len(), 40 | 64) && base.bytes().all(|b| b.is_ascii_hexdigit()),
        "unpinned Cargo baseline"
    );
    let changed = git_text_owned(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            base,
            tree,
            "--",
        ],
    )?;
    let actual: BTreeSet<_> = changed.split_terminator('\0').map(str::to_owned).collect();
    let selected: BTreeSet<_> = decision["files"]
        .as_array()
        .context("missing file selection")?
        .iter()
        .filter(|row| row["mode"] != "excluded")
        .map(|row| {
            row["path"]
                .as_str()
                .map(str::to_owned)
                .context("missing selection path")
        })
        .collect::<Result<_>>()?;
    ensure!(actual == selected, "unaccounted Cargo test transplant");
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feature_gated_binary_counts_only_when_it_was_compiled() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        git_text_owned(root, &["init", "-q"])?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/main.rs"), "fn main() {}")?;
        fs::write(
            root.join("Cargo.toml"),
            r#"
            [package]
            name = "example"
            [features]
            default = ["cli"]
            cli = []
            [[bin]]
            name = "example"
            path = "src/main.rs"
            required-features = ["cli"]
        "#,
        )?;
        git_text_owned(root, &["add", "src", "Cargo.toml"])?;
        let tree = git_text_owned(root, &["write-tree"])?;
        let mut expected = production_roots(root, tree.trim())?;
        assert!(!expected.witnessed(&BTreeSet::new()));
        assert!(!expected.witnessed(&BTreeSet::from(["helper/src/lib.rs".to_owned()])));
        let cli = BTreeSet::from(["src/main.rs".to_owned()]);
        assert!(expected.witnessed(&cli));
        expected.mandatory.insert("src/lib.rs".to_owned());
        assert!(!expected.witnessed(&cli));
        assert!(expected.witnessed(&BTreeSet::from(["src/lib.rs".to_owned()])));
        Ok(())
    }
}
