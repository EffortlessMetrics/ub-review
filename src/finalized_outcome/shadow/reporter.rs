//! Review-forward decisions belong to the admitted invocation. A missing
//! reporter gets its own receipt, never a reference to an imaginary turn.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

use super::{REPORTER, RevisionRef, Sources, checks::Run, rows, sources};
use crate::ReporterGateInput;

const SCHEMA: &str = "ub-review.reporter_resolution.v1";
const THREAD: &str = "review/threads/reporter/thread.json";

pub(crate) fn record_reporter(
    root: &Path,
    revision: &RevisionRef,
    input: &ReporterGateInput,
) -> Result<()> {
    let selected = match input {
        ReporterGateInput::Absent => json!({"state":"absent"}),
        ReporterGateInput::Verdict { verdict, receipt } => {
            json!({"state":"selected", "verdict":verdict, "receipt":receipt})
        }
        ReporterGateInput::Unusable { kind, receipt, .. } => {
            json!({"state":"unusable", "kind":kind, "receipt":receipt})
        }
    };
    let observation = json!({"schema":SCHEMA, "revision":revision, "selected":selected});
    sources::persist(root, REPORTER, &serde_json::to_vec_pretty(&observation)?)
}

pub(super) fn incomplete(
    sources: &mut Sources<'_>,
    gate: &Value,
    run: &Run<'_>,
    has_findings: bool,
) -> Result<bool> {
    let reasons = rows(&gate["reasons"])?
        .iter()
        .filter(|r| {
            matches!(
                r["kind"].as_str(),
                Some("reporter-evidence" | "reporter-verdict")
            )
        })
        .collect::<Vec<_>>();
    if !run.review_forward {
        ensure!(reasons.is_empty(), "advisory reporter changed the gate");
        return Ok(false);
    }
    let source = sources.json(REPORTER)?;
    ensure!(
        source["schema"] == SCHEMA && source["revision"] == json!(run.revision),
        "stale reporter decision"
    );
    let selected = &source["selected"];
    let receipt = selected["receipt"].as_str().unwrap_or(REPORTER);
    let (kind, id, incomplete) = match selected["state"].as_str() {
        Some("absent") => {
            ensure!(
                selected == &json!({"state":"absent"}),
                "invalid absent reporter"
            );
            ("reporter-evidence", "reporter-absent", true)
        }
        Some("unusable") => {
            let reason = selected["kind"].as_str().context("missing reporter gap")?;
            ensure!(
                matches!(reason, "reporter-stale-head" | "reporter-malformed")
                    && receipt.starts_with("review/threads/reporter/"),
                "invalid reporter gap"
            );
            ("reporter-evidence", reason, true)
        }
        Some("selected") => {
            let session = sources.json(THREAD)?;
            let name = session["latest_turn"]
                .as_str()
                .context("missing reporter turn")?;
            let number = name
                .strip_prefix("turn-")
                .and_then(|n| n.parse::<u32>().ok())
                .context("invalid reporter turn")?;
            ensure!(
                name == format!("turn-{number:03}")
                    && receipt == format!("review/threads/reporter/{name}.json"),
                "wrong reporter selection"
            );
            let turn = sources.json(receipt)?;
            ensure!(
                session["schema"] == "ub-review.lane_thread.v1"
                    && session["lane"] == "reporter"
                    && session["latest_turn_ref"] == receipt
                    && rows(&session["turns"])?.last() == Some(&session["latest_turn"])
                    && turn["schema"] == "ub-review.reporter_thread.v1"
                    && turn["stage"] == "reporter"
                    && turn["turn"] == number
                    && turn["receipt_ref"] == receipt
                    && turn["head_sha"] == run.revision.reviewed_commit
                    && turn["thread_id"].as_str().is_some_and(|v| !v.is_empty())
                    && ["head_sha", "thread_id", "verdict"]
                        .iter()
                        .all(|k| turn[*k] == session[*k])
                    && turn["verdict"] == selected["verdict"],
                "mismatched reporter authority"
            );
            match turn["verdict"].as_str() {
                Some("clear") => {
                    ensure!(reasons.is_empty(), "unexpected reporter reason");
                    return Ok(false);
                }
                Some("changes_requested") => (
                    "reporter-verdict",
                    "reporter-changes-requested",
                    !has_findings,
                ),
                Some("uncertain") => ("reporter-evidence", "reporter-uncertain", true),
                Some("none") => ("reporter-evidence", "reporter-verdict-missing", true),
                _ => anyhow::bail!("invalid reporter verdict"),
            }
        }
        _ => anyhow::bail!("unknown reporter resolution"),
    };
    ensure!(
        matches!(reasons.as_slice(), [row] if row["kind"] == kind && row["id"] == id && row["receipt"] == receipt),
        "wrong reporter gate reason"
    );
    Ok(incomplete)
}
