//! Integration harnesses link separate production targets. Test-looking paths
//! are not proof of isolation: a library may include fixtures as Rust or data.
//! Use local rustc dep-info for both builds and the actual staged transplant.

use super::{CargoOutput, Inputs, regular_path, rule, verify_blobs};
use crate::git_text_owned;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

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

    fn includes(&self, source: &str) -> bool {
        self.mandatory.contains(source) || self.conditional.contains(source)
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
        ],
    )?;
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
    // autobins controls discovery. Explicit name-only declarations
    // still resolve to a conventional file with autobins = false.
    let tracked = files.split_terminator('\0').collect::<BTreeSet<_>>();
    let bins = manifest
        .get("bin")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| (entry, false));
    for (entry, lib) in manifest
        .get("lib")
        .into_iter()
        .map(|entry| (entry, true))
        .chain(bins)
    {
        let path = if let Some(path) = entry.get("path").and_then(toml::Value::as_str) {
            ensure!(
                path.starts_with("src/")
                    && path.ends_with(".rs")
                    && Path::new(path)
                        .components()
                        .all(|p| matches!(p, std::path::Component::Normal(_))),
                "nonstandard Cargo production target"
            );
            Path::new(path)
                .components()
                .collect::<PathBuf>()
                .to_str()
                .context("invalid Cargo target")?
                .to_owned()
        } else if lib {
            "src/lib.rs".to_owned()
        } else {
            let name = entry
                .get("name")
                .and_then(toml::Value::as_str)
                .context("missing Cargo binary name")?;
            let mut paths = vec![
                format!("src/bin/{name}.rs"),
                format!("src/bin/{name}/main.rs"),
            ];
            if package.get("name").and_then(toml::Value::as_str) == Some(name) {
                paths.push("src/main.rs".to_owned());
            }
            let mut matches = paths.into_iter().filter(|p| tracked.contains(p.as_str()));
            let resolved = matches.next().context("unresolved Cargo binary")?;
            ensure!(matches.next().is_none(), "ambiguous Cargo binary");
            resolved
        };
        if entry.get("required-features").is_some() {
            roots.feature_gated(path);
        } else {
            roots.mandatory.insert(path);
        }
    }
    Ok(roots)
}

// rustc dep-info does not include Cargo's feature and target selection.
// Locate package manifests from the pinned tree, not a possibly refreshed
// index. A path dependency under fixtures/ or tests/ is still production.
fn bind_manifests(
    root: &Path,
    tree: &str,
    sources: &BTreeSet<String>,
    inputs: &mut Inputs,
) -> Result<BTreeSet<PathBuf>> {
    let config = ["Cargo.lock", ".cargo/config", ".cargo/config.toml"];
    let mut candidates = BTreeSet::from(config.map(PathBuf::from));
    for source in sources {
        for parent in Path::new(source).ancestors().skip(1) {
            for name in ["Cargo.toml", "build.rs"] {
                candidates.insert(parent.join(name));
            }
        }
    }
    let candidates: Vec<_> = candidates.into_iter().collect();
    let mut tracked = BTreeSet::new();
    for paths in candidates.chunks(64) {
        let mut args = vec![
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            "--name-only",
            tree,
            "--",
        ];
        for path in paths {
            args.push(path.to_str().context("non-UTF8 manifest path")?);
        }
        let files = git_text_owned(root, &args)?;
        tracked.extend(files.split_terminator('\0').map(str::to_owned));
    }
    ensure!(tracked.contains("Cargo.toml"), "missing root manifest");
    for name in config {
        if tracked.contains(name) {
            regular_path(root, name)?;
            inputs.insert(name.to_owned(), String::new());
        } else {
            ensure!(
                !root.join(name).try_exists()?,
                "untracked Cargo selection input"
            );
        }
    }
    let mut libraries = BTreeSet::new();
    let mut bytes = 0_u64;
    for name in tracked
        .iter()
        .filter(|name| Path::new(name).ends_with("Cargo.toml"))
    {
        let path = regular_path(root, name)?;
        let file = root.join(&path);
        bytes = bytes.saturating_add(file.metadata()?.len());
        ensure!(bytes <= 4 * 1024 * 1024, "large local Cargo manifests");
        let manifest: toml::Value = toml::from_str(&fs::read_to_string(&file)?)?;
        if let Some(package) = manifest.get("package") {
            if name != "Cargo.toml" {
                let lib = manifest
                    .get("lib")
                    .and_then(|lib| lib.get("path"))
                    .and_then(toml::Value::as_str)
                    .unwrap_or("src/lib.rs");
                // Do not infer ownership for a target outside its package.
                if Path::new(lib).components().all(|component| {
                    matches!(
                        component,
                        std::path::Component::CurDir | std::path::Component::Normal(_)
                    )
                }) {
                    libraries.insert(path.with_file_name(lib));
                }
            }
            let script = path.with_file_name("build.rs");
            // Build scripts can read unlisted files. A disabled script is
            // harmless, but a generated compiler input needs its own proof.
            ensure!(
                match package.get("build") {
                    Some(value) => value.as_bool() == Some(false),
                    None =>
                        !tracked.contains(script.to_str().context("invalid build script path")?)
                            && !root.join(script).try_exists()?,
                },
                "unsupported Cargo build script"
            );
        }
        inputs.insert(name.clone(), String::new());
    }
    Ok(libraries)
}

pub(super) fn collect(root: &Path, tree: &str, harness: &mut Inputs) -> Result<Inputs> {
    let root = root.canonicalize()?;
    let expected = production_roots(&root, tree)?;
    let mut found = BTreeSet::new();
    let mut production = Inputs::new();
    let mut auxiliary = BTreeSet::new();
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
        let (text, output) = rule(&file)?;
        if output == CargoOutput::EmptyCheck {
            continue;
        }
        let first = text
            .split(' ')
            .next()
            .context("empty Cargo dependency rule")?;
        if Path::new(first).is_absolute() && !Path::new(first).starts_with(&root) {
            continue;
        }
        let source = regular_path(&root, first)?;
        let source = source.to_str().context("non-UTF8 Cargo dependency")?;
        // A warm target can also contain another workspace executable
        // (e.g. cargo xtask). It cannot be linked into this test as a
        // library. Keep every declared root binary, and never decide
        // library ownership by a test-looking source path alone.
        if output == CargoOutput::Executable && !expected.includes(source) {
            ensure!(
                !source.starts_with("src/"),
                "unresolved root executable {source}"
            );
            continue;
        }
        found.insert(source.to_owned());
        for item in text.split(' ') {
            let path = regular_path(&root, item)?;
            let key = path.to_str().context("non-UTF8 Cargo input")?;
            production.insert(key.to_owned(), String::new());
            // Cargo can link a dev-dependency directly or transitively into
            // the integration executable without listing it in that .d file.
            // Without a richer link graph only root targets are known subjects.
            if !expected.includes(source) {
                auxiliary.insert(key.to_owned());
            }
        }
    }
    ensure!(
        expected.witnessed(&found),
        "missing Cargo production dependency evidence"
    );
    let mut selection = Inputs::new();
    let libraries = bind_manifests(&root, tree, &found, &mut selection)?;
    for source in &found {
        ensure!(
            expected.includes(source) || libraries.contains(Path::new(source)),
            "unresolved Cargo package for local target {source}"
        );
    }
    auxiliary.extend(selection.keys().cloned());
    production.extend(selection);
    verify_blobs(&root, tree, &mut production)?;
    // The reader can see nested package paths, but not which crate
    // included a shared file. Bind all such paths on both sides, including
    // root-only data reads under a local dependency's package directory.
    let packages: BTreeSet<_> = production
        .keys()
        .filter_map(|key| key.strip_suffix("/Cargo.toml").map(Path::new))
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    for (key, value) in &production {
        let in_package = Path::new(key)
            .ancestors()
            .skip(1)
            .any(|dir| packages.contains(dir));
        if (auxiliary.contains(key) || in_package)
            && let Some(original) = harness.insert(key.clone(), value.clone())
        {
            ensure!(original == *value, "Cargo input changed during capture");
        }
    }
    Ok(production)
}

pub(super) fn transplant(
    root: &Path,
    tree: &str,
    selection: &[u8],
    harness: &Inputs,
) -> Result<BTreeSet<String>> {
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
    if let Some(module) = decision.get("cargo_test_module") {
        let path = module.as_str().context("invalid Cargo module scope")?;
        super::require_module(path, &actual, harness)?;
    }
    // Also refuse newly introduced or removed packages, including those
    // whose explicit target path lies outside their package directory.
    ensure!(
        !actual
            .iter()
            .any(|path| Path::new(path).ends_with("Cargo.toml")),
        "test transplant changes Cargo package selection"
    );
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_dependencies_bind_their_selection_and_refuse_unobserved_build_inputs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        git_text_owned(root, &["init", "-q"])?;
        fs::create_dir_all(root.join("fixtures/helper/src"))?;
        fs::write(root.join("Cargo.toml"), "[package]\nname='example'\n")?;
        let name = "fixtures/helper/Cargo.toml";
        let script = root.join("fixtures/helper/build.rs");
        let sources = BTreeSet::from(["fixtures/helper/src/lib.rs".to_owned()]);
        let read = || -> Result<Inputs> {
            git_text_owned(root, &["add", "fixtures", "Cargo.toml"])?;
            let tree = git_text_owned(root, &["write-tree"])?;
            let mut inputs = Inputs::new();
            bind_manifests(root, tree.trim(), &sources, &mut inputs)?;
            verify_blobs(root, tree.trim(), &mut inputs)?;
            Ok(inputs)
        };
        fs::write(root.join(name), "[package]\nname='helper'\n")?;
        let before = read()?;
        assert!(before.contains_key("Cargo.toml"));
        fs::write(
            root.join(name),
            "[package]\nname='helper'\n[features]\ndefault=['low']\nlow=[]\n",
        )?;
        let after = read()?;
        assert!(after.contains_key(name));
        assert_ne!(before[name], after[name]);
        fs::write(&script, "fn main() {}")?;
        assert!(read().is_err());
        fs::write(root.join(name), "[package]\nname='helper'\nbuild=false\n")?;
        read()?;
        fs::remove_file(script)?;
        fs::write(
            root.join(name),
            "[package]\nname='helper'\nbuild='generate.rs'\n",
        )?;
        assert!(read().is_err());
        Ok(())
    }

    #[test]
    fn named_binaries_are_mandatory_even_when_discovery_is_disabled() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        git_text_owned(root, &["init", "-q"])?;
        fs::create_dir_all(root.join("src/bin/second"))?;
        fs::write(root.join("src/lib.rs"), "")?;
        for path in ["src/main.rs", "src/bin/second/main.rs", "src/bin/third.rs"] {
            fs::write(root.join(path), "fn main() {}")?;
        }
        for spelling in ["", "path='src/./main.rs'", "path='src/main.rs'"] {
            fs::write(
                root.join("Cargo.toml"),
                format!(
                    "[package]\nname='example'\nautobins=false\n[[bin]]\nname='example'\n{spelling}\n[[bin]]\nname='second'\n[[bin]]\nname='third'\n"
                ),
            )?;
            git_text_owned(root, &["add", "src", "Cargo.toml"])?;
            let tree = git_text_owned(root, &["write-tree"])?;
            let roots = production_roots(root, tree.trim())?;
            let mut seen = BTreeSet::from(
                ["src/lib.rs", "src/bin/second/main.rs", "src/bin/third.rs"].map(str::to_owned),
            );
            assert!(!roots.witnessed(&seen));
            seen.insert("src/main.rs".to_owned());
            assert!(roots.witnessed(&seen));
        }
        Ok(())
    }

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
