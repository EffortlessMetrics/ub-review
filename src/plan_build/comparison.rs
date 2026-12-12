//! Read raw path records and the patch in a single Git comparison. Paths
//! cannot be recovered from the display format without losing information.

use anyhow::{Context, Result, ensure};
use std::path::Path;

use super::{checked_output, git_output, git_text};

pub(super) fn read(root: &Path, base: &str, head: &str) -> Result<(Vec<String>, String)> {
    let range = format!("{base}...{head}");
    let flags = [
        "diff",
        "--raw",
        "-z",
        "--patch",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
        "--no-relative",
        "--end-of-options",
    ];
    let mut args = flags.to_vec();
    args.extend([range.as_str(), "--"]);
    let mut output = git_output(root, &args)?;
    if !output.status.success() && requires_endpoint_diff(root, base, head)? {
        args.truncate(flags.len());
        args.extend([base, head, "--"]);
        output = git_output(root, &args)?;
    }
    let bytes = checked_output(output, &args)?;
    let raw = String::from_utf8(bytes)
        .context("Git paths and patch must be UTF-8 to preserve exact review identity")?;
    split_diff(raw)
}

fn requires_endpoint_diff(root: &Path, base: &str, head: &str) -> Result<bool> {
    let merge_base = git_output(root, &["merge-base", "--", base, head])?;
    if let Some(code @ (0 | 1)) = merge_base.status.code() {
        return Ok(code == 1); // unrelated commit histories
    }
    // A tree paired with another tree or a commit has no merge base.
    // Invalid revisions must still report the original comparison failure.
    let kind = |rev: &str| {
        git_text(root, &["cat-file", "-t", "--", &format!("{rev}^{{}}")])
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    };
    Ok(matches!(
        (kind(base).as_str(), kind(head).as_str()),
        ("tree", "tree" | "commit") | ("commit", "tree")
    ))
}

/// Git's patch-with-raw format has NUL-terminated metadata and path fields,
/// an empty field, then the ordinary patch. Copies and renames have a second
/// path. Like `--name-only -z`, keep the destination in that case.
fn split_diff(mut raw: String) -> Result<(Vec<String>, String)> {
    if raw.is_empty() {
        return Ok((Vec::new(), raw));
    }
    let (records, patch) = raw
        .split_once("\0\0")
        .context("missing Git raw diff separator")?;
    ensure!(!patch.is_empty(), "missing patch for nonempty Git diff");
    let mut fields = records.split('\0');
    let mut changed_files = Vec::new();
    while let Some(header) = fields.next() {
        let status = header
            .strip_prefix(':')
            .and_then(|meta| meta.split_ascii_whitespace().nth(4))
            .context("invalid Git raw diff header")?;
        let mut path = fields.next().context("missing Git raw path")?;
        if status.starts_with(['R', 'C']) {
            path = fields.next().context("missing Git move destination")?;
        }
        ensure!(!path.is_empty(), "empty Git raw path");
        changed_files.push(path.to_owned());
    }
    // Reuse the allocation for the patch, which typically dominates this buffer.
    raw.drain(..records.len() + 2);
    Ok((changed_files, raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_requires_unrelated_histories_or_tree_endpoints() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        git_text(root, &["init", "-q"])?;
        git_text(root, &["config", "user.email", "fixture@example.invalid"])?;
        git_text(root, &["config", "user.name", "Fixture"])?;
        git_text(root, &["commit", "--allow-empty", "-qm", "root"])?;
        let other = git_text(root, &["commit-tree", "HEAD^{tree}", "-m", "other"])?;
        std::fs::write(root.join("added"), "new\n")?;
        git_text(root, &["add", "added"])?;
        git_text(root, &["commit", "-qm", "next"])?;

        let expected = read(root, "HEAD~1", "HEAD")?;
        assert_eq!(expected.0, ["added"]);
        assert!(!requires_endpoint_diff(root, "HEAD~1", "HEAD")?);
        assert!(!requires_endpoint_diff(root, "missing", "HEAD")?);
        assert!(!requires_endpoint_diff(root, "HEAD^{tree}", "missing")?);
        for (base, head) in [
            (other.trim(), "HEAD"),
            ("HEAD~1^{tree}", "HEAD"),
            ("HEAD~1", "HEAD^{tree}"),
            ("HEAD~1^{tree}", "HEAD^{tree}"),
        ] {
            assert!(
                requires_endpoint_diff(root, base, head)?,
                "{base} and {head}"
            );
            assert_eq!(read(root, base, head)?, expected);
        }
        let error = read(root, "missing", "HEAD")
            .err()
            .context("invalid base accepted")?;
        assert!(error.to_string().contains("missing...HEAD"));
        // A broken Git configuration on related histories must preserve the
        // range failure. Never admit an empty patch or retry another delta.
        git_text(root, &["config", "diff.algorithm", "invalid"])?;
        let error = read(root, "HEAD~1", "HEAD")
            .err()
            .context("broken diff accepted")?;
        assert!(error.to_string().contains("HEAD~1...HEAD"));
        assert!(error.to_string().contains("diff.algorithm"));
        Ok(())
    }

    #[test]
    fn raw_records_require_a_complete_comparison() -> Result<()> {
        let rename = ":100644 100644 1234567 1234567 R100";
        for partial in [
            "not a diff",
            "100644 100644 1234567 1234567 M\0name\0\0patch",
            "bad\0file\0\0patch",
            &format!("{rename}\0old\0\0patch"),
            &format!("{rename}\0old\0new\0\0"),
        ] {
            assert!(split_diff(partial.to_owned()).is_err(), "{partial:?}");
        }
        let (names, patch) = split_diff(format!(
            "{rename}\0old\0new\0:100644 100644 1111111 1111111 C100\0:src\0 copy \0\0patch\n"
        ))?;
        assert_eq!(names, ["new", " copy "]);
        assert_eq!(patch, "patch\n");
        Ok(())
    }
}
