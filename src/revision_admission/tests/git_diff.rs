//! Review the exact names returned by Git even when interactive formatting
//! or the worktree changes between admission and sensor execution.

use anyhow::{Context, Result};
use std::fs;

use super::{commit_file, git, init_repo};
use crate::{DiffContext, changed_paths_for_tokmd_context};

#[test]
fn changed_paths_match_git_names_with_quoting_and_renames() -> Result<()> {
    let repo = init_repo()?;
    let root = repo.root();
    let paths = [
        "plain.rs",
        "space name.rs",
        "café.rs",
        #[cfg(unix)]
        " leading and trailing.rs ",
        #[cfg(unix)]
        "tab\tname.rs",
        #[cfg(unix)]
        "two\nlines.rs",
        #[cfg(unix)]
        "quote\"name.rs",
    ];
    for path in paths {
        fs::write(root.join(path), "// before\n")?;
    }
    fs::write(root.join("old name.rs"), "// rename\n")?;
    fs::write(root.join("deleted.rs"), "// delete\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "base"])?;
    for path in paths {
        fs::write(root.join(path), "// after\n")?;
    }
    #[cfg(unix)]
    let destination = "new\t雪.rs";
    #[cfg(not(unix))]
    let destination = "new 雪.rs";
    git(&repo, &["mv", "old name.rs", destination])?;
    fs::remove_file(root.join("deleted.rs"))?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "head"])?;
    let mut expected = paths.to_vec();
    expected.extend(["deleted.rs", destination]);
    expected.sort_unstable();
    git(&repo, &["config", "diff.renames", "true"])?;
    for quote in ["true", "false"] {
        git(&repo, &["config", "core.quotePath", quote])?;
        let names = git(&repo, &["diff", "--name-only", "-z", "HEAD~1...HEAD", "--"])?;
        assert_eq!(names.split_terminator('\0').collect::<Vec<_>>(), expected);
        let diff = DiffContext::from_git(root, "HEAD~1", "HEAD")?;
        assert_eq!(diff.changed_files, expected, "core.quotePath={quote}");
        assert_eq!(
            diff.patch,
            git(
                &repo,
                &[
                    "diff",
                    "--ignore-submodules=none",
                    "--patch",
                    "HEAD~1...HEAD",
                    "--"
                ]
            )?
        );
        let trees = DiffContext::from_git(root, "HEAD~1^{tree}", "HEAD^{tree}")?;
        assert_eq!(trees.changed_files, diff.changed_files);
        assert_eq!(trees.patch, diff.patch);
        let mut plan = crate::tests::test_plan(Vec::new());
        plan.changed_files = diff.changed_files;
        plan.head = "no-longer-a-ref".to_owned();
        let present: Vec<_> = expected
            .iter()
            .copied()
            .filter(|path| *path != "deleted.rs")
            .collect();
        assert_eq!(changed_paths_for_tokmd_context(root, &plan), present);
    }
    Ok(())
}

#[test]
fn gitlinks_stay_visible_under_ignored_submodule_defaults() -> Result<()> {
    let repo = init_repo()?;
    let base = commit_file(&repo, "file", "base\n", "base")?;
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{base},embedded"),
        ],
    )?;
    git(&repo, &["commit", "-qm", "record gitlink"])?;
    git(&repo, &["config", "diff.ignoreSubmodules", "all"])?;
    for (base, head) in [("HEAD~1", "HEAD"), ("HEAD~1^{tree}", "HEAD^{tree}")] {
        let diff = DiffContext::from_git(repo.root(), base, head)?;
        assert_eq!(diff.changed_files, ["embedded"]);
        assert!(diff.patch.contains("Subproject commit "));
    }
    Ok(())
}

#[test]
fn non_utf8_patch_cannot_be_admitted_as_lossy_text() -> Result<()> {
    let repo = init_repo()?;
    commit_file(&repo, "file", "base\n", "base")?;
    fs::write(repo.root().join("file"), b"non-UTF8 \xff\n")?;
    git(&repo, &["commit", "-qam", "non-UTF8 text"])?;
    let error = DiffContext::from_git(repo.root(), "HEAD~1", "HEAD")
        .err()
        .context("lossy patch accepted")?;
    assert!(format!("{error:#}").contains("UTF-8"), "{error:#}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn invalid_utf8_names_cannot_collapse_to_replacement_characters() -> Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let repo = init_repo()?;
    commit_file(&repo, "file", "base\n", "base")?;
    for name in [b"file-\xff", b"file-\xfe"] {
        fs::write(repo.root().join(OsStr::from_bytes(name)), "data")?;
    }
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "non-UTF8 names"])?;
    let error = DiffContext::from_git(repo.root(), "HEAD~1", "HEAD")
        .err()
        .context("ambiguous paths accepted")?;
    assert!(format!("{error:#}").contains("UTF-8"), "{error:#}");
    Ok(())
}

#[test]
fn tokmd_uses_only_present_planned_files_and_bounds_positional_arguments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut plan = crate::tests::test_plan(Vec::new());
    plan.changed_files = vec!["missing".to_owned(), "--output".to_owned()];
    fs::write(dir.path().join("--output"), "option-shaped path")?;
    for index in 1..=42 {
        let name = format!("file-{index}");
        fs::write(dir.path().join(&name), "data")?;
        plan.changed_files.push(name);
    }
    let paths = changed_paths_for_tokmd_context(dir.path(), &plan);
    assert_eq!(paths.len(), 40);
    assert_eq!(paths[0], "./--output");
    assert_eq!(paths[39], "file-39");
    Ok(())
}
