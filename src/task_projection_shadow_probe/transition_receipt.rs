//! Shadow-only receipt for two fresh, separately captured reports.
//! It compares canonical wire bytes, never scheduling decisions or gate outcomes.
//! The caller must independently bind both executions to the same immutable packet.
use super::{report_output, strict_json};
use crate::RevisionRef;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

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
    Mismatch,
    Unavailable,
}

#[derive(Serialize)]
pub(super) struct Receipt {
    schema: &'static str,
    authority: &'static str,
    comparison: Comparison,
    revision: Option<RevisionRef>,
    python: Observation,
    rust: Observation,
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
    if !report_output::canonical(report).is_ok_and(|bytes| bytes == stdout) {
        return (Observation::NoncanonicalReport, None);
    }
    (
        Observation::Available {
            exit,
            bytes: stdout.len(),
            sha256: format!("{:x}", Sha256::digest(stdout)),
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
        (Some(a), Some(b)) if a == b => Comparison::Match,
        (Some(_), Some(_)) => Comparison::Mismatch,
        _ => Comparison::Unavailable,
    };
    Receipt {
        schema: RECEIPT_SCHEMA,
        authority: "shadow-only",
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
            "issues": [{"code": marker}],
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
        assert_eq!(got.comparison, Comparison::Match);
        assert_eq!(got.authority, "shadow-only");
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
