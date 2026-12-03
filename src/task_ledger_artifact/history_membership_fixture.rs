//! #993 acceptance oracle over frozen CLI packets. Capture labels and effective
//! modes are independent experiment evidence. V1 receipts cannot supply them.
use super::{TaskLedgerSnapshotArtifact, verify_task_ledger_artifacts};
use crate::task_ledger::{
    TaskNonExecutionDisposition, TaskReceiptOutcome, TaskSnapshot, TaskSource, TaskState,
    TaskTerminalDisposition,
};
use crate::{ProofPortfolioDecision, ProofReceipt, RevisionRef, sha256_hex};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, fs, path::Path};

#[derive(Deserialize)]
struct Capture {
    attempt: String,
    opt_level: u8,
    snapshot_sha256: String,
    receipts_sha256: String,
    mode_line_sha256: String,
}

#[derive(Debug, PartialEq)]
enum Membership {
    Sample(u128),
    AlreadyCounted,
    GroupedRequest,
    IncompatibleMode,
    UnknownMode,
    UnknownAttempt,
}

// The corpus holds repo, runner, toolchain, command and revision constant.
// Only the fixture owner can attest the remaining mode and launch identity.
fn expected_membership(
    task: &TaskSnapshot,
    command_ms: u128,
    observed_opt_level: Option<u8>,
    attempt: Option<&str>,
    seen: &mut BTreeSet<(String, String)>,
) -> Result<Membership> {
    if task.state == TaskState::TerminallyDeclined(TaskNonExecutionDisposition::Superseded) {
        ensure!(task.timing.process_ms.is_none() && task.receipt.is_none());
        return Ok(Membership::GroupedRequest);
    }
    ensure!(task.state == TaskState::ResourcesReleased(TaskTerminalDisposition::Succeeded));
    ensure!(task.timing.process_ms.is_some());
    ensure!(
        matches!(&task.receipt, Some(TaskReceiptOutcome::Created { reference })
        if reference == "review/proof_receipts.json#/0/commands/0")
    );
    let Some(level) = observed_opt_level else {
        return Ok(Membership::UnknownMode);
    };
    if level != 0 {
        // This fixture queries the level-0 family.
        return Ok(Membership::IncompatibleMode);
    }
    let Some(attempt) = attempt else {
        return Ok(Membership::UnknownAttempt);
    };
    if seen.insert((attempt.to_owned(), task.id.as_str().to_owned())) {
        Ok(Membership::Sample(command_ms))
    } else {
        Ok(Membership::AlreadyCounted)
    }
}

#[test]
fn timing_history_membership_from_three_cli_attempts() -> Result<()> {
    use Membership::*;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/task-history-membership");
    let captures: [Capture; 3] = serde_json::from_slice(&fs::read(root.join("captures.json"))?)?;
    let revision = RevisionRef {
        digest: "5519baf4922307c24f049cb4741a3f9f1ada2558b28043cda27bfef438661947".into(),
        semantics: "candidate_head".into(),
        reviewed_commit: "5625dbb87e5e7a728df5fecdd6276b5ff38bc031".into(),
    };
    // A fourth ingestion can arrive under an unrelated directory name.
    let replay = tempfile::tempdir()?;
    for entry in fs::read_dir(root.join("A"))? {
        let entry = entry?;
        fs::copy(entry.path(), replay.path().join(entry.file_name()))?;
    }
    let mut seen = BTreeSet::new();
    let mut legacy = BTreeSet::new();
    for (dir, expected_capture, receipt_ms, process_ms, expected) in [
        (root.join("A"), ("A", 0), 207, 207, Sample(207)),
        (root.join("B"), ("B", 0), 189, 190, Sample(189)),
        (root.join("C"), ("C", 2), 161, 162, IncompatibleMode),
        (replay.path().to_owned(), ("A", 0), 207, 207, AlreadyCounted),
    ] {
        let snapshot = fs::read(dir.join("task_ledger_snapshot.json"))?;
        let receipts = fs::read(dir.join("proof_receipts.json"))?;
        let mode_line = fs::read(dir.join("cargo-mode.txt"))?;
        let snapshot_digest = sha256_hex(&snapshot);
        // The digest locates the operator's capture record in this closed corpus.
        // It is neither an execution ID nor a family ID.
        let capture = captures
            .iter()
            .find(|c| c.snapshot_sha256 == snapshot_digest)
            .context("snapshot has no matching capture record")?;
        assert_eq!(
            (capture.attempt.as_str(), capture.opt_level),
            expected_capture
        );
        let attempt = Some(capture.attempt.as_str());
        assert_eq!(sha256_hex(&receipts), capture.receipts_sha256);
        assert_eq!(sha256_hex(&mode_line), capture.mode_line_sha256);
        let marker = format!(
            "warning: ledger-clock@0.1.0: fixture observed OPT_LEVEL={}\n",
            capture.opt_level
        );
        assert_eq!(mode_line, marker.as_bytes());
        verify_task_ledger_artifacts(
            &fs::read(dir.join("task_ledger_events.ndjson"))?,
            &snapshot,
            &revision,
        )?;
        let ledger: TaskLedgerSnapshotArtifact = serde_json::from_slice(&snapshot)?;
        let [receipt]: [ProofReceipt; 1] = serde_json::from_slice(&receipts)?;
        assert_eq!(receipt.revision.as_ref(), Some(&revision));
        assert_eq!(receipt.result, "head_passed");
        assert_eq!(receipt.id, "proof-build-5ad42375afb8");
        assert_eq!(receipt.test_patch_mode, "head-only");
        let [command] = receipt.commands.as_slice() else {
            anyhow::bail!("expected one proof command")
        };
        assert_eq!(command.command, "cargo check --workspace --locked");
        assert_eq!(command.side, "head");
        assert!(command.env.is_empty() && !command.timed_out);
        assert_eq!(
            (command.status.as_str(), command.exit_code),
            ("passed", Some(0))
        );
        assert_eq!(command.duration_ms, receipt_ms);
        assert_eq!(command.timeout_sec, 30);
        let decision: ProofPortfolioDecision =
            serde_json::from_slice(&fs::read(dir.join("portfolio-decision.json"))?)?;
        assert_eq!(decision.task_id, receipt.id);
        assert_eq!(decision.receipt_ids, [receipt.id.as_str()]);
        assert_eq!(decision.estimated_cost_sec, command.timeout_sec);

        let required: Vec<_> = ledger
            .tasks
            .iter()
            .filter(|t| t.source == TaskSource::Required)
            .collect();
        let [executed, grouped] = required.as_slice() else {
            anyhow::bail!("expected two Required ledger rows")
        };
        assert_eq!(
            executed.id.as_str(),
            format!("proof-command-{}-head", receipt.id)
        );
        let [request_id] = receipt.request_ids.as_slice() else {
            anyhow::bail!("expected one source request")
        };
        assert_eq!(grouped.id.as_str(), format!("proof-request-{request_id}"));
        assert_eq!(
            executed
                .timing
                .process_ms
                .context("executed process timing")?,
            process_ms
        );

        // Legacy-only evidence: retaining the command, timeout and receipt cannot
        // establish effective Cargo mode or distinguish launches with reused IDs.
        let classify =
            |task: &TaskSnapshot, mode, attempt: Option<&str>, pool: &mut BTreeSet<_>| {
                expected_membership(task, command.duration_ms, mode, attempt, pool)
            };
        assert_eq!(classify(executed, None, attempt, &mut legacy)?, UnknownMode);
        if capture.opt_level == 0 {
            assert_eq!(
                classify(executed, Some(0), None, &mut legacy)?,
                UnknownAttempt
            );
        }
        assert!(
            legacy.is_empty(),
            "unbound history must leave the deterministic default in force"
        );
        let mode = Some(capture.opt_level);
        assert_eq!(classify(grouped, mode, attempt, &mut seen)?, GroupedRequest);
        assert_eq!(classify(executed, mode, attempt, &mut seen)?, expected);
    }
    assert_eq!(
        seen.into_iter()
            .map(|(attempt, _)| attempt)
            .collect::<Vec<_>>(),
        ["A", "B"]
    );
    Ok(())
}

/// Two independently witnessed launches can have exactly the same elapsed time.
/// Replaying a known command still requires compatible mode evidence.
#[test]
fn equal_elapsed_attempts_and_replay_require_independent_identity() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/task-history-membership/B");
    let ledger: TaskLedgerSnapshotArtifact =
        serde_json::from_slice(&fs::read(root.join("task_ledger_snapshot.json"))?)?;
    let [receipt]: [ProofReceipt; 1] =
        serde_json::from_slice(&fs::read(root.join("proof_receipts.json"))?)?;
    let [command] = receipt.commands.as_slice() else {
        anyhow::bail!("expected one B command")
    };
    let task = ledger
        .tasks
        .iter()
        .find(|task| task.id.as_str() == "proof-command-proof-build-5ad42375afb8-head")
        .context("missing B command task")?;
    // Reuse B's measured command as a controlled equal-duration input for both launches.
    let command_ms = command.duration_ms;
    let mut seen = BTreeSet::new();
    for attempt in ["first", "second"] {
        assert_eq!(
            expected_membership(task, command_ms, Some(0), Some(attempt), &mut seen)?,
            Membership::Sample(189)
        );
    }
    let observed_opt_level = None;
    assert_eq!(
        expected_membership(
            task,
            command_ms,
            observed_opt_level,
            Some("first"),
            &mut seen
        )?,
        Membership::UnknownMode
    );
    assert_eq!(
        expected_membership(task, command_ms, Some(0), Some("first"), &mut seen)?,
        Membership::AlreadyCounted
    );
    assert_eq!(seen.len(), 2);
    Ok(())
}
