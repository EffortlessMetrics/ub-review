//! Base+tests proof worktree preparation and cleanup.
//!
//! The base+tests worktree is the red/green discriminator: the PR's test
//! changes are applied on top of the base commit *without* its production
//! changes, so a passing base run means the new tests do not pin the change.
//! Selecting whole files by path prefix cannot express that for Rust, whose
//! unit tests live in a `#[cfg(test)] mod tests` block inside the production
//! file, so the patch is assembled from hunk-level classification instead
//! (see [`rust_test_regions()`] and [`crate::proof::patch_split`]).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{red_green::CargoWitness, rust_test_regions::file_blocks};
use crate::*;

mod integration;

pub(crate) const BASE_PLUS_TESTS_SELECTION_SCHEMA: &str = "ub-review.base_plus_tests_selection.v1";

/// What the base+tests patch builder decided about one changed file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BasePlusTestsFileSelection {
    pub(crate) path: String,
    /// `whole-file`, `hunk-split`, `legacy-path-filter`, or `excluded`.
    pub(crate) mode: String,
    pub(crate) kept_hunks: usize,
    pub(crate) dropped_hunks: usize,
    pub(crate) reason: String,
}

/// Receipt of how the base+tests patch was assembled, written next to the patch
/// so a reader can see which changes reached the base run and which did not.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BasePlusTestsSelection {
    pub(crate) schema: String,
    pub(crate) base: String,
    pub(crate) head: String,
    pub(crate) files: Vec<BasePlusTestsFileSelection>,
    /// Set when no trustworthy patch could be built; the caller must turn this
    /// into `base_patch_failed` rather than run a misleading base proof.
    pub(crate) refusal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) proof_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cargo_integration: Option<String>,
    /// Present only for a compiled test module under an unchanged root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cargo_test_module: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) patch_sha256: Option<String>,
    #[serde(skip)]
    mixed_rust: bool,
    #[serde(skip)]
    pub(crate) patch: String,
}

const NEW_MIXED: &str = " is a new Rust file adding production code and its tests together; a base+tests patch cannot add the test without the code under test";
const HUNK_MIXED: &str = " mixes test and production changes; refusing to build a base+tests patch that could carry the fix";

impl BasePlusTestsSelection {
    /// Attribute a refusal only to a known, displayable path in the admitted
    /// diff. Never copy free-form refusal text into the review.
    pub(crate) fn mixed_path(&self) -> Option<&str> {
        let refusal = self.refusal.as_deref()?;
        let path = if let Some(path) = refusal.strip_suffix(NEW_MIXED) {
            path
        } else {
            let (path, line) = refusal
                .strip_suffix(HUNK_MIXED)?
                .rsplit_once(" hunk at old line ")?;
            if line.parse::<usize>().ok()?.to_string() != line {
                return None;
            }
            path
        };
        Some(path)
    }
}

/// The command's observed harness narrows only the test transplant. The
/// admitted diff and all proof, task and gate identities remain unchanged.
#[derive(Clone, Copy)]
pub(crate) struct BasePlusTestsRequest<'a> {
    pub(crate) diff: &'a DiffContext,
    pub(crate) proof_id: Option<&'a str>,
    pub(crate) cargo_integration: Option<&'a str>,
    pub(crate) allow_test_tree_only: bool,
    pub(crate) head_witness: Option<&'a CargoWitness>,
}

impl<'a> From<&'a DiffContext> for BasePlusTestsRequest<'a> {
    fn from(diff: &'a DiffContext) -> Self {
        Self {
            diff,
            cargo_integration: None,
            head_witness: None,
            allow_test_tree_only: false,
            proof_id: None,
        }
    }
}

impl<'a> BasePlusTestsRequest<'a> {
    // Only an explicitly changed integration root can use the existing
    // mixed-file fallback. A compiled child can omit clean unit hunks,
    // but must never turn a refusal into a baseline run.
    fn test_tree_source(self, general: &BasePlusTestsSelection) -> Option<&'a str> {
        let target = self.cargo_integration?;
        if !self.allow_test_tree_only || !integration::supports(self.diff) {
            return None;
        }
        let separated =
            general.refusal.is_none() && general.files.iter().any(|row| row.mode == "hunk-split");
        if self.diff.changed_files.iter().any(|file| file == target) {
            return (general.mixed_rust || separated).then_some(target);
        }
        if !separated || general.mixed_rust {
            return None;
        }
        self.head_witness?.observed_module(target, self.diff)
    }
}

pub(crate) fn prepare_base_plus_tests_worktree(
    root: &Path,
    out: &Path,
    request: BasePlusTestsRequest<'_>,
) -> Result<PathBuf> {
    let diff = request.diff;
    // A named integration binary does not run independent unit-test
    // hunks. Keep those out of the compiled library even when they could
    // be split cleanly. Preserve the general selection for other commands.
    let mut selection = base_plus_tests_selection(
        root,
        BasePlusTestsRequest {
            head_witness: request.head_witness,
            ..diff.into()
        },
    )?;
    let source = request.test_tree_source(&selection);
    if let Some(path) = source {
        selection = base_plus_tests_selection(root, request)?;
        if Some(path) != request.cargo_integration {
            selection.cargo_test_module = Some(path.to_owned());
        }
    }
    // Both packet readers cap individual comparison files at 4 MiB.
    // Never claim a qualifying result which cannot be checked offline.
    if request.cargo_integration.is_some() && selection.patch.len() > 4 * 1024 * 1024 {
        selection.refusal = Some("Cargo test patch exceeds the evidence limit".to_owned());
        selection.patch.clear();
    }
    selection.proof_id = request.proof_id.map(str::to_owned);
    selection.patch_sha256 =
        (!selection.patch.is_empty()).then(|| sha256_hex(selection.patch.as_bytes()));
    let patch_path = write_base_plus_tests_selection(out, &selection)?;
    if let Some(refusal) = &selection.refusal {
        bail!("{refusal}");
    }
    // Git adds the worktree from the repository and applies the patch from
    // the new checkout. Both paths belong to the caller's output directory.
    let out = std::path::absolute(out)?;
    let worktrees_dir = out.join("proof-worktrees");
    fs::create_dir_all(&worktrees_dir)
        .with_context(|| format!("create {}", worktrees_dir.display()))?;
    let worktree = worktrees_dir.join("base-plus-tests");
    if worktree.exists() {
        let _ = cleanup_base_plus_tests_worktree(root, &worktree);
        if worktree.exists() {
            safe_remove_dir_all_under(&worktrees_dir, &worktree)?;
        }
    }

    let add_args = [
        "worktree".as_ref(),
        "add".as_ref(),
        "--detach".as_ref(),
        worktree.as_os_str(),
        diff.base.as_ref(),
    ];
    git_text_owned(root, &add_args).with_context(|| {
        format!(
            "create base+tests worktree at {} from {}",
            worktree.display(),
            diff.base
        )
    })?;

    if !selection.patch.trim().is_empty() {
        let mut apply_args = vec!["apply".as_ref(), "--whitespace=nowarn".as_ref()];
        if request.cargo_integration.is_some() {
            apply_args.push("--index".as_ref());
        }
        if source.is_some() {
            for pattern in [
                "--include=tests/*",
                "--include=test/*",
                "--include=fixtures/*",
            ] {
                apply_args.push(pattern.as_ref());
            }
        }
        apply_args.push(patch_path.as_os_str());
        if let Err(error) = git_text_owned(&worktree, &apply_args)
            .with_context(|| format!("apply test-only patch in {}", worktree.display()))
        {
            let _ = cleanup_base_plus_tests_worktree(root, &worktree);
            selection.refusal = Some("the selected patch could not be applied".to_owned());
            write_base_plus_tests_selection(&out, &selection)?;
            return Err(error);
        }
    }

    if let Some(target) = request.cargo_integration
        && let Err(error) = integration::verify(root, &worktree, diff, target)
    {
        let _ = cleanup_base_plus_tests_worktree(root, &worktree);
        selection.refusal = Some(error.to_string());
        write_base_plus_tests_selection(&out, &selection)?;
        return Err(error);
    }
    Ok(worktree)
}

/// Keep the selection and patch next to the command streams. A different
/// proof may choose a different patch or be refused. The legacy top-level
/// files only describe the most recent selection.
fn write_base_plus_tests_selection(
    out: &Path,
    selection: &BasePlusTestsSelection,
) -> Result<PathBuf> {
    let legacy = std::path::absolute(out)?.join("proof");
    let mut directories = vec![legacy.clone()];
    if let Some(id) = &selection.proof_id {
        directories.push(
            std::path::absolute(out)?.join(super::command::proof_command_directory(
                id,
                "base-plus-tests",
            )),
        );
    }
    let body = format!("{}\n", serde_json::to_string_pretty(selection)?);
    let mut path = legacy;
    for dir in directories {
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        path = dir.join("base-plus-tests.patch");
        if !selection.patch.is_empty() {
            fs::write(&path, &selection.patch)?;
        } else if path.try_exists()? {
            fs::remove_file(&path)?;
        }
        let record = dir.join("base-plus-tests-selection.json");
        fs::write(&record, &body).with_context(|| format!("write {}", record.display()))?;
    }
    Ok(path)
}

/// Build the base+tests patch: whole sections for genuinely test-only paths,
/// hunk-level test slices for Rust files that mix test and production changes,
/// and a refusal when neither is safe.
pub(crate) fn base_plus_tests_selection<'a>(
    root: &Path,
    request: impl Into<BasePlusTestsRequest<'a>>,
) -> Result<BasePlusTestsSelection> {
    let BasePlusTestsRequest {
        diff,
        cargo_integration,
        head_witness,
        ..
    } = request.into();
    let mut files = Vec::new();
    let mut whole_file_paths = Vec::new();
    let mut split_paths = Vec::new();
    for path in &diff.changed_files {
        let path = normalize_repo_path(path);
        if !is_repo_relative_path(&path) {
            files.push(excluded(&path, "path is not repo-relative"));
        } else if let Some(target) = cargo_integration {
            if integration::in_tree(&path) {
                whole_file_paths.push(path);
            } else {
                files.push(excluded(
                    &path,
                    &format!("outside integration test tree for {target}"),
                ));
            }
        } else if is_base_plus_tests_whole_file_path(&path) {
            whole_file_paths.push(path);
        } else if path.ends_with(".rs") {
            split_paths.push(path);
        } else {
            files.push(excluded(
                &path,
                "not a test-tree path and not Rust source; production change withheld from base",
            ));
        }
    }
    let mut selection = BasePlusTestsSelection {
        schema: BASE_PLUS_TESTS_SELECTION_SCHEMA.to_owned(),
        base: diff.base.clone(),
        head: diff.head.clone(),
        files,
        refusal: None,
        proof_id: None,
        cargo_integration: cargo_integration.map(str::to_owned),
        cargo_test_module: None,
        patch_sha256: None,
        mixed_rust: false,
        patch: String::new(),
    };
    if whole_file_paths.is_empty() && split_paths.is_empty() {
        selection
            .files
            .sort_by(|left, right| left.path.cmp(&right.path));
        return Ok(selection);
    }

    let mut pathspecs = whole_file_paths.clone();
    pathspecs.extend(split_paths.iter().cloned());
    pathspecs.sort();
    pathspecs.dedup();
    if cargo_integration.is_some() {
        for path in &mut pathspecs {
            path.insert_str(0, ":(literal)");
        }
    }
    let (patch_text, old_rev) = base_plus_tests_diff(root, diff, &pathspecs)?;
    if patch_text.trim().is_empty() {
        if !whole_file_paths.is_empty() {
            bail!("test-only diff for base+tests worktree was empty");
        }
        for path in &split_paths {
            selection
                .files
                .push(excluded(path, "no textual change in the base..head range"));
        }
        selection
            .files
            .sort_by(|left, right| left.path.cmp(&right.path));
        return Ok(selection);
    }

    let parsed = match parse_unified_diff(&patch_text) {
        Ok(parsed) => parsed,
        Err(error) if split_paths.is_empty() && cargo_integration.is_none() => {
            // Only test-tree paths were requested, so the unparsed diff is
            // already whole-file test content and can be applied verbatim.
            for path in &whole_file_paths {
                selection.files.push(BasePlusTestsFileSelection {
                    path: path.clone(),
                    mode: "legacy-path-filter".to_owned(),
                    kept_hunks: 0,
                    dropped_hunks: 0,
                    reason: format!("diff could not be parsed for hunk splitting: {error:#}"),
                });
            }
            selection.patch = patch_text;
            selection
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
            return Ok(selection);
        }
        Err(error) => {
            selection.refusal = Some(format!(
                "could not parse the base..head diff for hunk classification: {error:#}"
            ));
            selection
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
            return Ok(selection);
        }
    };

    let mut sections = Vec::new();
    let mut seen = BTreeSet::new();
    for file in &parsed {
        let new_path = normalize_repo_path(&file.new_path);
        let key = if new_path.is_empty() {
            normalize_repo_path(&file.old_path)
        } else {
            new_path
        };
        seen.insert(key.clone());
        if whole_file_paths.contains(&key) {
            sections.push(file.raw.clone());
            selection.files.push(BasePlusTestsFileSelection {
                path: key,
                mode: "whole-file".to_owned(),
                kept_hunks: file.hunks.len(),
                dropped_hunks: 0,
                reason: "test-tree path applied whole".to_owned(),
            });
            continue;
        }
        if !split_paths.contains(&key) {
            selection.files.push(excluded(
                &key,
                "diff reported a path that was not a base+tests candidate",
            ));
            continue;
        }
        match classify_rust_patch_file(root, &old_rev, diff, file, head_witness)? {
            RustFileDecision::Split { slices, dropped } => {
                sections.push(render_selected_slices(file, &slices)?);
                selection.files.push(BasePlusTestsFileSelection {
                    path: key,
                    mode: "hunk-split".to_owned(),
                    kept_hunks: slices.len(),
                    dropped_hunks: dropped,
                    reason: "test hunks applied; production hunks withheld".to_owned(),
                });
            }
            RustFileDecision::Excluded(reason) => {
                selection.files.push(excluded(&key, &reason));
            }
            RustFileDecision::Refused(reason, mixed) => {
                selection.mixed_rust = mixed;
                selection.refusal = Some(reason);
                selection
                    .files
                    .sort_by(|left, right| left.path.cmp(&right.path));
                return Ok(selection);
            }
        }
    }
    for path in whole_file_paths.iter().chain(split_paths.iter()) {
        if !seen.contains(path) {
            selection
                .files
                .push(excluded(path, "no textual change in the base..head range"));
        }
    }
    selection
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    selection.patch = sections.concat();
    Ok(selection)
}

fn excluded(path: &str, reason: &str) -> BasePlusTestsFileSelection {
    BasePlusTestsFileSelection {
        path: path.to_owned(),
        mode: "excluded".to_owned(),
        kept_hunks: 0,
        dropped_hunks: 0,
        reason: reason.to_owned(),
    }
}

enum RustFileDecision {
    Split {
        slices: Vec<SelectedSlice>,
        dropped: usize,
    },
    Excluded(String),
    Refused(String, bool),
}

/// Classify one Rust file's hunks against the `#[cfg(test)]` regions of the old
/// and new file versions, keeping only slices whose every changed line is test
/// code on its own side.
fn classify_rust_patch_file(
    root: &Path,
    old_rev: &str,
    diff: &DiffContext,
    file: &PatchFile,
    head_witness: Option<&CargoWitness>,
) -> Result<RustFileDecision> {
    if file.hunks.is_empty() {
        return Ok(RustFileDecision::Excluded(
            "no textual hunks (binary or mode-only change)".to_owned(),
        ));
    }
    if file.new_path.is_empty() || file.header_has("deleted file mode") {
        return Ok(RustFileDecision::Excluded(
            "file is deleted at head, so its tests cannot pin the change".to_owned(),
        ));
    }
    let mentions_test = patch_file_mentions_test_code(file);
    let head_rev = &diff.head;
    let head_contents = git_show_content(root, head_rev, &file.new_path);
    let Some(head_regions) = head_contents.as_deref().and_then(rust_test_regions) else {
        return Ok(unscannable(
            mentions_test,
            &format!("{} at {head_rev}", file.new_path),
        ));
    };
    let needs_old_side = file
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.kind == PatchLineKind::Deletion);
    let old_regions = if needs_old_side && !file.old_path.is_empty() {
        match git_show_content(root, old_rev, &file.old_path)
            .as_deref()
            .and_then(rust_test_regions)
        {
            Some(regions) => regions,
            None => {
                return Ok(unscannable(
                    mentions_test,
                    &format!("{} at {old_rev}", file.old_path),
                ));
            }
        }
    } else {
        Vec::new()
    };

    let new_file = file.old_path.is_empty() || file.header_has("new file mode");
    // Only mixed slices need the stricter insertion check. Never infer a
    // position on a divergent baseline from the merge-base diff.
    let boundaries = std::cell::LazyCell::new(|| {
        if file.old_path != file.new_path {
            return None;
        }
        let old = git_show_content(root, old_rev, &file.old_path)?;
        if old_rev != diff.base && old != git_show_content(root, &diff.base, &file.old_path)? {
            return None;
        }
        Some((file_blocks(&old)?, file_blocks(head_contents.as_deref()?)?))
    });
    let mut slices = Vec::new();
    let mut dropped = 0_usize;
    for (index, hunk) in file.hunks.iter().enumerate() {
        let mut kept: Vec<std::ops::Range<usize>> = Vec::new();
        for range in hunk_change_slices(hunk) {
            match classify_hunk_slice(hunk, &range, &old_regions, &head_regions) {
                Some(true) => kept.push(range),
                Some(false) => dropped += 1,
                None if new_file => {
                    return Ok(RustFileDecision::Refused(
                        format!("{}{NEW_MIXED}", file.new_path),
                        true,
                    ));
                }
                None if boundaries.as_ref().is_some_and(|(old, head)| {
                    isolated_test_insertion(
                        &hunk.lines[range.clone()],
                        &head_regions,
                        old,
                        head,
                        |name| {
                            head_witness.is_some_and(|observed| {
                                observed.permits_inserted_test(&file.new_path, name)
                            })
                        },
                    )
                }) =>
                {
                    kept.push(range)
                }
                None => {
                    return Ok(RustFileDecision::Refused(
                        format!(
                            "{} hunk at old line {}{HUNK_MIXED}",
                            file.new_path, hunk.old_start
                        ),
                        true,
                    ));
                }
            }
        }
        // Neighbouring slices share their context lines; merging them keeps the
        // emitted hunks disjoint.
        for range in kept {
            match slices.last_mut() {
                Some(SelectedSlice {
                    hunk: last_hunk,
                    lines,
                }) if *last_hunk == index && range.start <= lines.end => {
                    lines.end = lines.end.max(range.end);
                }
                _ => slices.push(SelectedSlice {
                    hunk: index,
                    lines: range,
                }),
            }
        }
    }
    if slices.is_empty() {
        return Ok(RustFileDecision::Excluded(
            "no test hunks; production-only change withheld from base".to_owned(),
        ));
    }
    Ok(RustFileDecision::Split { slices, dropped })
}

fn unscannable(mentions_test: bool, subject: &str) -> RustFileDecision {
    if mentions_test {
        RustFileDecision::Refused(
            format!(
                "could not resolve Rust test regions of {subject}, and the diff touches test code; refusing to guess which hunks are tests"
            ),
            false,
        )
    } else {
        RustFileDecision::Excluded(format!(
            "could not resolve Rust test regions of {subject}, and the diff touches no test code"
        ))
    }
}

/// `Some(true)` for a test-only slice, `Some(false)` for a production-only
/// slice, `None` when the slice mixes both and cannot be trusted either way.
fn classify_hunk_slice(
    hunk: &PatchHunk,
    range: &std::ops::Range<usize>,
    old_regions: &[TestRegion],
    head_regions: &[TestRegion],
) -> Option<bool> {
    let mut test = false;
    let mut production = false;
    for line in hunk.lines.get(range.clone()).unwrap_or_default() {
        let in_test = match line.kind {
            PatchLineKind::Context => continue,
            PatchLineKind::Deletion => line
                .old_line
                .is_some_and(|number| line_in_test_regions(old_regions, number)),
            PatchLineKind::Addition => line
                .new_line
                .is_some_and(|number| line_in_test_regions(head_regions, number)),
        };
        if in_test {
            test = true;
        } else {
            production = true;
        }
    }
    match (test, production) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        // An empty slice cannot exist (parsing rejects changeless hunks), and a
        // mixed slice is exactly the case we must not guess at.
        _ => None,
    }
}

/// Rustfmt separates top-level tests with an empty line. Git can attach
/// that separator to either end of one inserted item. Recognize just that
/// shape, anchored after the same standalone block on both revisions.
/// No deletion, other whitespace, extra item or partial test can qualify.
fn isolated_test_insertion(
    lines: &[PatchLine],
    regions: &[TestRegion],
    old: &std::collections::BTreeMap<usize, usize>,
    head: &std::collections::BTreeMap<usize, usize>,
    observed_test: impl FnOnce(&str) -> bool,
) -> bool {
    let Some(offset) = lines
        .iter()
        .position(|line| line.kind != PatchLineKind::Context)
    else {
        return false;
    };
    let mut prefix = &lines[..offset];
    if prefix.last().is_some_and(|line| line.raw == " ") {
        prefix = &prefix[..prefix.len() - 1];
    }
    if !prefix.last().is_some_and(|anchor| {
        anchor.raw == " }"
            && anchor.old_line.is_some_and(|n| old.contains_key(&n))
            && anchor.new_line.is_some_and(|n| head.contains_key(&n))
    }) {
        return false;
    }
    let Some(end) = lines
        .iter()
        .rposition(|line| line.kind != PatchLineKind::Context)
    else {
        return false;
    };
    let Some(run) = lines.get(offset..=end) else {
        return false;
    };
    if run
        .iter()
        .any(|line| line.kind != PatchLineKind::Addition || line.no_newline)
    {
        return false;
    }
    let item = match run {
        [blank, item @ ..] if blank.raw == "+" => item,
        [item @ .., blank] if blank.raw == "+" => item,
        _ => return false,
    };
    let [attribute, declaration, .., close] = item else {
        return false;
    };
    let (Some(first), Some(last)) = (attribute.new_line, close.new_line) else {
        return false;
    };
    if close.raw != "+}"
        || !regions.contains(&TestRegion {
            start: first,
            end: last,
        })
        || head.get(&last).copied() != declaration.new_line
    {
        return false;
    }
    match attribute.raw.as_str() {
        "+#[cfg(test)]" => declaration.raw == "+mod tests {",
        "+#[test]" => declaration
            .raw
            .strip_prefix("+fn ")
            .and_then(|signature| signature.split_once("()"))
            .is_some_and(|(name, tail)| {
                !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    && matches!(tail, " {" | " -> Result<()> {")
                    && observed_test(name)
            }),
        _ => false,
    }
}

/// True when any changed line names a Rust test construct, used to decide
/// whether an unclassifiable file must refuse or may simply be excluded.
fn patch_file_mentions_test_code(file: &PatchFile) -> bool {
    file.changed_line_texts().iter().any(|line| {
        line.contains("cfg(test")
            || line.contains("#[test]")
            || line.contains("::test]")
            || line.contains("mod tests")
            || line.contains("mod test ")
    })
}

fn git_show_content(root: &Path, rev: &str, path: &str) -> Option<String> {
    let args = vec!["show".to_owned(), format!("{rev}:{path}")];
    git_text_owned(root, &args).ok()
}

/// The patch and the revision its old side belongs to. `base...head` compares
/// against the merge base, so classification of removed lines must read the
/// merge base, not `base`.
fn base_plus_tests_diff(
    root: &Path,
    diff: &DiffContext,
    files: &[String],
) -> Result<(String, String)> {
    let merge_base = git_text_owned(
        root,
        &[
            "merge-base".to_owned(),
            diff.base.clone(),
            diff.head.clone(),
        ],
    )
    .ok()
    .and_then(|text| text.lines().next().map(str::trim).map(str::to_owned))
    .filter(|rev| !rev.is_empty());
    if let Some(merge_base) = merge_base {
        let args =
            base_plus_tests_diff_args(&format!("{}...{}", diff.base, diff.head), None, files);
        if let Ok(patch) = git_text_owned(root, &args) {
            return Ok((patch, merge_base));
        }
    }
    let args = base_plus_tests_diff_args(&diff.base, Some(&diff.head), files);
    let patch = git_text_owned(root, &args)?;
    Ok((patch, diff.base.clone()))
}

/// Pin every diff knob that repository or user configuration could otherwise
/// move, so the same input range always yields the same patch bytes.
fn base_plus_tests_diff_args(range: &str, second: Option<&str>, files: &[String]) -> Vec<String> {
    let mut args = vec![
        "diff".to_owned(),
        "--patch".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        "--src-prefix=a/".to_owned(),
        "--dst-prefix=b/".to_owned(),
        "--unified=3".to_owned(),
        range.to_owned(),
    ];
    if let Some(second) = second {
        args.push(second.to_owned());
    }
    args.push("--".to_owned());
    args.extend(files.iter().cloned());
    args
}

/// Paths whose whole diff is test content, so no hunk classification is needed.
fn is_base_plus_tests_whole_file_path(path: &str) -> bool {
    let path = normalize_repo_path(path);
    if !is_repo_relative_path(&path) {
        return false;
    }
    if is_bun_focused_test_file(&path) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    lower.starts_with("test/")
        || lower.starts_with("tests/")
        || lower.starts_with("fixtures/")
        || lower.contains("/fixtures/")
        || lower.contains("/fixture/")
        || lower.contains("doc-test")
        || lower.contains("doctest")
}

pub(crate) fn cleanup_base_plus_tests_worktree(root: &Path, worktree: &Path) -> Result<()> {
    let remove_args = [
        "worktree".as_ref(),
        "remove".as_ref(),
        "--force".as_ref(),
        worktree.as_os_str(),
    ];
    let _ = git_text_owned(root, &remove_args);
    if worktree.exists() {
        let parent = worktree
            .parent()
            .context("base+tests worktree had no parent directory")?;
        safe_remove_dir_all_under(parent, worktree)?;
    }
    let prune_args = vec!["worktree".to_owned(), "prune".to_owned()];
    let _ = git_text_owned(root, &prune_args);
    Ok(())
}

fn safe_remove_dir_all_under(parent: &Path, target: &Path) -> Result<()> {
    let parent_abs = parent
        .canonicalize()
        .with_context(|| format!("resolve {}", parent.display()))?;
    let target_abs = target
        .canonicalize()
        .with_context(|| format!("resolve {}", target.display()))?;
    if !target_abs.starts_with(&parent_abs) {
        bail!(
            "refusing to remove {} outside {}",
            target_abs.display(),
            parent_abs.display()
        );
    }
    fs::remove_dir_all(&target_abs).with_context(|| format!("remove {}", target_abs.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::run_test_command;

    fn init_repo(root: &Path) -> Result<()> {
        run_test_command(root, "git", &["init", "--initial-branch=main"])?;
        run_test_command(
            root,
            "git",
            &["config", "user.email", "ub-review@example.invalid"],
        )?;
        run_test_command(root, "git", &["config", "user.name", "UB Review Test"])?;
        Ok(())
    }

    fn commit_all(root: &Path, message: &str) -> Result<String> {
        run_test_command(root, "git", &["add", "-A"])?;
        run_test_command(
            root,
            "git",
            &["-c", "commit.gpgsign=false", "commit", "-m", message],
        )?;
        Ok(
            git_text_owned(root, &["rev-parse".to_owned(), "HEAD".to_owned()])?
                .trim()
                .to_owned(),
        )
    }

    fn diff_context(base: &str, head: &str, changed: &[&str]) -> DiffContext {
        DiffContext {
            base: base.to_owned(),
            head: head.to_owned(),
            changed_files: changed.iter().map(|path| (*path).to_owned()).collect(),
            patch: String::new(),
            flags: DiffFlags::default(),
            diff_class: DiffClass::SourceUb,
        }
    }

    /// This repository's own shape: the production change and the new unit test
    /// live in the same `src/*.rs` file.
    const BASE_SOURCE: &str = "pub fn classify(value: u8) -> &'static str {\n    if value > 10 {\n        \"high\"\n    } else {\n        \"low\"\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn classifies_high() {\n        assert_eq!(classify(11), \"high\");\n    }\n}\n";
    const HEAD_SOURCE: &str = "pub fn classify(value: u8) -> &'static str {\n    if value >= 10 {\n        \"high\"\n    } else {\n        \"low\"\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn classifies_high() {\n        assert_eq!(classify(11), \"high\");\n    }\n\n    #[test]\n    fn classifies_boundary() {\n        assert_eq!(classify(10), \"high\");\n    }\n}\n";

    fn integration_subject(root: &Path, divergent: bool) -> Result<DiffContext> {
        init_repo(root)?;
        fs::create_dir_all(root.join("tests/common"))?;
        fs::create_dir_all(root.join("fixtures"))?;
        fs::create_dir_all(root.join("src"))?;
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='example'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        fs::write(root.join("src/lib.rs"), BASE_SOURCE)?;
        fs::write(root.join("fixtures/limit.txt"), "9\n")?;
        fs::write(
            root.join("tests/common/mod.rs"),
            "pub const LIMIT: u8 = 10;\n",
        )?;
        let mut base = commit_all(root, "base")?;
        if divergent {
            run_test_command(root, "git", &["switch", "-c", "other-base"])?;
            fs::write(
                root.join("tests/common/mod.rs"),
                "pub const LIMIT: u8 = 9;\n",
            )?;
            base = commit_all(root, "different helper only on base")?;
            run_test_command(root, "git", &["switch", "main"])?;
        }
        fs::write(root.join("fixtures/limit.txt"), "10\n")?;
        fs::write(
            root.join("tests/boundary.rs"),
            "mod common;\n#[test]\nfn limit() { assert_eq!(common::LIMIT.to_string(), include_str!(\"../fixtures/limit.txt\").trim()); }\n",
        )?;
        fs::write(root.join("src/mixed.rs"), HEAD_SOURCE)?;
        let head = commit_all(root, "fixture, test and unrelated module")?;
        Ok(diff_context(
            &base,
            &head,
            &["fixtures/limit.txt", "tests/boundary.rs", "src/mixed.rs"],
        ))
    }

    #[test]
    fn module_selection_never_overrides_a_mixed_file_or_failed_split() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        let mixed = integration_subject(root, false)?;
        let refusal = base_plus_tests_selection(root, &mixed)?;
        let base = mixed.head;
        fs::write(root.join("src/lib.rs"), HEAD_SOURCE)?;
        fs::create_dir_all(root.join("tests/boundary"))?;
        let path = "tests/boundary/checks.rs";
        fs::write(root.join(path), "#[test] fn limit() {}")?;
        let head = commit_all(root, "separated unit change and test module")?;
        let diff = diff_context(&base, &head, &["src/lib.rs", path]);
        let mut general = base_plus_tests_selection(root, &diff)?;
        assert_eq!(general.cargo_test_module, None);
        assert_eq!(general.files[0].mode, "hunk-split");
        let target = "tests/boundary.rs";
        let witness =
            CargoWitness::Cases(BTreeSet::from([(target.into(), "checks::limit".into())]));
        let mut request = BasePlusTestsRequest {
            cargo_integration: Some(target),
            head_witness: Some(&witness),
            ..(&diff).into()
        };
        assert_eq!(request.test_tree_source(&general), None);
        request.allow_test_tree_only = true;
        assert_eq!(request.test_tree_source(&general), Some(path));
        assert_eq!(request.test_tree_source(&refusal), None);
        general.refusal = Some("unavailable".to_owned());
        assert_eq!(request.test_tree_source(&general), None);
        general.refusal = None;
        general.files.retain(|row| row.mode != "hunk-split");
        assert_eq!(request.test_tree_source(&general), None);
        Ok(())
    }

    #[test]
    fn each_attempt_keeps_its_fixture_and_selection_in_both_orders() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        let diff = integration_subject(root, false)?;
        for order in [[true, false], [false, true]] {
            let out = tempfile::tempdir()?;
            for scoped in order {
                let result = prepare_base_plus_tests_worktree(
                    root,
                    out.path(),
                    BasePlusTestsRequest {
                        diff: &diff,
                        proof_id: Some(if scoped { "integration" } else { "general" }),
                        cargo_integration: scoped.then_some("tests/boundary.rs"),
                        allow_test_tree_only: scoped,
                        head_witness: None,
                    },
                );
                if scoped {
                    let worktree = result?;
                    assert_eq!(
                        fs::read_to_string(worktree.join("fixtures/limit.txt"))?,
                        "10\n"
                    );
                    assert!(!worktree.join("src/mixed.rs").exists());
                    cleanup_base_plus_tests_worktree(root, &worktree)?;
                } else {
                    assert!(result.is_err_and(|e| e.to_string().contains("src/mixed.rs")));
                }
            }
            let proof = out.path().join("proof");
            for id in ["integration", "general"] {
                let attempt = proof.join(id).join("base-plus-tests");
                let record: serde_json::Value = serde_json::from_slice(&fs::read(
                    attempt.join("base-plus-tests-selection.json"),
                )?)?;
                assert_eq!(record["proof_id"], id);
                assert_eq!(record["head"], diff.head);
                assert_eq!(record["base"], diff.base);
                let patch = attempt.join("base-plus-tests.patch");
                if id == "integration" {
                    assert_eq!(record["cargo_integration"], "tests/boundary.rs");
                    assert!(record["refusal"].is_null());
                    let actual = fs::read_to_string(patch)?;
                    assert_eq!(record["patch_sha256"], sha256_hex(actual.as_bytes()));
                    assert!(
                        actual.contains("fixtures/limit.txt")
                            && actual.contains("tests/boundary.rs")
                    );
                    assert!(!actual.contains("src/mixed.rs"));
                } else {
                    assert!(
                        record["refusal"]
                            .as_str()
                            .is_some_and(|s| s.contains("src/mixed.rs"))
                    );
                    assert!(record.get("patch_sha256").is_none() && !patch.exists());
                }
            }
            assert_eq!(proof.join("base-plus-tests.patch").exists(), order[1]);
        }
        Ok(())
    }

    #[test]
    fn stale_or_untracked_helpers_and_divergent_bases_cannot_supply_a_red() -> Result<()> {
        for case in ["base", "local", "extra", "omitted", "production", "mode"] {
            let repo = tempfile::tempdir()?;
            let out = tempfile::tempdir()?;
            let root = repo.path();
            let mut diff = integration_subject(root, case == "base")?;
            let diagnostic = match case {
                "base" => "index differs",
                "local" => {
                    fs::write(
                        root.join("tests/common/mod.rs"),
                        "pub const LIMIT: u8 = 0;\n",
                    )?;
                    "tree differs"
                }
                "extra" => {
                    fs::write(
                        root.join("tests/common/extra.rs"),
                        "pub const LIMIT: u8 = 1;\n",
                    )?;
                    "untracked integration support"
                }
                "omitted" => {
                    // Model a quoted path omitted by a name-only reader.
                    fs::write(root.join("tests/common/é.txt"), "10\n")?;
                    diff.head = commit_all(root, "unlisted Unicode support")?;
                    "index differs"
                }
                "production" => {
                    fs::write(
                        root.join("Cargo.toml"),
                        "[package]\nname='example'\nversion='0.1.0'\n[lib]\npath='tests/common/mod.rs'\n",
                    )?;
                    diff.head = commit_all(root, "production target under tests")?;
                    "nonstandard production path"
                }
                _ => {
                    // A mode change in the index leaves text unchanged.
                    run_test_command(
                        root,
                        "git",
                        &["update-index", "--chmod=+x", "tests/boundary.rs"],
                    )?;
                    "index differs"
                }
            };
            let problem = prepare_base_plus_tests_worktree(
                root,
                out.path(),
                BasePlusTestsRequest {
                    diff: &diff,
                    proof_id: Some("test"),
                    cargo_integration: Some("tests/boundary.rs"),
                    allow_test_tree_only: true,
                    head_witness: None,
                },
            )
            .err()
            .context("drifting integration checkout accepted")?;
            assert!(
                problem.to_string().contains(diagnostic),
                "{case}: {problem:#}"
            );
            let evidence: serde_json::Value = serde_json::from_slice(&fs::read(
                out.path()
                    .join("proof/test/base-plus-tests/base-plus-tests-selection.json"),
            )?)?;
            assert_eq!(evidence["refusal"], problem.to_string());
            assert!(!out.path().join("proof-worktrees/base-plus-tests").exists());
        }
        Ok(())
    }

    fn mixed_rust_repo(root: &Path) -> Result<(String, String)> {
        init_repo(root)?;
        fs::create_dir_all(root.join("src"))?;
        fs::write(root.join("src/lib.rs"), BASE_SOURCE)?;
        let base = commit_all(root, "base")?;
        fs::write(root.join("src/lib.rs"), HEAD_SOURCE)?;
        let head = commit_all(root, "head")?;
        Ok((base, head))
    }

    #[test]
    fn mixed_rust_file_keeps_the_test_hunk_and_drops_the_production_hunk() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let (base, head) = mixed_rust_repo(repo.path())?;
        let diff = diff_context(&base, &head, &["src/lib.rs"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        assert!(selection.refusal.is_none(), "{selection:?}");
        let record = selection
            .files
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one selection record"))?;
        assert_eq!(record.mode, "hunk-split");
        assert_eq!(record.kept_hunks, 1);
        assert_eq!(record.dropped_hunks, 1);
        assert!(
            selection.patch.contains("fn classifies_boundary"),
            "{}",
            selection.patch
        );
        assert!(
            !selection.patch.contains("value >= 10"),
            "production change leaked into the base+tests patch:\n{}",
            selection.patch
        );
        Ok(())
    }

    #[test]
    fn mixed_rust_file_patch_applies_to_the_base_tree() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let (base, head) = mixed_rust_repo(repo.path())?;
        let diff = diff_context(&base, &head, &["src/lib.rs"]);
        let out = tempfile::tempdir()?;

        let worktree = prepare_base_plus_tests_worktree(repo.path(), out.path(), (&diff).into())?;
        let applied = fs::read_to_string(worktree.join("src/lib.rs"))?;

        assert!(applied.contains("fn classifies_boundary"), "{applied}");
        assert!(applied.contains("value > 10"), "{applied}");
        assert!(!applied.contains("value >= 10"), "{applied}");
        assert!(
            out.path()
                .join("proof/base-plus-tests-selection.json")
                .exists()
        );
        cleanup_base_plus_tests_worktree(repo.path(), &worktree)?;
        Ok(())
    }

    #[test]
    fn selection_is_byte_identical_across_runs() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let (base, head) = mixed_rust_repo(repo.path())?;
        let diff = diff_context(&base, &head, &["src/lib.rs"]);

        let first = base_plus_tests_selection(repo.path(), &diff)?;
        let second = base_plus_tests_selection(repo.path(), &diff)?;

        assert_eq!(first.patch, second.patch);
        assert_eq!(
            serde_json::to_string(&first)?,
            serde_json::to_string(&second)?
        );
        Ok(())
    }

    #[test]
    fn production_only_rust_change_yields_no_patch() -> Result<()> {
        let repo = tempfile::tempdir()?;
        init_repo(repo.path())?;
        fs::create_dir_all(repo.path().join("src"))?;
        fs::write(repo.path().join("src/lib.rs"), BASE_SOURCE)?;
        let base = commit_all(repo.path(), "base")?;
        fs::write(
            repo.path().join("src/lib.rs"),
            BASE_SOURCE.replace("value > 10", "value >= 10"),
        )?;
        let head = commit_all(repo.path(), "head")?;
        let diff = diff_context(&base, &head, &["src/lib.rs"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        assert!(selection.refusal.is_none(), "{selection:?}");
        assert!(selection.patch.is_empty(), "{}", selection.patch);
        let record = selection
            .files
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one selection record"))?;
        assert_eq!(record.mode, "excluded");
        assert!(record.reason.contains("production-only"), "{record:?}");
        Ok(())
    }

    #[test]
    fn test_separator_cannot_admit_production_edits_or_partial_items() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        init_repo(root)?;
        fs::create_dir_all(root.join("src"))?;
        let path = root.join("src/lib.rs");
        let source = "pub fn answer() -> usize {\n    42\n}\n";
        let test = "#[test]\nfn check() {\n    assert_eq!(answer(), 43);\n}\n";
        fs::write(&path, source)?;
        let base = commit_all(root, "base")?;
        for (label, addition) in [
            (
                "production before",
                format!("\npub fn also_changed() {{}}\n{test}"),
            ),
            (
                "production after",
                format!("\n{test}pub fn also_changed() {{}}\n"),
            ),
            ("two separators", format!("\n\n{test}")),
            ("whitespace", format!(" \n{test}")),
            ("comment", format!("// deliberately not blank\n{test}")),
            ("unterminated", format!("\n{}", test.trim_end())),
            ("extra item", format!("\n{test}{test}")),
            (
                "joined declarations",
                "\n#[test]\nfn check() {\n} pub fn changed() {\n}\n".to_owned(),
            ),
            (
                "inline production",
                "\n#[test]\nfn check() {\n} pub fn changed() {}\n".to_owned(),
            ),
            (
                "attribute alias",
                "\n#[custom::test]\nfn check() {\n}\n".to_owned(),
            ),
        ] {
            fs::write(&path, format!("{source}{addition}"))?;
            let head = commit_all(root, label)?;
            let diff = diff_context(&base, &head, &["src/lib.rs"]);
            let selection = base_plus_tests_selection(root, &diff)?;
            assert!(
                selection.patch.is_empty() && selection.refusal.is_some(),
                "{label}: {selection:?}"
            );
        }
        for (label, before, after) in [
            ("macro", "accept!(\n", ");\n"),
            ("nested", "mod nested {\n", "}\n"),
            ("replacement", "", "pub fn deleted() {}\n"),
        ] {
            fs::write(&path, format!("{before}{source}{after}"))?;
            let base = commit_all(root, "shape")?;
            let suffix = if label == "replacement" { "" } else { after };
            fs::write(&path, format!("{before}{source}\n{test}{suffix}"))?;
            let head = commit_all(root, label)?;
            let diff = diff_context(&base, &head, &["src/lib.rs"]);
            let selection = base_plus_tests_selection(root, &diff)?;
            assert!(
                selection.patch.is_empty() && selection.refusal.is_some(),
                "{label}: {selection:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_insertion_on_a_changed_merge_base_stays_unavailable() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        init_repo(root)?;
        fs::create_dir_all(root.join("src"))?;
        let path = root.join("src/lib.rs");
        let source = "pub fn answer() -> usize {\n    42\n}\n";
        fs::write(&path, source)?;
        let fork = commit_all(root, "fork")?;
        fs::write(
            &path,
            format!("{source}\n#[test]\nfn check() -> Result<()> {{\n    Ok(())\n}}\n"),
        )?;
        let head = commit_all(root, "test")?;
        let witness = CargoWitness::Cases(BTreeSet::from([(
            "unittests src/lib.rs".to_owned(),
            "check".to_owned(),
        )]));
        let select = |base: &str| {
            let diff = diff_context(base, &head, &["src/lib.rs"]);
            base_plus_tests_selection(
                root,
                BasePlusTestsRequest {
                    head_witness: Some(&witness),
                    ..(&diff).into()
                },
            )
        };
        let selected = select(&fork)?;
        assert!(selected.patch.contains("+fn check() -> Result<()> {"));
        run_test_command(root, "git", &["checkout", "-b", "advanced", &fork])?;
        fs::write(&path, format!("// changed baseline\n{source}"))?;
        let base = commit_all(root, "advance")?;
        let selection = select(&base)?;
        assert!(
            selection.refusal.is_some() && selection.patch.is_empty(),
            "{selection:?}"
        );
        Ok(())
    }

    #[test]
    fn mixed_hunk_refuses_instead_of_guessing() -> Result<()> {
        let repo = tempfile::tempdir()?;
        init_repo(repo.path())?;
        fs::create_dir_all(repo.path().join("src"))?;
        // The production line and the `#[cfg(test)]` line change together, so
        // one change run spans both sides of the test boundary.
        let base =
            "pub fn f() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";
        let head = "pub fn f() -> u8 { 2 }\n#[cfg(all(test, not(miri)))]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";
        fs::write(repo.path().join("src/lib.rs"), base)?;
        let base_rev = commit_all(repo.path(), "base")?;
        fs::write(repo.path().join("src/lib.rs"), head)?;
        let head_rev = commit_all(repo.path(), "head")?;
        let diff = diff_context(&base_rev, &head_rev, &["src/lib.rs"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        let refusal = selection
            .refusal
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("expected a refusal, got {selection:?}"))?;
        assert!(refusal.contains("mixes test and production"), "{refusal}");
        Ok(())
    }

    #[test]
    fn new_rust_file_carrying_its_own_tests_refuses() -> Result<()> {
        let repo = tempfile::tempdir()?;
        init_repo(repo.path())?;
        fs::create_dir_all(repo.path().join("src"))?;
        fs::write(repo.path().join("src/lib.rs"), "pub mod added;\n")?;
        let base = commit_all(repo.path(), "base")?;
        fs::write(repo.path().join("src/added.rs"), BASE_SOURCE)?;
        let head = commit_all(repo.path(), "head")?;
        let diff = diff_context(&base, &head, &["src/added.rs"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        let refusal = selection
            .refusal
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("expected a refusal, got {selection:?}"))?;
        assert!(refusal.contains("new Rust file"), "{refusal}");
        Ok(())
    }

    /// A brand-new file that is nothing but tests can still discriminate: it
    /// pins production code that already exists at base.
    #[test]
    fn new_test_only_rust_file_is_kept() -> Result<()> {
        let repo = tempfile::tempdir()?;
        init_repo(repo.path())?;
        fs::create_dir_all(repo.path().join("src"))?;
        fs::write(repo.path().join("src/lib.rs"), BASE_SOURCE)?;
        let base = commit_all(repo.path(), "base")?;
        fs::write(
            repo.path().join("src/extra_tests.rs"),
            "#![cfg(test)]\n\n#[test]\nfn boundary() {\n    assert_eq!(crate::classify(10), \"high\");\n}\n",
        )?;
        let head = commit_all(repo.path(), "head")?;
        let diff = diff_context(&base, &head, &["src/extra_tests.rs"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        assert!(selection.refusal.is_none(), "{selection:?}");
        let record = selection
            .files
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one selection record"))?;
        assert_eq!(record.mode, "hunk-split");
        assert!(
            selection.patch.contains("fn boundary"),
            "{}",
            selection.patch
        );
        Ok(())
    }

    #[test]
    fn test_only_file_is_still_applied_whole() -> Result<()> {
        let repo = tempfile::tempdir()?;
        init_repo(repo.path())?;
        fs::create_dir_all(repo.path().join("test/js"))?;
        fs::create_dir_all(repo.path().join("src"))?;
        fs::write(
            repo.path().join("src/native.c"),
            "int f(void) { return 1; }\n",
        )?;
        fs::write(
            repo.path().join("test/js/write.test.ts"),
            "test(\"writes\", () => {});\n",
        )?;
        let base = commit_all(repo.path(), "base")?;
        fs::write(
            repo.path().join("src/native.c"),
            "int f(void) { return 2; }\n",
        )?;
        fs::write(
            repo.path().join("test/js/write.test.ts"),
            "test(\"writes\", () => {});\ntest(\"writes twice\", () => {});\n",
        )?;
        let head = commit_all(repo.path(), "head")?;
        let diff = diff_context(&base, &head, &["src/native.c", "test/js/write.test.ts"]);

        let selection = base_plus_tests_selection(repo.path(), &diff)?;

        assert!(selection.refusal.is_none(), "{selection:?}");
        assert!(
            selection.patch.contains("writes twice"),
            "{}",
            selection.patch
        );
        assert!(!selection.patch.contains("return 2"), "{}", selection.patch);
        let modes: Vec<(&str, &str)> = selection
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.mode.as_str()))
            .collect();
        assert_eq!(
            modes,
            vec![
                ("src/native.c", "excluded"),
                ("test/js/write.test.ts", "whole-file"),
            ]
        );

        // Check the linked checkout, independently of the patch text and
        // the CLI fixture's simulated test runner.
        let packet = tempfile::tempdir()?;
        let out = packet.path();
        #[cfg(target_os = "linux")]
        let out = {
            use std::os::unix::ffi::OsStrExt;
            &out.join(std::ffi::OsStr::from_bytes(b"packet-\xff"))
        };
        let worktree = prepare_base_plus_tests_worktree(repo.path(), out, (&diff).into())?;
        assert_eq!(
            fs::read_to_string(worktree.join("test/js/write.test.ts"))?.replace("\r\n", "\n"),
            fs::read_to_string(repo.path().join("test/js/write.test.ts"))?
        );
        assert_eq!(
            fs::read_to_string(worktree.join("src/native.c"))?.replace("\r\n", "\n"),
            "int f(void) { return 1; }\n"
        );
        cleanup_base_plus_tests_worktree(repo.path(), &worktree)?;
        assert!(!worktree.exists());
        Ok(())
    }

    #[test]
    fn unapplyable_patch_is_reported_by_the_caller_as_a_failure() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let (merge_base, head) = mixed_rust_repo(repo.path())?;
        // A stale base that rewrote the very test region the kept hunk needs as
        // context: the patch is built against the merge base but applied to the
        // requested base, so it cannot apply.
        run_test_command(
            repo.path(),
            "git",
            &["checkout", "-b", "stale", &merge_base],
        )?;
        fs::write(
            repo.path().join("src/lib.rs"),
            BASE_SOURCE.replace("classifies_high", "classifies_high_value"),
        )?;
        let stale_base = commit_all(repo.path(), "stale base")?;
        let diff = diff_context(&stale_base, &head, &["src/lib.rs"]);
        let out = tempfile::tempdir()?;

        let error = prepare_base_plus_tests_worktree(repo.path(), out.path(), (&diff).into())
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected the patch to fail to apply"))?;

        let text = format!("{error:#}");
        assert!(text.contains("apply test-only patch"), "{text}");
        Ok(())
    }

    #[test]
    fn prepare_base_plus_tests_worktree_allows_source_only_request_without_test_patch() -> Result<()>
    {
        let repo = tempfile::tempdir()?;
        fs::create_dir_all(repo.path().join("src"))?;
        fs::write(repo.path().join("src/lib.rs"), "pub fn current() {}\n")?;
        init_repo(repo.path())?;
        commit_all(repo.path(), "initial")?;

        let out = tempfile::tempdir()?;
        let diff = DiffContext {
            base: "HEAD".to_owned(),
            head: "HEAD".to_owned(),
            changed_files: vec!["src/lib.rs".to_owned()],
            patch: "+pub fn changed() {}\n".to_owned(),
            flags: DiffFlags {
                source_changed: true,
                rust_changed: true,
                rust_tests_changed: false,
                workflow_changed: false,
                dependency_changed: false,
                shell_changed: false,
                cpp_changed: false,
                docs_only: false,
                unsafe_or_native_risk: true,
            },
            diff_class: DiffClass::SourceUb,
        };
        assert!(
            !diff
                .changed_files
                .iter()
                .any(|path| is_base_plus_tests_whole_file_path(path))
        );

        let worktree = prepare_base_plus_tests_worktree(repo.path(), out.path(), (&diff).into())?;

        assert!(worktree.join("src/lib.rs").exists());
        assert!(!out.path().join("proof/base-plus-tests.patch").exists());
        cleanup_base_plus_tests_worktree(repo.path(), &worktree)?;
        Ok(())
    }

    #[test]
    fn whole_file_paths_exclude_source_fix_files() {
        let changed = [
            "src/native/write.rs",
            "test/js/node/fs/write.test.ts",
            "test/fixtures/fs/write.bin",
            "docs/usage.md",
            "tests/doctest/bytea.md",
        ];

        let files = changed
            .iter()
            .filter(|path| is_base_plus_tests_whole_file_path(path))
            .map(|path| (*path).to_owned())
            .collect::<Vec<_>>();

        assert_eq!(
            files,
            vec![
                "test/js/node/fs/write.test.ts".to_owned(),
                "test/fixtures/fs/write.bin".to_owned(),
                "tests/doctest/bytea.md".to_owned(),
            ]
        );
    }
}
