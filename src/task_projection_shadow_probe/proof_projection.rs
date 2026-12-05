//! Scoped shadow comparison of a proof command and its verified task row.
//! This emits no qualification verdict and does not account for sensor rows.

mod metrics;
mod review_inventory;

use crate::{
    artifacts::PROOF_RECEIPT_SCHEMA,
    proof::{ProofCommandReceipt, ProofReceipt},
    proof_task_ledger::proof_command_task_id,
    task_ledger::{TaskReceiptOutcome, TaskSnapshot, TaskTerminalDisposition},
};
use std::collections::{BTreeMap, BTreeSet};

use super::{MAX_TASKS, PacketError, PacketInput, PacketKind, WORKER_PROOF, decode};

const REVIEW_PROOFS: &str = "review/proof_receipts.json";
type CommandIndex<'a> = BTreeMap<String, (&'a ProofReceipt, &'a ProofCommandReceipt)>;
type CreditIndex<'a> = BTreeMap<&'a str, &'a TaskSnapshot>;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Finding {
    pub(super) code: &'static str,
    pub(super) artifact: String,
    pub(super) identity: String,
}

#[derive(Debug)]
pub(super) struct Summary {
    duration_ms: Option<u128>,
    pub(super) issues: BTreeSet<Finding>,
    pub(super) observations: BTreeSet<Finding>,
}

impl Summary {
    fn new() -> Self {
        Self {
            duration_ms: Some(0),
            issues: BTreeSet::new(),
            observations: BTreeSet::new(),
        }
    }

    fn record(target: &mut BTreeSet<Finding>, code: &'static str, artifact: &str, id: &str) {
        target.insert(Finding {
            code,
            artifact: artifact.to_owned(),
            identity: id.to_owned(),
        });
    }
}

#[cfg(test)]
fn inspect(root: &Path, kind: PacketKind) -> Result<Summary, PacketError> {
    let mut packet = PacketInput::new(root).map_err(|_| PacketError::Root)?;
    let (revision, tasks) = verified_current_tasks_from(&mut packet, kind)?;
    inspect_from(&mut packet, kind, &revision, &tasks, false)
}

pub(super) fn inspect_from(
    packet: &mut PacketInput,
    kind: PacketKind,
    revision: &crate::RevisionRef,
    tasks: &[TaskSnapshot],
    invalid_metrics: bool,
) -> Result<Summary, PacketError> {
    let (path, receipts): (&str, Vec<ProofReceipt>) = match kind {
        PacketKind::Worker => (WORKER_PROOF, vec![decode(packet, WORKER_PROOF)?]),
        PacketKind::Review => (REVIEW_PROOFS, decode(packet, REVIEW_PROOFS)?),
    };
    if receipts.len() > MAX_TASKS {
        return Err(PacketError::TaskCount);
    }
    let mut summary = Summary::new();
    let mut commands = BTreeMap::new();
    for (i, proof) in receipts.iter().enumerate() {
        if proof.id.trim().is_empty() || proof.schema != PROOF_RECEIPT_SCHEMA {
            return Err(PacketError::InvalidProjection(path));
        }
        if proof.revision.as_ref() != Some(revision) {
            Summary::record(&mut summary.issues, "revision_mismatch", path, &proof.id);
        }
        let mut sides = BTreeSet::new();
        for (j, command) in proof.commands.iter().enumerate() {
            if commands.len() == MAX_TASKS {
                return Err(PacketError::TaskCount);
            }
            if !sides.insert(command.side.as_str()) || command.side.is_empty() {
                Summary::record(
                    &mut summary.issues,
                    "duplicate_or_invalid_side",
                    path,
                    &proof.id,
                );
            }
            let pointer = match kind {
                PacketKind::Worker => format!("{path}#/commands/{j}"),
                PacketKind::Review => format!("{path}#/{i}/commands/{j}"),
            };
            commands.insert(pointer, (proof, command));
            summary.duration_ms = summary
                .duration_ms
                .and_then(|ms| ms.checked_add(command.duration_ms));
        }
    }
    if summary.duration_ms.is_none() {
        Summary::record(
            &mut summary.issues,
            "command_duration_sum_overflow",
            path,
            "",
        );
    }

    let mut credited = CreditIndex::new();
    for task in tasks {
        let Some(TaskReceiptOutcome::Created { reference }) = &task.receipt else {
            continue;
        };
        let Some((proof, command)) = commands.get(reference.as_str()) else {
            continue;
        };
        let id = task.id.as_str();
        if credited.insert(reference.as_str(), task).is_some() {
            Summary::record(
                &mut summary.issues,
                "duplicate_receipt_credit",
                super::SNAPSHOT,
                id,
            );
        }
        match proof_command_task_id(&proof.id, &command.side) {
            Ok(expected) if expected == task.id => {}
            _ => Summary::record(
                &mut summary.issues,
                "receipt_task_identity_mismatch",
                reference,
                id,
            ),
        }
        let executed = task.timing.process_started_at.is_some();
        use TaskTerminalDisposition::{
            Cancelled, DeterministicFailure, SetupFailed, Succeeded, TimedOut,
        };
        let expected = match command.status.as_str() {
            "passed" => Some(Succeeded),
            "failed" => Some(DeterministicFailure),
            "timed_out" => Some(TimedOut),
            "skipped" if !executed && task.execution_disposition == Some(SetupFailed) => {
                Some(SetupFailed)
            }
            "skipped" => Some(Cancelled),
            _ => None,
        };
        if task.execution_disposition.is_some() && task.execution_disposition != expected {
            Summary::record(&mut summary.issues, "conflicting_terminal", reference, id);
        }
        if executed && task.timing.process_ms.map(u128::from) != Some(command.duration_ms) {
            Summary::record(
                &mut summary.observations,
                "receipt_ledger_duration_domains_differ",
                reference,
                id,
            );
        }
    }
    if !tasks.is_empty() {
        for (pointer, (proof, command)) in &commands {
            if matches!(command.status.as_str(), "passed" | "failed" | "timed_out")
                && !credited.contains_key(pointer.as_str())
            {
                Summary::record(
                    &mut summary.issues,
                    "receipt_without_task",
                    pointer,
                    &proof.id,
                );
            }
        }
    }
    if kind == PacketKind::Review {
        if !invalid_metrics {
            metrics::inspect(packet, !tasks.is_empty(), &mut summary)?;
        }
        review_inventory::inspect(packet, revision, tasks, &commands, &credited, &mut summary)?;
    }
    Ok(summary)
}

#[test]
#[ignore = "requires independently prepared UB_TYPED_CASES corpus"]
fn matches_current_packet_reference_and_timing_comparison() -> anyhow::Result<()> {
    use std::{fs, path::PathBuf};
    let base = PathBuf::from(
        std::env::var_os("UB_TYPED_CASES")
            .ok_or_else(|| anyhow::anyhow!("missing typed corpus directory"))?,
    );
    let mut compared = 0;
    for entry in fs::read_dir(base.join("one"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = if name.starts_with("worker") {
            PacketKind::Worker
        } else {
            PacketKind::Review
        };
        let report: serde_json::Value = serde_json::from_slice(&fs::read(
            base.join("reports").join(format!("{name}.json")),
        )?)?;
        let summary = inspect(&entry.path(), kind).map_err(|e| anyhow::anyhow!("{name}: {e:?}"))?;
        assert!(summary.issues.is_empty(), "{name}: {:?}", summary.issues);
        let observations: BTreeSet<_> = report["observations"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing observations"))?
            .iter()
            .filter(|r| r["code"] == "receipt_ledger_duration_domains_differ")
            .map(|r| Finding {
                code: "receipt_ledger_duration_domains_differ",
                artifact: r["artifact"].as_str().unwrap_or_default().into(),
                identity: r["identity"].as_str().unwrap_or_default().into(),
            })
            .collect();
        assert_eq!(summary.observations, observations, "{name}");
        assert!(summary.duration_ms.is_some(), "{name}");
        compared += 1;
    }
    assert_eq!(compared, 9);
    Ok(())
}

#[test]
#[ignore = "requires independently prepared UB_TYPED_CASES corpus"]
fn wide_totals_are_lossless_and_status_conflicts_do_not_change_duration_observations()
-> anyhow::Result<()> {
    use std::{fs, path::PathBuf};
    let original = PathBuf::from(
        std::env::var_os("UB_TYPED_CASES")
            .ok_or_else(|| anyhow::anyhow!("missing typed corpus directory"))?,
    )
    .join("one/worker");
    let copy = tempfile::tempdir()?;
    let root = copy.path();
    fs::create_dir_all(root.join("review"))?;
    for path in [
        WORKER_PROOF,
        super::WORKER_LEASE,
        super::EVENTS,
        super::SNAPSHOT,
    ] {
        fs::copy(original.join(path), root.join(path))?;
    }
    let baseline =
        inspect(root, PacketKind::Worker).map_err(|e| anyhow::anyhow!("baseline: {e:?}"))?;
    assert!(baseline.issues.is_empty());
    assert_eq!(baseline.duration_ms, Some(12));

    let proof_path = root.join(WORKER_PROOF);
    let body = fs::read_to_string(&proof_path)?;
    let max_one = body.replace(
        "\"duration_ms\":2,",
        &format!("\"duration_ms\":{},", u128::MAX - 10),
    );
    assert_ne!(body, max_one);
    fs::write(&proof_path, max_one)?;
    let exact = inspect(root, PacketKind::Worker).map_err(|e| anyhow::anyhow!("max: {e:?}"))?;
    assert_eq!(exact.duration_ms, Some(u128::MAX));
    assert!(exact.issues.is_empty());

    let overflow = body.replace(
        "\"duration_ms\":2,",
        &format!("\"duration_ms\":{},", u128::MAX - 9),
    );
    fs::write(&proof_path, overflow)?;
    let overflow =
        inspect(root, PacketKind::Worker).map_err(|e| anyhow::anyhow!("overflow: {e:?}"))?;
    assert_eq!(overflow.duration_ms, None);
    assert!(
        overflow
            .issues
            .iter()
            .any(|i| i.code == "command_duration_sum_overflow")
    );

    let status = body.replacen("\"status\":\"passed\"", "\"status\":\"failed\"", 1);
    assert_ne!(body, status);
    fs::write(&proof_path, status)?;
    let status =
        inspect(root, PacketKind::Worker).map_err(|e| anyhow::anyhow!("terminal: {e:?}"))?;
    assert_eq!(status.observations, baseline.observations);
    assert!(status.issues.contains(&Finding {
        code: "conflicting_terminal",
        artifact: "proof_receipt.json#/commands/0".to_owned(),
        identity: "proof-command-proof-a-nightly-preflight".to_owned(),
    }));
    Ok(())
}

#[cfg(test)]
use super::verified_current_tasks_from;
use serde_json::Value;
#[cfg(test)]
use std::path::Path;

pub(super) fn grouped_shapes(proof: &Value, shape: &BTreeMap<&str, &str>) -> bool {
    let Some(head) = shape.get("head").copied() else {
        return false;
    };
    let kind = proof["kind"].as_str();
    let result = proof["result"].as_str();
    if !matches!(
        kind,
        Some("focused-head" | "focused-build" | "focused-red-green")
    ) {
        return false;
    }
    if head != "passed" {
        return shape.len() == 1
            && matches!(
                (head, result),
                ("failed", Some("head_failed"))
                    | ("timed_out", Some("timed_out"))
                    | ("skipped", Some("skipped_profile" | "skipped_budget"))
            );
    }
    if matches!(kind, Some("focused-head" | "focused-build")) {
        return proof["test_patch_mode"] == "head-only"
            && shape.len() == 1
            && result == Some("head_passed");
    }
    proof["test_patch_mode"] == "base-plus-tests"
        && shape.len() == 2
        && matches!(
            (shape.get("base-plus-tests").copied(), result),
            (Some("failed"), Some("discriminating"))
                | (Some("passed"), Some("non_discriminating"))
                | (Some("timed_out"), Some("timed_out"))
                | (
                    Some("skipped"),
                    Some("skipped_profile" | "base_patch_failed")
                )
        )
}
