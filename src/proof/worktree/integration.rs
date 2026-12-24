//! A named Cargo integration test can run without unrelated unit-test hunks.
//! Check the conventional test and fixture trees, including helpers that
//! were not listed in the admitted change (e.g. base-side branch edits).

use super::*;

pub(super) const ROOTS: [&str; 3] = ["tests", "test", "fixtures"];

pub(super) fn in_tree(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(dir, _)| ROOTS.contains(&dir))
}

/// Refuse unconventional support paths rather than silently omitting an
/// input that the ordinary patch builder would have selected.
pub(super) fn supports(diff: &DiffContext) -> bool {
    diff.changed_files.iter().all(|path| {
        in_tree(path)
            || (!is_base_plus_tests_whole_file_path(path)
                && (is_source_path(path) || is_doc_path(path) || is_workflow_tooling_path(path)))
    })
}

fn conventional_targets(root: &Path, revision: &str) -> Result<()> {
    let source = git_show_content(root, revision, "Cargo.toml")
        .context("read package manifest for Cargo integration proof")?;
    let manifest: toml::Value = toml::from_str(&source)?;
    let package = manifest
        .get("package")
        .context("expected a root Cargo package")?;
    let explicit = manifest.get("lib").into_iter().chain(
        manifest
            .get("bin")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten(),
    );
    let paths = explicit
        .filter_map(|target| target.get("path"))
        .chain(package.get("build"))
        .filter_map(toml::Value::as_str);
    for path in paths {
        if path != "build.rs" && (!path.starts_with("src/") || !is_repo_relative_path(path)) {
            bail!("nonstandard production path {path} prevents a test-tree-only proof");
        }
    }
    Ok(())
}

pub(super) fn verify(root: &Path, base: &Path, diff: &DiffContext, target: &str) -> Result<()> {
    let oid = git_text_owned(
        root,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", diff.head),
        ],
    )?;
    let head = oid.trim();
    conventional_targets(root, head)?;
    conventional_targets(root, &diff.base)?;
    let mut args = vec!["ls-tree", "-r", "-z", head, "--"];
    args.extend(ROOTS);
    let tree = git_text_owned(root, &args)?;
    let mut files = Vec::new();
    for record in tree.split_terminator('\0') {
        let (info, path) = record.split_once('\t').context("invalid test tree row")?;
        let (mode, blob) = info
            .split_once(" blob ")
            .context("unsupported nested test repository")?;
        if !matches!(mode, "100644" | "100755")
            || !in_tree(path)
            || !is_repo_relative_path(path)
            || path.contains('\u{fffd}')
        {
            bail!("expected regular Cargo test support files");
        }
        files.push((path, blob));
    }
    if !files.iter().any(|(path, _)| *path == target) {
        bail!("missing committed Cargo integration test {target}");
    }
    for checkout in [root, base] {
        let mut tracked = vec![
            "diff",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            head,
            "--",
        ];
        tracked.extend(ROOTS);
        git_text_owned(checkout, &tracked)
            .context("integration support index differs from reviewed tree")?;
        let mut untracked = vec!["ls-files", "-z", "--others", "--"];
        untracked.extend(ROOTS);
        if !git_text_owned(checkout, &untracked)?.is_empty() {
            bail!("untracked integration support file");
        }
        // Compare raw blobs, even when Git filters or index flags would
        // hide a worktree edit. Do not follow a directory link outside.
        for chunk in files.chunks(64) {
            let mut hashes = vec!["hash-object", "--no-filters", "--"];
            for &(path, _) in chunk {
                let file = checkout.join(path);
                for parent in file.ancestors().skip(1).take_while(|dir| *dir != checkout) {
                    if !parent.symlink_metadata()?.is_dir() {
                        bail!("unsupported integration support path {path}");
                    }
                }
                if !file.symlink_metadata()?.is_file() {
                    bail!("unsupported integration support file {path}");
                }
                hashes.push(path);
            }
            let actual = git_text_owned(checkout, &hashes)?;
            if !actual.lines().eq(chunk.iter().map(|(_, blob)| *blob)) {
                bail!("Cargo integration test tree differs from the reviewed file contents");
            }
        }
    }
    for &(path, _) in &files {
        if path.ends_with(".rs") {
            let code = fs::read_to_string(root.join(path))?;
            let compact = code.split_whitespace().collect::<String>();
            for (start, end) in [("#[path=", ']'), ("include!(", ')')] {
                if compact.split(start).skip(1).any(|rest| {
                    rest.split(end)
                        .next()
                        .is_some_and(|value| value.contains(".."))
                }) {
                    bail!("external Rust test helper in {path} requires the general patch");
                }
            }
        }
    }
    Ok(())
}
