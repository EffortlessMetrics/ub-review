use super::*;

fn record(id: &str) -> Record {
    [
        ("kind", "exposure_gap"),
        ("finding_id", id),
        ("owner", "ub-review/core"),
        ("reason", "test-case evidence"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), Value::String(value.to_owned())))
    .collect()
}

fn row(id: &str) -> String {
    format!(
        "[[suppressions]]\nkind = 'exposure_gap'\nfinding_id = '{id}'\nowner = 'ub-review/core'\nreason = 'test-case evidence'\n"
    )
}

fn change(before: Option<Record>, after: Option<Record>) -> Change {
    Change {
        owner: "ub-review/core".into(),
        reason: "Retain exact reviewed scope".into(),
        evidence: "issue 1286 focused test".into(),
        before,
        after,
    }
}

fn delta(rows: Vec<Change>) -> Result<Delta> {
    let mut text = format!(
        "schema = '{REQUEST}'\nsource_revision = '{}'\nripr_version = '{}'\n",
        "a".repeat(40),
        super::super::LOCAL_RIPR_VERSION
    );
    for c in rows {
        text.push_str("\n[[changes]]\n");
        // Each record is serialized under the named change table.
        for (key, value) in [
            ("owner", &c.owner),
            ("reason", &c.reason),
            ("evidence", &c.evidence),
        ] {
            text.push_str(&assignment(key, &Value::String(value.clone()), "\n"));
        }
        for (key, record) in [("before", c.before), ("after", c.after)] {
            if let Some(record) = record {
                text.push_str(&format!("[changes.{key}]\n"));
                for (name, value) in record {
                    text.push_str(&assignment(&name, &value, "\n"));
                }
            }
        }
    }
    Delta::parse(&text)
}

#[test]
fn large_append_is_deterministic_local_and_idempotent() -> Result<()> {
    let mut input = String::from("schema_version = 1\n# start\n");
    for n in 0..1024 {
        input.push_str(&row(&format!(
            "probe:synthetic.rs:predicate:{:08x}",
            (n * 509) % 1024
        )));
    }
    let changes = (0..8)
        .map(|i| {
            change(
                None,
                Some(record(&format!("probe:other.rs:predicate:{i:08x}"))),
            )
        })
        .collect::<Vec<_>>();
    let first = delta(changes.clone())?;
    let reordered = delta(changes.into_iter().rev().collect())?;
    let output = reconcile(&input, &first)?;
    assert!(output.starts_with(&input));
    assert_eq!(output, reconcile(&input, &reordered)?);
    let txn = receipt(&input, &output, &first)?;
    assert_eq!(txn.actual.added.len(), 8);
    assert_eq!(txn.actual.retained.len(), 1024);
    assert_eq!(txn.actual.unaffected_records_moved, 0);
    let (json, md) = encode(&txn)?;
    assert_eq!(
        (json.clone(), md.clone()),
        encode(&receipt(&input, &output, &reordered)?)?
    );
    assert!(md.len() < 2500);
    verify(&input, &output, &first, &json, &md)?;
    let second = receipt(&output, &output, &first)?;
    assert!(
        second.actual.added.is_empty()
            && second.actual.updated.is_empty()
            && second.actual.removed.is_empty()
    );
    assert_eq!(second.before.sha256, second.after.sha256);
    assert_eq!(second.actual.retained.len(), 1032);
    Ok(())
}

#[test]
fn comments_quoted_headers_unknown_fields_crlf_and_source_order_survive() -> Result<()> {
    let source = format!("schema_version = 1\n# group A\n{}# group B\n{}# final group\n{}",
        row("one").replace("reason = 'test-case evidence'", "reason = '''first line\n[[suppressions]]\n# part of value'''\nextra = [1, 2]   # annotation"),
        row("two").replace("owner = 'ub-review/core'", "owner = 'ub-review/core' # still useful"),
        row("three").replace("reason = 'test-case evidence'", "reason = 'test-case evidence' # last")).replace('\n',"\r\n");
    let current = audit(&source)?;
    let mut updated = record("three");
    updated.insert(
        "reason".into(),
        Value::String("Changed # with \"quotes\"".into()),
    );
    updated.insert("review_by".into(), Value::String("2026-12-31".into()));
    let request = delta(vec![
        change(Some(record("two")), None),
        change(Some(record("three")), Some(updated.clone())),
    ])?;
    let out = reconcile(&source, &request)?;
    let proof = receipt(&source, &out, &request)?;
    assert_eq!(proof.actual.retained, ["one"]);
    assert_eq!(proof.actual.removed, ["two"]);
    assert_eq!(proof.actual.updated, ["three"]);
    assert_eq!(proof.before.unknown_fields, 1);
    assert_eq!(proof.after.unknown_fields, 1);
    assert_eq!(source_surfaces(&source)?.1, source_surfaces(&out)?.1);
    assert_eq!(
        source_surfaces(&source)?.0["one"],
        source_surfaces(&out)?.0["one"]
    );
    assert!(!out.replace("\r\n", "").contains('\n'));
    let parsed = audit(&out)?;
    assert_eq!(parsed.rows["one"], current.rows["one"]);
    assert_eq!(parsed.rows["three"], updated);
    assert_eq!(reconcile(&source, &delta(vec![])?)?, source);
    Ok(())
}

#[test]
fn last_removal_and_first_addition_preserve_a_valid_ledger() -> Result<()> {
    let input = format!("schema_version = 1\n# header\n{}", row("only"));
    let remove = delta(vec![change(Some(record("only")), None)])?;
    let empty = reconcile(&input, &remove)?;
    assert_eq!(receipt(&input, &empty, &remove)?.after.records, 0);
    assert!(empty.contains("# header"));
    let add = delta(vec![change(None, Some(record("again")))])?;
    let output = reconcile(&empty, &add)?;
    assert_eq!(receipt(&empty, &output, &add)?.actual.added, ["again"]);
    assert!(output.contains("# header"));
    Ok(())
}

#[test]
fn reject_ambiguous_records_invalid_versions_and_changed_review_targets() -> Result<()> {
    let source = format!("schema_version = 1\n{}", row("key"));
    let remove = change(Some(record("key")), None);
    let request = delta(vec![remove.clone()])?;
    for invalid in [
        source.replace("schema_version = 1", "schema_version = 2"),
        source.replace("test-case evidence", ""),
        source.replace("finding_id", "other"),
        source.replace("ub-review/core", "unknown"),
        format!("{source}expires = '2026-02-30'\n"),
        format!("{source}schema_version = 2\n"),
        format!("{source}{}", row("key")),
        format!("{source}{}", row("key").replace("core", "other")),
    ] {
        assert!(reconcile(&invalid, &request).is_err(), "{invalid}");
    }
    assert!(delta(vec![remove.clone(), remove.clone()]).is_err());
    assert!(delta(vec![remove, change(None, Some(record("key")))]).is_err());
    assert!(delta(vec![change(None, None)]).is_err());
    assert!(delta(vec![change(Some(record("key")), Some(record("KEY")))]).is_err());
    let mut absent = change(Some(record("key")), None);
    absent.evidence.clear();
    assert!(delta(vec![absent]).is_err());
    Ok(())
}

#[test]
fn verifier_rejects_forged_receipts_reorders_and_unrequested_source_changes() -> Result<()> {
    let source = format!("schema_version = 1\n# group\n{}{}", row("a"), row("b"));
    let request = delta(vec![change(None, Some(record("c")))])?;
    let output = reconcile(&source, &request)?;
    let (json, md) = encode(&receipt(&source, &output, &request)?)?;
    for invalid in [
        output.replace(&row("a"), ""),
        output.replace("owner = 'ub-review/core'", "owner = 'elsewhere'"),
        output.replace("# group\n", ""),
        output.replace(
            &format!("{}{}", row("a"), row("b")),
            &format!("{}{}", row("b"), row("a")),
        ),
        format!("{output}{}", row("b")),
        output.replace("kind = 'exposure_gap'", "kind='exposure_gap'"),
    ] {
        assert_ne!(invalid, output);
        assert!(verify(&source, &invalid, &request, &json, &md).is_err());
    }
    for field in ["records", "sha256", "semantic_sha256"] {
        let mut bad: serde_json::Value = serde_json::from_slice(&json)?;
        bad["after"][field] = serde_json::json!(0);
        assert!(
            verify(
                &source,
                &output,
                &request,
                &serde_json::to_vec_pretty(&bad)?,
                &md
            )
            .is_err()
        );
    }
    assert!(verify(&source, &output, &request, &json, "forged").is_err());
    Ok(())
}

fn scratch(name: &str) -> Result<std::path::PathBuf> {
    let root = std::env::temp_dir().join(format!("ub-review-ledger-{name}-{}", std::process::id()));
    fs::create_dir(&root)?;
    Ok(root)
}

#[test]
fn failed_write_and_concurrent_edit_leave_the_live_source_intact() -> Result<()> {
    let root = scratch("interrupt")?;
    let path = root.join("ledger.toml");
    fs::write(&path, "initial")?;
    let error = replace_checked(&path, "initial", "new", || {
        anyhow::bail!("injected pre-rename failure")
    });
    assert!(error.is_err());
    assert_eq!(fs::read_to_string(&path)?, "initial");
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    let race = replace_checked(&path, "initial", "new", || {
        fs::write(&path, "other writer")?;
        Ok(())
    });
    assert!(race.is_err());
    assert_eq!(fs::read_to_string(&path)?, "other writer");
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn actual_entry_point_pins_source_applies_replays_and_rejects_forgery() -> Result<()> {
    let root = scratch("cli")?;
    fs::create_dir(root.join(".ripr"))?;
    let path = root.join(".ripr/suppressions.toml");
    let source = format!("schema_version = 1\n{}", row("original"));
    fs::write(&path, &source)?;
    for args in [
        vec!["init", "-q"],
        vec!["add", ".ripr/suppressions.toml"],
        vec![
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        super::super::git_bytes(&root, &args)?;
    }
    let revision = String::from_utf8(super::super::git_bytes(&root, &["rev-parse", "HEAD"])?)?;
    let manifest = format!(
        r#"schema = "{REQUEST}"
source_revision = "{}"
ripr_version = "{}"
[[changes]]
owner = "ub-review/core"
reason = "Remove only the reviewed record."
evidence = "test evidence"
[changes.before]
{}
"#,
        revision.trim(),
        super::super::LOCAL_RIPR_VERSION,
        toml::to_string(&record("original"))?
    );
    fs::write(root.join("request.toml"), &manifest)?;
    let invoke = |mode: &str, out: &str, extra: &[&str]| {
        run(
            &root,
            [mode, "--request", "request.toml", "--out", out]
                .into_iter()
                .chain(extra.iter().copied())
                .map(str::to_owned),
        )
    };
    invoke("plan", "preview", &[])?;
    assert_eq!(regular_text(&path)?, source);
    invoke("verify", "preview", &["--after", "preview/proposed.toml"])?;
    assert!(invoke("apply", "preview", &[]).is_err());
    assert_eq!(regular_text(&path)?, source);
    invoke("apply", "first", &[])?;
    invoke("verify", "first", &[])?;
    let expected = regular_text(&root.join("preview/proposed.toml"))?;
    assert_eq!(regular_text(&path)?, expected);
    invoke("apply", "second", &[])?;
    assert_eq!(regular_text(&path)?, expected);
    assert!(invoke("verify", "second", &[]).is_err());
    invoke("verify", "second", &["--before", ".ripr/suppressions.toml"])?;
    fs::write(root.join("first/receipt.json"), "{}")?;
    assert!(invoke("verify", "first", &[]).is_err());
    fs::write(&path, format!("{source}# other writer\n"))?;
    assert!(invoke("apply", "changed", &[]).is_err());
    assert_eq!(regular_text(&path)?, format!("{source}# other writer\n"));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn removing_consecutive_rows_preserves_one_group_separator_and_all_comments() -> Result<()> {
    let request = delta(vec![
        change(Some(record("two")), None),
        change(Some(record("three")), None),
    ])?;
    for newline in ["\n", "\r\n"] {
        let text = format!(
            "schema_version = 1\n\n{}\n\n# prior group\n\n{}\n{}\n{}",
            row("one"),
            row("two"),
            row("three"),
            row("four")
        )
        .replace('\n', newline);
        let expected = format!(
            "schema_version = 1\n\n{}\n\n# prior group\n\n{}",
            row("one"),
            row("four")
        )
        .replace('\n', newline);
        let out = reconcile(&text, &request)?;
        assert_eq!(out, expected);
        receipt(&text, &out, &request)?;
    }
    Ok(())
}

#[test]
fn nested_comments_survive_or_prevent_update_and_removal() -> Result<()> {
    let source = format!(
        "schema_version = 1\n{}labels = [\n '# text', # keep rationale\n 'b',\n]\n",
        row("one")
    );
    let original = audit(&source)?.rows.remove("one").context("missing row")?;
    let mut after = original.clone();
    after.insert("labels".into(), Value::Array(vec![]));
    for target in [Some(after), None] {
        let request = delta(vec![change(Some(original.clone()), target)])?;
        assert!(reconcile(&source, &request).is_err());
    }
    let plain = source.replace(" # keep rationale", "");
    let remove = delta(vec![change(Some(original), None)])?;
    let removed = reconcile(&plain, &remove)?;
    receipt(&plain, &removed, &remove)?;
    assert_eq!(source_surfaces(&source)?.1, ["# keep rationale"]);
    assert!(source_surfaces(&plain)?.1.is_empty());
    Ok(())
}

#[test]
fn metadata_cannot_escape_its_row_or_disappear_in_json() -> Result<()> {
    let row = row("one");
    let nested = format!("schema_version = 1\n{row}[suppressions.extra]\ndetail = 'private'\n");
    let before = audit(&nested)?.rows.remove("one").context("missing row")?;
    let request = delta(vec![change(Some(before), None)])?;
    assert!(reconcile(&nested, &request).is_err());
    Ok(())
}

#[test]
fn nonfinite_metadata_never_becomes_json_null() -> Result<()> {
    let row = row("one");
    for value in ["inf", "[-inf]", "{ more = [nan] }"] {
        let invalid = format!("schema_version = 1\n{row}extra = {value}\n");
        assert!(audit(&invalid).is_err(), "{value}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_ledger_directory_cannot_replace_another_checkouts_bytes() -> Result<()> {
    use std::os::unix::fs::symlink;
    let root = scratch("linked")?;
    let other = root.join("other");
    fs::create_dir(&other)?;
    let dest = other.join("suppressions.toml");
    fs::write(&dest, "untouched")?;
    let local = root.join(".ripr");
    symlink(&other, &local)?;
    let result = replace_checked(&local.join("suppressions.toml"), "untouched", "new", || {
        Ok(())
    });
    let bytes = fs::read_to_string(&dest)?;
    fs::remove_dir_all(root)?;
    assert!(result.is_err());
    assert_eq!(bytes, "untouched");
    Ok(())
}

#[cfg(unix)]
#[test]
fn swapped_directory_before_rename_does_not_touch_the_replacement() -> Result<()> {
    use std::os::unix::fs::symlink;
    let root = scratch("redirected")?;
    let local = root.join(".ripr");
    let prior = root.join("prior");
    let other = root.join("other");
    for dir in [&local, &other] {
        fs::create_dir(dir)?;
        fs::write(dir.join("suppressions.toml"), "original")?;
    }
    // Even matching source and pending bytes in the other tree cannot
    // redirect the rename or error cleanup across checkouts.
    let decoy = other.join(format!(".ripr-ledger-{}.pending", std::process::id()));
    fs::write(&decoy, "new")?;
    let result = replace_checked(&local.join("suppressions.toml"), "original", "new", || {
        fs::rename(&local, &prior)?;
        symlink(&other, &local)?;
        Ok(())
    });
    assert!(result.is_err());
    for dir in [&other, &prior] {
        assert_eq!(regular_text(&dir.join("suppressions.toml"))?, "original");
    }
    assert_eq!(regular_text(&decoy)?, "new");
    fs::remove_dir_all(root)?;
    Ok(())
}
