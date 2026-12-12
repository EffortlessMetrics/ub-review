//! Unified-diff parsing and hunk splitting for the base+tests proof patch.
//!
//! The base+tests patch has to carry a PR's test changes without carrying its
//! production changes, and in Rust those live in the same file. That means the
//! patch is assembled from a subset of a file's hunks, so this module parses
//! `git diff` output into addressable pieces, splits each hunk into the
//! independently applicable change runs that `git add -p` would offer, and
//! re-emits a chosen subset with recomputed hunk headers.
//!
//! Parsing is strict: anything unexpected is an error, because a mis-parsed
//! patch is how production code leaks into the base run.

use std::ops::Range;

use anyhow::{Result, bail, ensure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PatchLineKind {
    Context,
    Deletion,
    Addition,
}

#[derive(Clone, Debug)]
pub(crate) struct PatchLine {
    pub(crate) kind: PatchLineKind,
    /// Raw diff line including its leading marker, without the line terminator.
    pub(crate) raw: String,
    /// `\ No newline at end of file` marker that followed this line.
    pub(crate) no_newline: bool,
    /// 1-based line number on the old side, when the line exists there.
    pub(crate) old_line: Option<usize>,
    /// 1-based line number on the new side, when the line exists there.
    pub(crate) new_line: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct PatchHunk {
    pub(crate) old_start: usize,
    pub(crate) new_start: usize,
    /// Line counts the hunk header declared, checked against the body.
    declared_old_count: usize,
    declared_new_count: usize,
    /// Body counters are also zero-based offsets of the next line on
    /// each side. Never rescan the growing hunk to assign coordinates.
    old_count: usize,
    new_count: usize,
    /// Text following the closing `@@`, kept verbatim.
    pub(crate) section: String,
    pub(crate) lines: Vec<PatchLine>,
}

#[derive(Clone, Debug)]
pub(crate) struct PatchFile {
    /// Old-side path with its `a/` prefix removed.
    pub(crate) old_path: String,
    /// New-side path with its `b/` prefix removed.
    pub(crate) new_path: String,
    /// Every line before the first hunk, kept verbatim.
    pub(crate) header: Vec<String>,
    pub(crate) hunks: Vec<PatchHunk>,
    /// The whole file section exactly as `git diff` emitted it.
    pub(crate) raw: String,
}

impl PatchFile {
    pub(crate) fn header_has(&self, prefix: &str) -> bool {
        self.header.iter().any(|line| line.starts_with(prefix))
    }

    /// Changed-line text of the whole file section, used to decide whether a
    /// file we could not classify was nevertheless touching test code.
    pub(crate) fn changed_line_texts(&self) -> Vec<&str> {
        self.hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .filter(|line| line.kind != PatchLineKind::Context)
            .map(|line| line.raw.as_str())
            .collect()
    }
}

/// Parse `git diff` output into per-file sections.
pub(crate) fn parse_unified_diff(patch: &str) -> Result<Vec<PatchFile>> {
    let mut files: Vec<PatchFile> = Vec::new();
    let mut current: Option<PatchFile> = None;
    // Preserve CR bytes that belong to the file, dropping only LF framing.
    for line in patch.split_terminator('\n') {
        if line.starts_with("diff --git ") {
            if let Some(file) = current.take() {
                files.push(finish_file(file)?);
            }
            let (old_path, new_path) = parse_diff_git_paths(line)?;
            current = Some(PatchFile {
                old_path,
                new_path,
                header: vec![line.to_owned()],
                hunks: Vec::new(),
                raw: format!("{line}\n"),
            });
            continue;
        }
        let Some(file) = current.as_mut() else {
            bail!("unified diff did not start with a `diff --git` header");
        };
        file.raw.push_str(line);
        file.raw.push('\n');
        if let Some(rest) = line.strip_prefix("@@") {
            file.hunks.push(parse_hunk_header(rest)?);
            continue;
        }
        let Some(hunk) = file.hunks.last_mut() else {
            file.header.push(line.to_owned());
            continue;
        };
        push_hunk_body_line(hunk, line)?;
    }
    if let Some(file) = current.take() {
        files.push(finish_file(file)?);
    }
    Ok(files)
}

fn parse_diff_git_paths(line: &str) -> Result<(String, String)> {
    let rest = line
        .strip_prefix("diff --git ")
        .unwrap_or_default()
        .trim_end();
    // `git diff` quotes unusual paths; refuse rather than guess at the quoting.
    ensure!(
        !rest.contains('"'),
        "quoted paths in `diff --git {rest}` are not supported for hunk splitting"
    );
    let Some((old, new)) = rest.split_once(" b/") else {
        bail!("could not split `diff --git {rest}` into old and new paths");
    };
    let old = old.strip_prefix("a/").unwrap_or(old).trim_end().to_owned();
    Ok((old, new.trim().to_owned()))
}

fn parse_hunk_header(rest: &str) -> Result<PatchHunk> {
    let Some((ranges, section)) = rest.split_once("@@") else {
        bail!("hunk header `@@{rest}` had no closing `@@`");
    };
    let mut old_range = None;
    let mut new_range = None;
    for token in ranges.split_whitespace() {
        if let Some(value) = token.strip_prefix('-') {
            ensure!(
                old_range.is_none(),
                "duplicate old range in hunk header `@@{rest}`"
            );
            old_range = Some(parse_hunk_range(value)?);
        } else if let Some(value) = token.strip_prefix('+') {
            ensure!(
                new_range.is_none(),
                "duplicate new range in hunk header `@@{rest}`"
            );
            new_range = Some(parse_hunk_range(value)?);
        } else {
            bail!("unexpected token `{token}` in hunk header `@@{rest}`");
        }
    }
    let Some((old_start, declared_old_count)) = old_range else {
        bail!("hunk header `@@{rest}` had no old range");
    };
    let Some((new_start, declared_new_count)) = new_range else {
        bail!("hunk header `@@{rest}` had no new range");
    };
    Ok(PatchHunk {
        old_start,
        new_start,
        declared_old_count,
        declared_new_count,
        old_count: 0,
        new_count: 0,
        section: section.to_owned(),
        lines: Vec::new(),
    })
}

fn parse_hunk_range(value: &str) -> Result<(usize, usize)> {
    let (start, count) = match value.split_once(',') {
        Some((start, count)) => (start, count),
        None => (value, "1"),
    };
    let start = start
        .parse::<usize>()
        .map_err(|error| anyhow::anyhow!("hunk range start `{start}` is not a number: {error}"))?;
    let count = count
        .parse::<usize>()
        .map_err(|error| anyhow::anyhow!("hunk range count `{count}` is not a number: {error}"))?;
    Ok((start, count))
}

fn push_hunk_body_line(hunk: &mut PatchHunk, line: &str) -> Result<()> {
    if line.starts_with('\\') {
        let Some(last) = hunk.lines.last_mut() else {
            bail!("`{line}` appeared before any hunk body line");
        };
        last.no_newline = true;
        return Ok(());
    }
    let kind = match line.chars().next() {
        Some(' ') | None => PatchLineKind::Context,
        Some('-') => PatchLineKind::Deletion,
        Some('+') => PatchLineKind::Addition,
        Some(_) => bail!("unexpected hunk body line `{line}`"),
    };
    let line_number = |start: usize, count: &mut usize| -> Result<usize> {
        let number = start
            .checked_add(*count)
            .ok_or_else(|| anyhow::anyhow!("hunk line number exceeds supported range"))?;
        *count += 1;
        Ok(number)
    };
    let (old_line, new_line) = match kind {
        PatchLineKind::Context => (
            Some(line_number(hunk.old_start, &mut hunk.old_count)?),
            Some(line_number(hunk.new_start, &mut hunk.new_count)?),
        ),
        PatchLineKind::Deletion => (
            Some(line_number(hunk.old_start, &mut hunk.old_count)?),
            None,
        ),
        PatchLineKind::Addition => (
            None,
            Some(line_number(hunk.new_start, &mut hunk.new_count)?),
        ),
    };
    hunk.lines.push(PatchLine {
        kind,
        raw: line.to_owned(),
        no_newline: false,
        old_line,
        new_line,
    });
    Ok(())
}

fn finish_file(mut file: PatchFile) -> Result<PatchFile> {
    // The `--- a/x` / `+++ b/y` lines each name one path, so they resolve the
    // `diff --git a/x b/y` ambiguity that paths containing " b/" would create.
    for line in &file.header {
        if let Some(path) = line.strip_prefix("--- ") {
            file.old_path = strip_diff_path_prefix(path, "a/");
        } else if let Some(path) = line.strip_prefix("+++ ") {
            file.new_path = strip_diff_path_prefix(path, "b/");
        }
    }
    for hunk in &file.hunks {
        ensure!(
            hunk.lines
                .iter()
                .any(|line| line.kind != PatchLineKind::Context),
            "hunk at old line {} of {} had no changed lines",
            hunk.old_start,
            file.new_path
        );
        let (old_count, new_count) = (hunk.old_count, hunk.new_count);
        ensure!(
            old_count == hunk.declared_old_count && new_count == hunk.declared_new_count,
            "hunk at old line {} of {} declared -{},{} +{},{} but its body holds -{old_count} +{new_count} lines",
            hunk.old_start,
            file.new_path,
            hunk.old_start,
            hunk.declared_old_count,
            hunk.new_start,
            hunk.declared_new_count
        );
    }
    Ok(file)
}

/// `--- /dev/null` and `+++ /dev/null` mean the file is absent on that side, so
/// the path becomes empty.
fn strip_diff_path_prefix(path: &str, prefix: &str) -> String {
    let path = path.trim_end();
    let path = path
        .rsplit_once('\t')
        .map_or(path, |(head, _)| head)
        .trim_end();
    if path == "/dev/null" {
        return String::new();
    }
    path.strip_prefix(prefix).unwrap_or(path).to_owned()
}

/// Split a hunk into the change runs that can be applied independently: one run
/// of consecutive changed lines plus the context blocks on either side. This is
/// the split `git add -p` performs, and it keeps context shared between
/// neighbours so every produced fragment still matches the old file.
pub(crate) fn hunk_change_slices(hunk: &PatchHunk) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut start: Option<usize> = None;
    for (index, line) in hunk.lines.iter().enumerate() {
        match (line.kind, start) {
            (PatchLineKind::Context, Some(begin)) => {
                runs.push(begin..index);
                start = None;
            }
            (PatchLineKind::Context, None) => {}
            (_, None) => start = Some(index),
            (_, Some(_)) => {}
        }
    }
    if let Some(begin) = start {
        runs.push(begin..hunk.lines.len());
    }
    let mut slices = Vec::with_capacity(runs.len());
    for position in 0..runs.len() {
        let begin = position
            .checked_sub(1)
            .and_then(|previous| runs.get(previous))
            .map_or(0, |previous| previous.end);
        let end = runs
            .get(position + 1)
            .map_or(hunk.lines.len(), |next| next.start);
        slices.push(begin..end);
    }
    slices
}

/// One chosen fragment: a hunk index within a file and a slice of that hunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectedSlice {
    pub(crate) hunk: usize,
    pub(crate) lines: Range<usize>,
}

/// Re-emit a file section carrying only the selected slices, with hunk headers
/// recomputed so the result is a self-consistent patch against the old tree.
pub(crate) fn render_selected_slices(
    file: &PatchFile,
    selected: &[SelectedSlice],
) -> Result<String> {
    if selected.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::new();
    for line in &file.header {
        out.push_str(line);
        out.push('\n');
    }
    let mut delta = 0_isize;
    // Advance only over the gap since the previous slice. Inserted lines
    // in a withheld gap do not advance the old side.
    let mut current_hunk = 0;
    let mut next_line = 0;
    let mut old_before = 0;
    for slice in selected {
        let Some(hunk) = file.hunks.get(slice.hunk) else {
            bail!("selected hunk {} is out of range", slice.hunk);
        };
        let Some(lines) = hunk.lines.get(slice.lines.clone()) else {
            bail!(
                "selected lines {:?} are out of range for hunk {}",
                slice.lines,
                slice.hunk
            );
        };
        ensure!(!lines.is_empty(), "selected slice is empty");
        ensure!(
            slice.hunk >= current_hunk,
            "selected hunks are out of order"
        );
        if slice.hunk != current_hunk {
            current_hunk = slice.hunk;
            next_line = 0;
            old_before = 0;
        }
        let Some(gap) = hunk.lines.get(next_line..slice.lines.start) else {
            bail!("selected slices overlap or are out of order");
        };
        old_before += gap.iter().filter(|line| line.old_line.is_some()).count();
        let old_count = lines
            .iter()
            .filter(|line| line.kind != PatchLineKind::Addition)
            .count();
        let new_count = lines
            .iter()
            .filter(|line| line.kind != PatchLineKind::Deletion)
            .count();
        // Git numbers a zero-length range by the preceding line. Use
        // that boundary for both sides, then advance on nonempty sides.
        let boundary = hunk
            .old_start
            .checked_sub(usize::from(hunk.declared_old_count != 0))
            .and_then(|n| n.checked_add(old_before))
            .ok_or_else(|| anyhow::anyhow!("hunk boundary exceeds supported range"))?;
        let start = |count: usize| {
            boundary
                .checked_add(usize::from(count != 0))
                .ok_or_else(|| anyhow::anyhow!("hunk line exceeds supported range"))
        };
        let old_start = start(old_count)?;
        let new_start = offset_line(start(new_count)?, delta)?;
        next_line = slice.lines.end;
        old_before += old_count;
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@{}\n",
            hunk.section
        ));
        for line in lines {
            out.push_str(&line.raw);
            out.push('\n');
            if line.no_newline {
                out.push_str("\\ No newline at end of file\n");
            }
        }
        let change = isize::try_from(new_count)? - isize::try_from(old_count)?;
        delta = delta
            .checked_add(change)
            .ok_or_else(|| anyhow::anyhow!("hunk line offset exceeds supported range"))?;
    }
    Ok(out)
}

fn offset_line(line: usize, delta: isize) -> Result<usize> {
    let shifted = isize::try_from(line)?
        .checked_add(delta)
        .ok_or_else(|| anyhow::anyhow!("hunk line offset exceeds supported range"))?;
    usize::try_from(shifted)
        .map_err(|error| anyhow::anyhow!("hunk header line {line} shifted out of range: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_HUNK_PATCH: &str = "diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,4 +1,4 @@\n fn head() {}\n-old production\n+new production\n line six\n line seven\n@@ -20,3 +20,5 @@\n mod tests {\n     fn existing() {}\n+\n+    fn added() {}\n }\n";

    fn only_file(patch: &str) -> Result<PatchFile> {
        let mut files = parse_unified_diff(patch)?;
        ensure!(files.len() == 1, "expected exactly one file section");
        files
            .pop()
            .ok_or_else(|| anyhow::anyhow!("expected one file section"))
    }

    #[test]
    fn parses_paths_headers_and_line_numbers() -> Result<()> {
        let file = only_file(TWO_HUNK_PATCH)?;
        assert_eq!(file.old_path, "src/lib.rs");
        assert_eq!(file.new_path, "src/lib.rs");
        assert_eq!(file.header.len(), 4);
        assert_eq!(file.hunks.len(), 2);
        let first = file
            .hunks
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing hunk"))?;
        assert_eq!(first.lines.len(), 5);
        let deletion = first
            .lines
            .get(1)
            .ok_or_else(|| anyhow::anyhow!("missing deletion"))?;
        assert_eq!(deletion.kind, PatchLineKind::Deletion);
        assert_eq!(deletion.old_line, Some(2));
        assert_eq!(deletion.new_line, None);
        let addition = first
            .lines
            .get(2)
            .ok_or_else(|| anyhow::anyhow!("missing addition"))?;
        assert_eq!(addition.kind, PatchLineKind::Addition);
        assert_eq!(addition.old_line, None);
        assert_eq!(addition.new_line, Some(2));
        Ok(())
    }

    #[test]
    fn parsed_offsets_start_empty_and_count_only_their_side() -> Result<()> {
        let mut hunk = parse_hunk_header(" -12,2 +50,3 @@ heading")?;
        assert_eq!(hunk.old_count, 0);
        assert_eq!(hunk.new_count, 0);
        push_hunk_body_line(&mut hunk, "-before")?;
        assert_eq!((hunk.old_count, hunk.new_count), (1, 0));
        push_hunk_body_line(&mut hunk, "+after")?;
        push_hunk_body_line(&mut hunk, "+extra")?;
        assert_eq!((hunk.old_count, hunk.new_count), (1, 2));
        push_hunk_body_line(&mut hunk, " context")?;
        push_hunk_body_line(&mut hunk, "\\ No newline at end of file")?;
        assert_eq!((hunk.old_count, hunk.new_count), (2, 3));
        let last = &hunk.lines[3];
        assert_eq!((last.old_line, last.new_line), (Some(13), Some(52)));
        assert!(last.no_newline);
        Ok(())
    }

    #[test]
    fn change_slices_carry_surrounding_context() -> Result<()> {
        let file = only_file(TWO_HUNK_PATCH)?;
        let first = file
            .hunks
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing hunk"))?;
        assert_eq!(hunk_change_slices(first), vec![0..5]);
        let second = file
            .hunks
            .get(1)
            .ok_or_else(|| anyhow::anyhow!("missing hunk"))?;
        assert_eq!(hunk_change_slices(second), vec![0..5]);
        Ok(())
    }

    #[test]
    fn change_slices_split_at_context_between_runs() -> Result<()> {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,5 +1,5 @@\n one\n-two\n+TWO\n three\n-four\n+FOUR\n six\n";
        let file = only_file(patch)?;
        let hunk = file
            .hunks
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing hunk"))?;
        assert_eq!(hunk_change_slices(hunk), vec![0..4, 3..7]);
        Ok(())
    }

    #[test]
    fn rendering_one_slice_recomputes_headers() -> Result<()> {
        let file = only_file(TWO_HUNK_PATCH)?;
        let rendered = render_selected_slices(
            &file,
            &[SelectedSlice {
                hunk: 1,
                lines: 0..5,
            }],
        )?;
        assert_eq!(
            rendered,
            "diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -20,3 +20,5 @@\n mod tests {\n     fn existing() {}\n+\n+    fn added() {}\n }\n",
            "{rendered}"
        );
        Ok(())
    }

    #[test]
    fn rendering_accumulates_line_offsets_across_slices() -> Result<()> {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,4 @@\n one\n+added\n two\n three\n@@ -10,2 +11,3 @@\n ten\n+also\n eleven\n";
        let file = only_file(patch)?;
        let rendered = render_selected_slices(
            &file,
            &[
                SelectedSlice {
                    hunk: 0,
                    lines: 0..4,
                },
                SelectedSlice {
                    hunk: 1,
                    lines: 0..3,
                },
            ],
        )?;
        assert!(rendered.contains("@@ -1,3 +1,4 @@\n"), "{rendered}");
        assert!(rendered.contains("@@ -10,2 +11,3 @@\n"), "{rendered}");
        Ok(())
    }

    #[test]
    fn zero_length_ranges_use_the_preceding_line() -> Result<()> {
        let header = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n";
        let file = only_file(&format!(
            "{header}@@ -1,2 +1,4 @@\n+start\n base\n+middle\n end\n"
        ))?;
        let first = SelectedSlice {
            hunk: 0,
            lines: 0..1,
        };
        let second = SelectedSlice {
            hunk: 0,
            lines: 2..3,
        };
        assert_eq!(
            render_selected_slices(&file, std::slice::from_ref(&second))?,
            format!("{header}@@ -1,0 +2,1 @@\n+middle\n")
        );
        assert_eq!(
            render_selected_slices(&file, &[first, second])?,
            format!("{header}@@ -0,0 +1,1 @@\n+start\n@@ -1,0 +3,1 @@\n+middle\n")
        );
        let removed = only_file(&format!(
            "{header}@@ -1,4 +1,2 @@\n-start\n base\n-middle\n end\n"
        ))?;
        assert_eq!(
            render_selected_slices(
                &removed,
                &[
                    SelectedSlice {
                        hunk: 0,
                        lines: 0..1
                    },
                    SelectedSlice {
                        hunk: 0,
                        lines: 2..3
                    },
                ]
            )?,
            format!("{header}@@ -1,1 +0,0 @@\n-start\n@@ -3,1 +1,0 @@\n-middle\n")
        );
        for range in ["-0,0 +1,1", "-4,0 +5,1"] {
            let patch = format!("{header}@@ {range} @@\n+only\n");
            let inserted = only_file(&patch)?;
            assert_eq!(
                render_selected_slices(
                    &inserted,
                    &[SelectedSlice {
                        hunk: 0,
                        lines: 0..1
                    }]
                )?,
                patch
            );
        }
        Ok(())
    }

    #[test]
    fn rendering_rejects_reused_reversed_or_empty_slices() -> Result<()> {
        let file = only_file(TWO_HUNK_PATCH)?;
        let first = SelectedSlice {
            hunk: 0,
            lines: 0..5,
        };
        let second = SelectedSlice {
            hunk: 1,
            lines: 0..5,
        };
        assert!(render_selected_slices(&file, &[first.clone(), second.clone()]).is_ok());
        for invalid in [
            vec![first.clone(), first.clone()],
            vec![second, first],
            vec![SelectedSlice {
                hunk: 0,
                lines: 1..1,
            }],
        ] {
            assert!(
                render_selected_slices(&file, &invalid).is_err(),
                "{invalid:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn alternating_slices_round_trip_with_exact_coordinates_and_crlf_content() -> Result<()> {
        let changes = 1024;
        let count = changes * 2;
        let patch = format!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -2,{count} +2,{count} @@ demo\n{}",
            "--- old\r\n+++ new\r\n context\r\n".repeat(changes)
        );
        let file = only_file(&patch)?;
        let hunk = &file.hunks[0];
        for (i, chunk) in hunk.lines.chunks_exact(3).enumerate() {
            let n = 2 + 2 * i;
            assert_eq!((chunk[0].old_line, chunk[0].new_line), (Some(n), None));
            assert_eq!((chunk[1].old_line, chunk[1].new_line), (None, Some(n)));
            assert_eq!(
                (chunk[2].old_line, chunk[2].new_line),
                (Some(n + 1), Some(n + 1))
            );
        }
        let slices = hunk_change_slices(hunk)
            .into_iter()
            .step_by(2)
            .map(|lines| SelectedSlice { hunk: 0, lines })
            .collect::<Vec<_>>();
        let rendered = render_selected_slices(&file, &slices)?;
        assert_eq!(rendered.matches("+++ new\r\n").count(), changes / 2);
        let parsed = only_file(&rendered)?;
        assert_eq!(parsed.hunks.len(), changes / 2);
        for (i, hunk) in parsed.hunks.iter().enumerate() {
            let expected = if i == 0 { 2 } else { 1 + 4 * i };
            assert_eq!((hunk.old_start, hunk.new_start), (expected, expected));
        }
        Ok(())
    }

    #[test]
    fn rendering_is_byte_stable_for_repeated_calls() -> Result<()> {
        let file = only_file(TWO_HUNK_PATCH)?;
        let selected = [SelectedSlice {
            hunk: 1,
            lines: 0..5,
        }];
        assert_eq!(
            render_selected_slices(&file, &selected)?,
            render_selected_slices(&file, &selected)?
        );
        Ok(())
    }

    #[test]
    fn hunk_ranges_reject_duplicates_and_partial_bodies() -> Result<()> {
        let valid = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n context\n";
        assert_eq!(parse_unified_diff(valid)?.len(), 1);
        assert!(parse_unified_diff(&valid.replace(" context\n", "")).is_err());
        assert!(parse_unified_diff(&valid.replace("@@ -1,2 +1,2 @@", "@@ -1,2 @@")).is_err());
        for header in ["@@ -99,2 -1,2 +1,2 @@", "@@ -1,2 +99,2 +1,2 @@"] {
            assert!(
                parse_unified_diff(&valid.replace("@@ -1,2 +1,2 @@", header)).is_err(),
                "{header}"
            );
        }
        Ok(())
    }

    #[test]
    fn hunk_line_numbers_handle_boundaries() -> Result<()> {
        let prefix = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n";
        let insertion = format!("{prefix}@@ -0,0 +1,1 @@\n+new\n");
        assert_eq!(parse_unified_diff(&insertion)?.len(), 1);
        let max_line = format!("{prefix}@@ -{} +1 @@\n-old\n+new\n", usize::MAX);
        assert_eq!(parse_unified_diff(&max_line)?.len(), 1);
        let old_overflow = format!(
            "{prefix}@@ -{},2 +1,2 @@\n-old\n+new\n context\n",
            usize::MAX
        );
        let new_overflow = format!(
            "{prefix}@@ -1,2 +{},2 @@\n-old\n+new\n context\n",
            usize::MAX
        );
        assert!(parse_unified_diff(&old_overflow).is_err());
        assert!(parse_unified_diff(&new_overflow).is_err());
        let max_insertion = format!("{prefix}@@ -{},0 +{},1 @@\n+new\n", usize::MAX, usize::MAX);
        let file = only_file(&max_insertion)?;
        assert!(
            render_selected_slices(
                &file,
                &[SelectedSlice {
                    hunk: 0,
                    lines: 0..1
                }]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn parsing_rejects_unexpected_body_lines() {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n+two\nnot a diff line\n";
        assert!(parse_unified_diff(patch).is_err());
    }

    #[test]
    fn parsing_rejects_quoted_paths() {
        let patch = "diff --git \"a/odd name.txt\" \"b/odd name.txt\"\n";
        assert!(parse_unified_diff(patch).is_err());
    }

    #[test]
    fn parsing_keeps_binary_sections_hunkless() -> Result<()> {
        let patch = "diff --git a/blob.bin b/blob.bin\nindex 1111111..2222222 100644\nBinary files a/blob.bin and b/blob.bin differ\n";
        let file = only_file(patch)?;
        assert!(file.hunks.is_empty());
        assert_eq!(file.raw, patch);
        Ok(())
    }

    #[test]
    fn parsing_tracks_rename_paths() -> Result<()> {
        let patch = "diff --git a/old.rs b/new.rs\nsimilarity index 90%\nrename from old.rs\nrename to new.rs\n--- a/old.rs\n+++ b/new.rs\n@@ -1,1 +1,1 @@\n-one\n+two\n";
        let file = only_file(patch)?;
        assert_eq!(file.old_path, "old.rs");
        assert_eq!(file.new_path, "new.rs");
        assert!(file.header_has("rename from "));
        Ok(())
    }

    #[test]
    fn parsing_attaches_no_newline_marker_to_its_line() -> Result<()> {
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-one\n\\ No newline at end of file\n+two\n";
        let file = only_file(patch)?;
        let hunk = file
            .hunks
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing hunk"))?;
        let deletion = hunk
            .lines
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing deletion"))?;
        assert!(deletion.no_newline);
        Ok(())
    }
}
