//! Shadow-only receipt for two fresh, separately captured reports.
//! It compares canonical wire bytes, never scheduling decisions or gate outcomes.
//! The caller must independently bind both executions to the same immutable packet.
use super::{ADMISSION, EVENTS, SNAPSHOT, packet_input, report_output, strict_json};
use crate::RevisionRef;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_REPORT_BYTES: usize = 512 * 1024;
const RECEIPT_SCHEMA: &str = "ub-review.task_projection_migration_receipt.v1";

pub(super) enum Capture<'a> {
    Unavailable,
    Completed { exit: u8, stdout: &'a [u8] },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Observation {
    Available {
        exit: u8,
        bytes: usize,
        sha256: String,
        input_complete: bool,
    },
    NoProcessResult,
    NoReport,
    ReportTooLarge,
    InvalidReport,
    NoncanonicalReport,
    UnboundRevision,
    WrongRevision,
    ExitDisagreesWithReport,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Comparison {
    Match,
    MatchUnavailableInput,
    Mismatch,
    Unavailable,
}

#[derive(Serialize)]
pub(super) struct Receipt {
    schema: &'static str,
    authority: &'static str,
    capture_scope: &'static str,
    comparison: Comparison,
    revision: Option<RevisionRef>,
    python: Observation,
    rust: Observation,
}

fn exact_fields(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == fields.len() && fields.iter().all(|key| o.contains_key(*key)))
}

fn sha256_shape(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn finding_rows(rows: &Value) -> Option<usize> {
    let rows = rows.as_array()?;
    (rows.len() <= 256
        && rows.iter().all(|row| {
            exact_fields(row, &["code", "artifact", "identity"])
                && ["code", "artifact", "identity"]
                    .iter()
                    .all(|key| row[*key].is_string())
        }))
    .then_some(rows.len())
}

// This is an envelope/corpus check, not verification that caller-supplied
// process outputs are fresh. No amount of report fields can prove that.
fn review_input_complete(report: &Value) -> Option<bool> {
    if !exact_fields(
        report,
        &[
            "authority",
            "counts",
            "coverage",
            "input_unavailable",
            "issue_count_retained",
            "issues",
            "issues_truncated",
            "mode",
            "observations",
            "observations_truncated",
            "packet_kind",
            "revision",
            "schema",
            "similar_command_candidates",
            "similar_groups_truncated",
            "source_artifacts",
            "status",
        ],
    ) || report["mode"] != "current"
        || report["packet_kind"] != "review"
    {
        return None;
    }
    let counts = &report["counts"];
    if !exact_fields(
        counts,
        &[
            "executed_proof_command_tasks",
            "executed_sensor_tasks",
            "ledger_tasks",
            "portfolio_candidates",
            "proof_receipts",
            "queue_tasks",
        ],
    ) || !counts
        .as_object()?
        .values()
        .all(|v| v.is_null() || v.as_u64().is_some())
    {
        return None;
    }
    let coverage = report["coverage"].as_object()?;
    if coverage.len() > packet_input::INPUT_FILES + 24 || !coverage.values().all(Value::is_string) {
        return None;
    }
    let row_count = finding_rows(&report["issues"])?;
    if usize::try_from(report["issue_count_retained"].as_u64()?).ok()? != row_count {
        return None;
    }
    finding_rows(&report["observations"])?;
    let similarity = report["similar_command_candidates"].as_array()?;
    if similarity.len() > 256
        || !similarity.iter().all(|r| {
            exact_fields(
                r,
                &["candidate_fingerprint", "receipt_references", "equivalence"],
            ) && r["candidate_fingerprint"]
                .as_str()
                .is_some_and(sha256_shape)
                && r["equivalence"] == "unproven"
                && r["receipt_references"].as_array().is_some_and(|a| {
                    (2..=super::MAX_TASKS).contains(&a.len()) && a.iter().all(Value::is_string)
                })
        })
    {
        return None;
    }
    let sources = report["source_artifacts"].as_array()?;
    if sources.len() > packet_input::INPUT_FILES {
        return None;
    }
    let mut paths = BTreeSet::new();
    let mut total = 0_u64;
    for source in sources {
        if !exact_fields(source, &["path", "bytes", "sha256"]) {
            return None;
        }
        let path = source["path"].as_str()?;
        let bytes = source["bytes"].as_u64()?;
        if !source["sha256"].as_str().is_some_and(sha256_shape)
            || path.contains('\\')
            || path.contains(':')
            || path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || !matches!(coverage.get(path)?.as_str()?, "read" | "invalid")
            || !paths.insert(path)
            || bytes > packet_input::FILE_BYTES
        {
            return None;
        }
        total = total.checked_add(bytes)?;
    }
    if coverage
        .iter()
        .any(|(path, state)| state == "read" && !paths.contains(path.as_str()))
    {
        return None;
    }
    if total > packet_input::INPUT_BYTES
        || !paths.contains(ADMISSION)
        || coverage.get(ADMISSION)?.as_str()? != "read"
        || !coverage.contains_key(EVENTS)
        || !coverage.contains_key(SNAPSHOT)
    {
        return None;
    }
    // All three flags must be present, even if an early one is already true.
    let (issues_truncated, observations_truncated, similar_groups_truncated) = (
        report["issues_truncated"].as_bool()?,
        report["observations_truncated"].as_bool()?,
        report["similar_groups_truncated"].as_bool()?,
    );
    let replay_verified = match coverage.get("task_ledger")?.as_str()? {
        "replay_verified" => {
            if ![EVENTS, SNAPSHOT].iter().all(|p| {
                paths.contains(p) && coverage.get(*p).and_then(Value::as_str) == Some("read")
            }) || [
                "ledger_tasks",
                "executed_proof_command_tasks",
                "executed_sensor_tasks",
            ]
            .iter()
            .any(|k| counts[*k].is_null())
            {
                return None;
            }
            true
        }
        "unverifiable" => false,
        _ => return None,
    };
    Some(
        replay_verified
            && !report["input_unavailable"].as_bool()?
            && !(issues_truncated || observations_truncated || similar_groups_truncated),
    )
}

fn observe<'a>(
    capture: Capture<'a>,
    revision: Option<&RevisionRef>,
) -> (Observation, Option<&'a [u8]>) {
    let Capture::Completed { exit, stdout } = capture else {
        return (Observation::NoProcessResult, None);
    };
    if stdout.is_empty() {
        return (Observation::NoReport, None);
    }
    if stdout.len() > MAX_REPORT_BYTES {
        return (Observation::ReportTooLarge, None);
    }
    let Ok(report) = strict_json::decode::<Value>(stdout) else {
        return (Observation::InvalidReport, None);
    };
    let Ok(expected_exit) = report_output::receipt_exit(&report) else {
        return (Observation::InvalidReport, None);
    };
    let Some(revision) = revision else {
        return (Observation::UnboundRevision, None);
    };
    let Ok(actual) = serde_json::from_value::<RevisionRef>(report["revision"].clone()) else {
        return (Observation::UnboundRevision, None);
    };
    if &actual != revision {
        return (Observation::WrongRevision, None);
    }
    // RevisionRef deserialization alone is intentionally permissive elsewhere.
    // Here an augmented or aliased revision object is not the exact binding.
    if serde_json::to_value(revision).ok().as_ref() != Some(&report["revision"]) {
        return (Observation::WrongRevision, None);
    }
    if exit != expected_exit {
        return (Observation::ExitDisagreesWithReport, None);
    }
    let Some(input_complete) = review_input_complete(&report) else {
        return (Observation::InvalidReport, None);
    };
    if !report_output::canonical(report).is_ok_and(|bytes| bytes == stdout) {
        return (Observation::NoncanonicalReport, None);
    }
    (
        Observation::Available {
            exit,
            bytes: stdout.len(),
            sha256: format!("{:x}", Sha256::digest(stdout)),
            input_complete,
        },
        Some(stdout),
    )
}

pub(super) fn compare(
    revision: Option<&RevisionRef>,
    python: Capture<'_>,
    rust: Capture<'_>,
) -> Receipt {
    let revision = revision.filter(|r| r.validate().is_ok());
    let (python, a) = observe(python, revision);
    let (rust, b) = observe(rust, revision);
    let comparison = match (a, b) {
        (Some(a), Some(b)) if a == b => {
            if matches!(
                &python,
                Observation::Available {
                    input_complete: true,
                    ..
                }
            ) {
                Comparison::Match
            } else {
                Comparison::MatchUnavailableInput
            }
        }
        (Some(_), Some(_)) => Comparison::Mismatch,
        _ => Comparison::Unavailable,
    };
    Receipt {
        schema: RECEIPT_SCHEMA,
        authority: "shadow-only",
        capture_scope: "caller_supplied_observation",
        comparison,
        revision: revision.cloned(),
        python,
        rust,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn revision() -> RevisionRef {
        RevisionRef {
            digest: "1".repeat(64),
            semantics: "merge_result".to_owned(),
            reviewed_commit: "2".repeat(40),
        }
    }

    fn sample(rev: &RevisionRef, marker: &str) -> std::io::Result<Vec<u8>> {
        report_output::canonical(json!({
            "schema": "ub-review.task_projection_reconciliation.v1",
            "authority": "shadow-only",
            "status": "contradictory",
            "input_unavailable": true,
            "revision": rev,
            "mode": "current",
            "packet_kind": "review",
            "counts": {
                "executed_proof_command_tasks": 0,
                "executed_sensor_tasks": 0,
                "ledger_tasks": 0,
                "portfolio_candidates": null,
                "proof_receipts": null,
                "queue_tasks": null,
            },
            "coverage": {
                (ADMISSION): "read",
                (EVENTS): "read",
                (SNAPSHOT): "read",
                "task_ledger": "replay_verified",
            },
            "source_artifacts": ([ADMISSION, EVENTS, SNAPSHOT].map(|path| {
                json!({"bytes":1,"path":path,"sha256":"1".repeat(64)})
            })),
            "issue_count_retained": 1,
            "issues_truncated": false,
            "observations_truncated": false,
            "similar_groups_truncated": false,
            "issues": [{"code": marker, "artifact": SNAPSHOT, "identity": ""}],
            "observations": [],
            "similar_command_candidates": [],
        }))
    }

    fn done(stdout: &[u8]) -> Capture<'_> {
        Capture::Completed { exit: 2, stdout }
    }

    #[test]
    fn matching_contradictions_do_not_become_gate_pass() -> anyhow::Result<()> {
        let rev = revision();
        let bytes = sample(&rev, "not-in-receipt")?;
        let got = compare(Some(&rev), done(&bytes), done(&bytes));
        assert_eq!(got.comparison, Comparison::MatchUnavailableInput);
        assert_eq!(got.authority, "shadow-only");
        assert_eq!(got.capture_scope, "caller_supplied_observation");
        assert!(matches!(got.rust, Observation::Available { exit: 2, .. }));
        let wire = serde_json::to_string(&got)?;
        assert!(!wire.contains("not-in-receipt"));
        assert!(wire.len() < 1024);
        Ok(())
    }

    #[test]
    fn same_verdict_and_exit_do_not_hide_changed_findings() -> anyhow::Result<()> {
        let rev = revision();
        let a = sample(&rev, "old")?;
        let b = sample(&rev, "new")?;
        let got = compare(Some(&rev), done(&a), done(&b));
        assert_eq!(got.comparison, Comparison::Mismatch);
        assert_ne!(got.python, got.rust);
        Ok(())
    }

    #[test]
    fn no_output_cancelled_and_exit_mismatch_are_unavailable() -> anyhow::Result<()> {
        let rev = revision();
        let a = sample(&rev, "old")?;
        for (capture, cause) in [
            (Capture::Unavailable, Observation::NoProcessResult),
            (done(b""), Observation::NoReport),
            (
                Capture::Completed {
                    exit: 0,
                    stdout: &a,
                },
                Observation::ExitDisagreesWithReport,
            ),
        ] {
            let got = compare(Some(&rev), done(&a), capture);
            assert_eq!(got.comparison, Comparison::Unavailable);
            assert_eq!(got.rust, cause);
        }
        let got = compare(Some(&rev), done(b""), done(b""));
        assert_eq!(got.comparison, Comparison::Unavailable);
        Ok(())
    }

    #[test]
    fn same_bytes_from_a_wrong_or_unbound_revision_do_not_count() -> anyhow::Result<()> {
        let rev = revision();
        let mut wrong = rev.clone();
        wrong.semantics = "candidate_head".to_owned();
        let a = sample(&wrong, "proof")?;
        let got = compare(Some(&rev), done(&a), done(&a));
        assert_eq!(got.comparison, Comparison::Unavailable);
        assert_eq!(got.rust, Observation::WrongRevision);
        let got = compare(None, done(&a), done(&a));
        assert_eq!(got.rust, Observation::UnboundRevision);
        let b = sample(&rev, "proof")?;
        let mut extra: Value = strict_json::decode(&b)?;
        extra["revision"]["alias"] = json!("extra");
        let extra = report_output::canonical(extra)?;
        let got = compare(Some(&rev), done(&b), done(&extra));
        assert_eq!(got.rust, Observation::WrongRevision);
        Ok(())
    }

    #[test]
    fn abbreviated_reports_or_missing_source_binding_are_unavailable() -> anyhow::Result<()> {
        let rev = revision();
        let valid = sample(&rev, "test")?;
        let body: Value = strict_json::decode(&valid)?;
        for key in [
            "source_artifacts",
            "counts",
            "coverage",
            "issues",
            "issue_count_retained",
        ] {
            let mut missing = body.clone();
            let _ = missing.as_object_mut().and_then(|row| row.remove(key));
            let report = report_output::canonical(missing)?;
            let got = compare(Some(&rev), done(&report), done(&report));
            assert_eq!(got.comparison, Comparison::Unavailable, "{key}");
            assert_eq!(got.rust, Observation::InvalidReport, "{key}");
        }
        let mut unjoined = body.clone();
        unjoined["source_artifacts"][0]["path"] = json!("sibling/untrusted.json");
        let unjoined = report_output::canonical(unjoined)?;
        assert_eq!(
            compare(Some(&rev), done(&unjoined), done(&unjoined)).comparison,
            Comparison::Unavailable
        );
        let mut usable = body;
        usable["input_unavailable"] = false.into();
        let current = report_output::canonical(usable)?;
        let given = || Capture::Completed {
            exit: 1,
            stdout: &current,
        };
        let got = compare(Some(&rev), given(), given());
        assert_eq!(got.comparison, Comparison::Match);
        assert_eq!(got.capture_scope, "caller_supplied_observation");
        Ok(())
    }

    #[test]
    fn both_invalid_oversized_or_reformatted_outputs_never_match() -> anyhow::Result<()> {
        let rev = revision();
        let a = sample(&rev, "old")?;
        let too_big = vec![b' '; MAX_REPORT_BYTES + 1];
        let mut alternate = vec![b' '];
        alternate.extend_from_slice(&a);
        let mut duplicate = br#"{"authority":"shadow-only","#.to_vec();
        duplicate.extend_from_slice(&a[1..]);
        for (bytes, cause) in [
            (too_big, Observation::ReportTooLarge),
            (alternate, Observation::NoncanonicalReport),
            (duplicate, Observation::InvalidReport),
        ] {
            let got = compare(Some(&rev), done(&bytes), done(&bytes));
            assert_eq!(got.comparison, Comparison::Unavailable);
            assert_eq!(got.rust, cause);
        }
        Ok(())
    }
}
