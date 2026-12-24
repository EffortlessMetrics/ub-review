//! Source-preserving RIPR suppression reconciliation (#1286).
//!
//! This command applies an explicit, reviewed delta. It does not select IDs
//! from a diff, determine whether a suppression is justified, or run the gate.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::Date;
use toml::{Spanned, Value};

const REQUEST: &str = "ub-review.ripr_suppression_delta.v1";
const RECEIPT: &str = "ub-review.ripr_suppression_change.v1";
const PARSER: &str = "toml-source-spans-v1";
const FIELDS: &[&str] = &[
    "kind",
    "finding_id",
    "owner",
    "reason",
    "scope",
    "expected_visibility",
    "static_class",
    "created_at",
    "last_seen",
    "review_by",
    "expires",
];
type Record = BTreeMap<String, Value>;
type Records = BTreeMap<String, Record>;
type Located = BTreeMap<Spanned<String>, Spanned<Value>>;

#[derive(Deserialize)]
struct Source {
    schema_version: u32,
    suppressions: Spanned<Vec<Spanned<Located>>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    owner: String,
    reason: String,
    evidence: String,
    before: Option<Record>,
    after: Option<Record>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    source_revision: String,
    ripr_version: String,
    #[serde(default)]
    changes: Vec<Change>,
}

#[derive(Debug)]
struct Delta {
    source_revision: String,
    changes: BTreeMap<String, Change>,
}

fn nonempty<'a>(row: &'a Record, field: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing non-empty string `{field}`"))
}

// Reject metadata that would be rendered as JSON null in an exact receipt.
fn finite(value: &Value) -> bool {
    match value {
        Value::Float(number) => number.is_finite(),
        Value::Array(items) => items.iter().all(finite),
        Value::Table(fields) => fields.values().all(finite),
        _ => true,
    }
}

fn record_id(row: &Record) -> Result<&str> {
    ensure!(row.values().all(finite), "non-finite TOML metadata");
    for field in FIELDS {
        if matches!(*field, "kind" | "finding_id" | "owner" | "reason") || row.contains_key(*field)
        {
            nonempty(row, field)?;
        }
    }
    if let Some(version) = row.get("schema_version") {
        ensure!(version.as_integer() == Some(1), "unsupported record schema");
    }
    let id = nonempty(row, "finding_id")?;
    ensure!(
        !id.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid exact finding_id"
    );
    let parse_date = |field: &str| -> Result<Option<Date>> {
        row.get(field)
            .map(|_| {
                Date::parse(
                    nonempty(row, field)?,
                    time::macros::format_description!("[year]-[month]-[day]"),
                )
                .with_context(|| format!("invalid {field} in {id}"))
            })
            .transpose()
    };
    let created = parse_date("created_at")?;
    let seen = parse_date("last_seen")?;
    let review = parse_date("review_by")?;
    let expires = parse_date("expires")?;
    for (earlier, later) in [
        (created, seen),
        (created, review),
        (review, expires),
        (created, expires),
    ] {
        if let (Some(a), Some(b)) = (earlier, later) {
            ensure!(a <= b, "inconsistent dates in {id}");
        }
    }
    Ok(id)
}

impl Delta {
    fn parse(text: &str) -> Result<Self> {
        let Request {
            schema,
            source_revision,
            ripr_version,
            changes,
        } = toml::from_str(text)?;
        ensure!(schema == REQUEST, "unsupported request schema {schema}");
        ensure!(
            ripr_version == super::LOCAL_RIPR_VERSION,
            "RIPR version mismatch"
        );
        ensure!(
            source_revision.len() == 40 && source_revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "source_revision must be a full commit OID"
        );
        let mut indexed = BTreeMap::new();
        for change in changes {
            ensure!(
                [&change.owner, &change.reason, &change.evidence]
                    .iter()
                    .all(|v| !v.trim().is_empty()),
                "every change needs an owner, reason and evidence"
            );
            let before = change.before.as_ref().map(record_id).transpose()?;
            let after = change.after.as_ref().map(record_id).transpose()?;
            let id = before
                .or(after)
                .context("change requires a complete before or after record")?;
            if let (Some(old), Some(new)) = (before, after) {
                ensure!(old == new, "updates must keep the exact finding ID");
            }
            let key = id.to_owned();
            ensure!(
                indexed.insert(key.clone(), change).is_none(),
                "duplicate or conflicting request for {key}"
            );
        }
        Ok(Self {
            source_revision,
            changes: indexed,
        })
    }
}

fn indexed_record(fields: &Located) -> Record {
    fields
        .iter()
        .map(|(key, value)| (key.get_ref().clone(), value.get_ref().clone()))
        .collect()
}

// A statement owns its line break only if no comment shares the line.
// A span from the TOML parser also covers embedded newlines in a string.
// A line inside a multiline reason can never become a new record header.
fn removal(source: &str, statement: Range<usize>) -> Result<Range<usize>> {
    let start = source[..statement.start].rfind('\n').map_or(0, |i| i + 1);
    let end = source[statement.end..]
        .find('\n')
        .map_or(source.len(), |i| statement.end + i + 1);
    let tail = source[statement.end..end].trim();
    ensure!(
        source[start..statement.start].trim().is_empty()
            && (tail.is_empty() || tail.starts_with('#')),
        "cannot safely isolate TOML statement"
    );
    Ok(if tail.is_empty() {
        start..end
    } else {
        statement
    })
}

fn assignment(key: &str, value: &Value, newline: &str) -> String {
    let key = if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        key.to_owned()
    } else {
        Value::String(key.to_owned()).to_string()
    };
    format!("{key} = {value}{newline}")
}

fn reconcile(source: &str, delta: &Delta) -> Result<String> {
    let document: Source = toml::from_str(source).context("parse source ledger")?;
    ensure!(
        document.schema_version == 1,
        "unsupported suppression schema"
    );
    let mut seen = BTreeSet::new();
    let mut edits = Vec::<(Range<usize>, String)>::new();
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut remaining = document.suppressions.get_ref().len();
    if remaining == 0 && delta.changes.values().any(|c| c.after.is_some()) {
        let span = document.suppressions.span();
        let start = source[..span.start].rfind('\n').map_or(0, |i| i + 1);
        ensure!(
            source[span.clone()].trim() == "[]"
                && source[start..span.start]
                    .split_once('=')
                    .is_some_and(
                        |(key, tail)| key.trim() == "suppressions" && tail.trim().is_empty()
                    ),
            "cannot safely replace complex empty array"
        );
        edits.push((removal(source, start..span.end)?, String::new()));
    }
    for row in document.suppressions.into_inner() {
        let header = row.span();
        ensure!(
            source[header.clone()].starts_with("[["),
            "expected an array of suppression tables"
        );
        let record = indexed_record(row.get_ref());
        let id = record_id(&record)?;
        ensure!(
            seen.insert(id.to_owned()),
            "duplicate or conflicting finding_id {id}"
        );
        let Some(request) = delta.changes.get(id) else {
            continue;
        };
        if request.after.as_ref() == Some(&record) {
            continue;
        }
        ensure!(
            request.before.as_ref() == Some(&record),
            "record changed since review or conflicting addition: {id}"
        );
        if request.after.is_none() {
            remaining -= 1;
            // Remove at most one empty separator immediately before a
            // deleted table. Preserve comments, indentation and any
            // additional spacing that may belong to a group.
            let mut span = removal(source, header.clone())?;
            let before = &source[..span.start];
            if before.ends_with("\n\r\n") {
                span.start -= 2;
            } else if before.ends_with("\n\n") {
                span.start -= 1;
            }
            edits.push((span, String::new()));
        }
        let mut additions = String::new();
        if let Some(after) = &request.after {
            for (key, value) in after {
                if !record.contains_key(key) {
                    additions.push_str(&assignment(key, value, newline));
                }
            }
        }
        if !additions.is_empty() {
            let offset = source[header.end..]
                .find('\n')
                .context("unterminated table header")?
                + header.end
                + 1;
            edits.push((offset..offset, additions));
        }
        for (key, value) in row.get_ref() {
            match request
                .after
                .as_ref()
                .and_then(|after| after.get(key.get_ref()))
            {
                None => edits.push((
                    removal(source, key.span().start..value.span().end)?,
                    String::new(),
                )),
                Some(updated) if updated != value.get_ref() => {
                    edits.push((value.span(), updated.to_string()));
                }
                _ => {}
            }
        }
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut result = String::with_capacity(source.len());
    let mut cursor = 0;
    for (span, replacement) in edits {
        ensure!(span.start >= cursor, "overlapping or unsupported edits");
        result.push_str(&source[cursor..span.start]);
        result.push_str(&replacement);
        cursor = span.end;
    }
    result.push_str(&source[cursor..]);
    for (id, request) in &delta.changes {
        if seen.contains(id) {
            continue;
        }
        let Some(row) = &request.after else { continue };
        remaining += 1;
        ensure!(request.before.is_none(), "missing update target {id}");
        if !result.ends_with('\n') {
            result.push_str(newline);
        }
        result.push_str(newline);
        result.push_str("[[suppressions]]");
        result.push_str(newline);
        for (key, value) in row {
            result.push_str(&assignment(key, value, newline));
        }
    }
    if !seen.is_empty() && remaining == 0 {
        if !result.ends_with('\n') {
            result.push_str(newline);
        }
        result.push_str("suppressions = []");
        result.push_str(newline);
    }
    ensure!(
        comments(source) == comments(&result),
        "edit would discard an embedded TOML comment"
    );
    Ok(result)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Serialize)]
struct Inventory {
    bytes: usize,
    sha256: String,
    semantic_sha256: String,
    schema_version: i64,
    records: usize,
    unknown_fields: usize,
    malformed: usize,
    duplicates: usize,
    conflicts: usize,
}

struct Audit {
    rows: Records,
    order: Vec<String>,
    inventory: Inventory,
}

// Independently parse the plain TOML document. No edit spans, claimed IDs,
// retained counts or digests from the transaction enter this calculation.
fn audit(text: &str) -> Result<Audit> {
    let document: Value = toml::from_str(text).context("parse ledger for independent audit")?;
    let schema_version = document
        .get("schema_version")
        .and_then(Value::as_integer)
        .context("missing schema")?;
    ensure!(schema_version == 1, "unsupported suppression schema");
    let records = document
        .get("suppressions")
        .and_then(Value::as_array)
        .context("missing suppression tables")?;
    let mut rows = BTreeMap::new();
    let mut order = Vec::new();
    let mut unknown_fields = 0;
    for row in records {
        let record: Record = row
            .as_table()
            .context("invalid suppression record")?
            .clone()
            .into_iter()
            .collect();
        let id = record_id(&record)?.to_owned();
        unknown_fields += record
            .keys()
            .filter(|k| !FIELDS.contains(&k.as_str()))
            .count();
        order.push(id.clone());
        ensure!(
            rows.insert(id.clone(), record).is_none(),
            "duplicate or conflicting finding_id {id}"
        );
    }
    let inventory = Inventory {
        bytes: text.len(),
        sha256: digest(text.as_bytes()),
        semantic_sha256: digest(toml::to_string(&rows)?.as_bytes()),
        schema_version,
        records: rows.len(),
        unknown_fields,
        malformed: 0,
        duplicates: 0,
        conflicts: 0,
    };
    Ok(Audit {
        rows,
        order,
        inventory,
    })
}

#[derive(Debug, Default, Serialize)]
struct Difference {
    added: Vec<String>,
    removed: Vec<String>,
    updated: Vec<String>,
    retained: Vec<String>,
    unaffected_records_moved: usize,
}

fn difference(before: &Audit, after: &Audit) -> Difference {
    let mut result = Difference::default();
    for (id, row) in &before.rows {
        match after.rows.get(id) {
            None => result.removed.push(id.clone()),
            Some(other) if row != other => result.updated.push(id.clone()),
            Some(_) => result.retained.push(id.clone()),
        }
    }
    result.added = after
        .rows
        .keys()
        .filter(|id| !before.rows.contains_key(*id))
        .cloned()
        .collect();
    let retained = result.retained.iter().collect::<BTreeSet<_>>();
    let old = before.order.iter().filter(|id| retained.contains(id));
    let new = after.order.iter().filter(|id| retained.contains(id));
    result.unaffected_records_moved = old.zip(new).filter(|(a, b)| a != b).count();
    result
}

#[derive(Serialize)]
struct Receipt<'a> {
    schema: &'static str,
    parser: &'static str,
    ripr_version: &'static str,
    source_revision: &'a str,
    requested: &'a BTreeMap<String, Change>,
    before: Inventory,
    after: Inventory,
    actual: Difference,
    idempotent: bool,
}

fn receipt<'a>(before: &str, after: &str, delta: &'a Delta) -> Result<Receipt<'a>> {
    let old = audit(before)?;
    let new = audit(after)?;
    let actual = difference(&old, &new);
    for id in actual
        .added
        .iter()
        .chain(&actual.removed)
        .chain(&actual.updated)
    {
        let change = delta
            .changes
            .get(id)
            .with_context(|| format!("unrequested change to {id}"))?;
        ensure!(
            change.before.as_ref() == old.rows.get(id) && change.after.as_ref() == new.rows.get(id),
            "unrequested metadata change to {id}"
        );
    }
    for (id, change) in &delta.changes {
        ensure!(
            new.rows.get(id) == change.after.as_ref(),
            "requested result missing for {id}"
        );
    }
    ensure!(
        actual.unaffected_records_moved == 0,
        "retained suppression rows moved"
    );
    ensure!(
        reconcile(before, delta)? == after,
        "undeclared movement, formatting or comment change"
    );
    ensure!(
        reconcile(after, delta)? == after,
        "replay changed ledger bytes"
    );
    Ok(Receipt {
        schema: RECEIPT,
        parser: PARSER,
        ripr_version: super::LOCAL_RIPR_VERSION,
        source_revision: &delta.source_revision,
        requested: &delta.changes,
        before: old.inventory,
        after: new.inventory,
        actual,
        idempotent: true,
    })
}

fn summary(
    heading: &str,
    revision: &str,
    before: &Inventory,
    after: &Inventory,
    changes: &Difference,
) -> String {
    let mut text = format!(
        "# {heading}\n\nSource `{revision}` · RIPR `{}`\n\n\
         | Before | After | Added | Removed | Updated | Retained | Retained rows moved |\n\
         | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n\
         | {} | {} | {} | {} | {} | {} | {} |\n\n\
         Input SHA-256 `{}`\n\nOutput SHA-256 `{}`\n\n\
         Input semantic SHA-256 `{}`\n\nOutput semantic SHA-256 `{}`\n\n",
        super::LOCAL_RIPR_VERSION,
        before.records,
        after.records,
        changes.added.len(),
        changes.removed.len(),
        changes.updated.len(),
        changes.retained.len(),
        changes.unaffected_records_moved,
        before.sha256,
        after.sha256,
        before.semantic_sha256,
        after.semantic_sha256
    );
    let mut groups = BTreeMap::<(String, &str), usize>::new();
    for (op, ids) in [
        ("add", &changes.added),
        ("remove", &changes.removed),
        ("update", &changes.updated),
    ] {
        for id in ids {
            let token = id.split(':').nth(1).unwrap_or("other");
            let safe = token
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                .take(80)
                .collect::<String>();
            *groups.entry((safe, op)).or_default() += 1;
        }
    }
    if !groups.is_empty() {
        text.push_str("## Changes by source token\n\n");
        for ((token, op), count) in groups.iter().take(20) {
            text.push_str(&format!("- `{token}` · {op} {count}\n"));
        }
        if groups.len() > 20 {
            text.push_str(&format!(
                "- {} more groups in the JSON receipt\n",
                groups.len() - 20
            ));
        }
    }
    text
}

fn encode(proof: &Receipt<'_>) -> Result<(Vec<u8>, String)> {
    let mut bytes = serde_json::to_vec_pretty(proof)?;
    bytes.push(b'\n');
    let mut detail = summary(
        "RIPR suppression transaction",
        proof.source_revision,
        &proof.before,
        &proof.after,
        &proof.actual,
    );
    detail.push_str("\nThe JSON receipt lists the exact requests, owners, evidence and resulting IDs. Replay preserved the output bytes. Verify against the actual file before relying on this comparison.\n");
    Ok((bytes, detail))
}

fn verify(before: &str, after: &str, delta: &Delta, json: &[u8], markdown: &str) -> Result<()> {
    let (bytes, summary) = encode(&receipt(before, after, delta)?)?;
    ensure!(
        bytes == json,
        "JSON receipt differs from independent reconstruction"
    );
    ensure!(
        summary == markdown,
        "Markdown summary differs from independent reconstruction"
    );
    Ok(())
}

fn ledger_directory(path: &Path) -> Result<()> {
    let directory = path.parent().context("ledger has no parent")?;
    ensure!(
        fs::symlink_metadata(directory)?.file_type().is_dir(),
        "expected a real ledger directory at {}",
        directory.display()
    );
    Ok(())
}

fn regular_text(path: &Path) -> Result<String> {
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_file(),
        "expected a regular file at {}",
        path.display()
    );
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

// Keep all fallible writes on the same filesystem as the destination. The
// production hook does nothing. Tests inject failure immediately before the
// compare and rename, without changing the source or relying on permissions.
fn replace_checked(
    path: &Path,
    old: &str,
    new: &str,
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ledger_directory(path)?;
    ensure!(
        regular_text(path)? == old,
        "ledger changed while preparing transaction"
    );
    if old == new {
        return Ok(());
    }
    let pending = path.with_file_name(format!(".ripr-ledger-{}.pending", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    let result = (|| {
        file.set_permissions(fs::metadata(path)?.permissions())?;
        file.write_all(new.as_bytes())?;
        file.sync_all()?;
        drop(file);
        before_commit()?;
        ledger_directory(path)?;
        ensure!(regular_text(&pending)? == new, "pending ledger changed");
        ensure!(
            regular_text(path)? == old,
            "ledger changed before replacement"
        );
        fs::rename(&pending, path).context("atomically replace suppression ledger")
    })();
    if result.is_err() {
        ledger_directory(path)?;
        fs::remove_file(&pending).context("clean owned pending ledger after failed write")?;
    }
    result
}

fn read_revision(root: &Path, revision: &str) -> Result<String> {
    ensure!(
        revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a full commit OID"
    );
    let kind = super::git_bytes(root, &["--no-replace-objects", "cat-file", "-t", revision])?;
    ensure!(
        kind == b"commit\n",
        "source must resolve directly to a commit"
    );
    let bytes = super::git_bytes(
        root,
        &[
            "--no-replace-objects",
            "cat-file",
            "blob",
            &format!("{revision}:.ripr/suppressions.toml"),
        ],
    )?;
    String::from_utf8(bytes).context("non-UTF8 ledger")
}

fn publish(out: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let path = out.join(name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("create {}; use a fresh evidence directory", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

// Compare retained record bytes and the comment stream independently of
// Git's hunk alignment. Ignore # inside a quoted or multiline TOML value.
// Obtain comment tokens from TOML's lexer, including comments embedded
// inside arrays. Quoted # characters belong to their string token.
fn comments(text: &str) -> Vec<&str> {
    toml_parser::Source::new(text)
        .lex()
        .filter(|token| token.kind() == toml_parser::lexer::TokenKind::Comment)
        .map(|token| &text[token.span().start()..token.span().end()])
        .collect()
}

fn source_surfaces(text: &str) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    let document: Source = toml::from_str(text)?;
    let mut records = BTreeMap::new();
    for row in document.suppressions.into_inner() {
        let record = indexed_record(row.get_ref());
        let id = record_id(&record)?.to_owned();
        let end = row
            .get_ref()
            .values()
            .map(|v| v.span().end)
            .max()
            .context("empty row")?;
        records.insert(id, digest(&text.as_bytes()[row.span().start..end]));
    }
    Ok((
        records,
        comments(text).into_iter().map(str::to_owned).collect(),
    ))
}

// This separate, read-only report exposes historical churn. It is never a
// request or a successful verification of source preservation.
fn history(root: &Path, before: &str, after: &str, out: &Path) -> Result<()> {
    let original = read_revision(root, before)?;
    let target = read_revision(root, after)?;
    let old = audit(&original)?;
    let new = audit(&target)?;
    let changes = difference(&old, &new);
    let (old_bytes, old_comments) = source_surfaces(&original)?;
    let (new_bytes, new_comments) = source_surfaces(&target)?;
    let rewritten = changes
        .retained
        .iter()
        .filter(|id| old_bytes.get(*id) != new_bytes.get(*id))
        .count();
    let comments_changed = old_comments != new_comments;
    let records = changes
        .added
        .iter()
        .chain(&changes.updated)
        .chain(&changes.removed)
        .map(|id| {
            (
                id,
                serde_json::json!({"before":old.rows.get(id),"after":new.rows.get(id)}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut report = summary(
        "Historical RIPR comparison",
        before,
        &old.inventory,
        &new.inventory,
        &changes,
    );
    report.push_str(&format!("\nCompared with `{after}`. This read-only inventory does not authorize movement or suppression.\n"));
    report.push_str(&format!(
        "\nThe comparison found {rewritten} rewritten retained record bodies. It counted {} comment lines before and {} after. {}\n",
        old_comments.len(), new_comments.len(),
        if comments_changed { "The comment stream changed." } else { "The comment stream was preserved." }
    ));
    let value = serde_json::json!({
        "retained_bodies_rewritten":rewritten, "comments_changed":comments_changed,
        "comment_lines_before":old_comments.len(), "comment_lines_after":new_comments.len(),
        "schema":"ub-review.ripr_suppression_history.v1", "parser":PARSER, "source_revision":before,
        "target_revision":after, "before":old.inventory, "after":new.inventory, "actual":changes,
        "records":records,"policy_authority":false,
    });
    fs::create_dir_all(out)?;
    publish(out, "history.json", &serde_json::to_vec_pretty(&value)?)?;
    publish(out, "history.md", report.as_bytes())?;
    print!("{report}");
    ensure!(
        changes.unaffected_records_moved == 0,
        "historical retained rows moved"
    );
    ensure!(
        !comments_changed && rewritten == 0,
        "historical comparison contains unapproved comment or format changes"
    );
    Ok(())
}

pub(super) fn run(root: &Path, mut args: impl Iterator<Item = String>) -> Result<()> {
    let mode = args
        .next()
        .context("expected plan, apply, verify or history")?;
    let mut flags = BTreeMap::new();
    while let Some(name) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("missing value for {name}"))?;
        ensure!(
            flags.insert(name.clone(), value).is_none(),
            "duplicate option {name}"
        );
    }
    let take = |flags: &mut BTreeMap<String, String>, key: &str| -> Result<String> {
        flags.remove(key).with_context(|| format!("expected {key}"))
    };
    let out = root.join(take(&mut flags, "--out")?);
    if mode == "history" {
        let old = take(&mut flags, "--before")?;
        let new = take(&mut flags, "--after")?;
        ensure!(flags.is_empty(), "unexpected history option");
        return history(root, &old, &new, &out);
    }
    ensure!(
        matches!(mode.as_str(), "apply" | "plan" | "verify"),
        "expected plan, apply, verify or history"
    );
    let request = root.join(take(&mut flags, "--request")?);
    let after = flags.remove("--after").map(|path| root.join(path));
    let prior = flags.remove("--before").map(|path| root.join(path));
    ensure!(
        flags.is_empty() && (mode == "verify" || (after.is_none() && prior.is_none())),
        "unsupported option"
    );
    let manifest = regular_text(&request)?;
    let delta = Delta::parse(&manifest)?;
    let source = read_revision(root, &delta.source_revision)?;
    let pinned = audit(&source)?;
    for (id, change) in &delta.changes {
        ensure!(
            change.before.as_ref() == pinned.rows.get(id),
            "requested before record differs from the pinned source: {id}"
        );
    }
    let desired = reconcile(&source, &delta)?;
    let ledger = root.join(".ripr/suppressions.toml");
    ledger_directory(&ledger)?;
    if mode == "verify" {
        let result = regular_text(after.as_deref().unwrap_or(&ledger))?;
        ensure!(
            result == desired,
            "file does not match the exact requested bytes"
        );
        let json = regular_text(&out.join("receipt.json"))?;
        let md = regular_text(&out.join("summary.md"))?;
        let prior_bytes = prior.as_deref().map(regular_text).transpose()?;
        let input = prior_bytes.as_deref().unwrap_or(&source);
        ensure!(
            input == source || input == desired,
            "unrecognized transaction input"
        );
        verify(input, &result, &delta, json.as_bytes(), &md)?;
        println!("verified the exact RIPR suppression transaction");
        return Ok(());
    }
    let current = regular_text(&ledger)?;
    ensure!(
        current == source || current == desired,
        "live ledger differs from the pinned source and requested result"
    );
    let (json, md) = encode(&receipt(&current, &desired, &delta)?)?;
    fs::create_dir_all(&out)?;
    publish(&out, "receipt.json", &json)?;
    publish(&out, "summary.md", md.as_bytes())?;
    if mode == "apply" {
        replace_checked(&ledger, &current, &desired, || {
            ensure!(
                regular_text(&request)? == manifest,
                "request changed before replacement"
            );
            Ok(())
        })?;
    } else {
        publish(&out, "proposed.toml", desired.as_bytes())?;
    }
    print!("{md}");
    Ok(())
}

#[cfg(test)]
mod tests;
