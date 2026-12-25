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
            // Deserialize the original typed records. Projection alone
            // cannot detect a missing field or a malformed routing list.
            let session: crate::LaneThreadSession = serde_json::from_value(sources.json(THREAD)?)?;
            let name = session
                .latest_turn
                .as_deref()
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
            let turn: crate::LaneThreadTurn = serde_json::from_value(sources.json(receipt)?)?;
            ensure!(
                session.schema == crate::artifacts::LANE_THREAD_SCHEMA
                    && session.lane == "reporter"
                    && session.latest_turn_ref.as_deref() == Some(receipt)
                    && session.turns.last() == session.latest_turn.as_ref()
                    && turn.schema == crate::artifacts::REPORTER_THREAD_SCHEMA
                    && turn.stage == "reporter"
                    && turn.turn == number
                    && turn.receipt_ref == receipt
                    && turn.head_sha.as_deref() == Some(run.revision.reviewed_commit.as_str())
                    && turn.head_sha == session.head_sha
                    && !turn.thread_id.is_empty()
                    && turn.thread_id == session.thread_id
                    && turn.response_summary == session.latest_conclusion
                    && turn.verdict == session.verdict
                    && turn.verdict.as_deref() == selected["verdict"].as_str(),
                "mismatched reporter authority"
            );
            match turn.verdict.as_deref() {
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
