//! Scratch verification of the bounded current-packet intake for #1292.
//! Does not publish a report, trigger work, or substitute for qualification.

mod packet_input;
mod proof_projection;
mod strict_json;

#[cfg(test)]
use crate::{
    artifacts::{PROOF_RECEIPT_SCHEMA, RESOURCE_LEASE_SCHEMA},
    proof::{ProofReceipt, ResourceLease},
    task_ledger::TaskSnapshot,
    task_ledger_artifact::verified_task_ledger_tasks,
};
#[cfg(test)]
use std::path::Path;

use crate::{
    RevisionRef,
    revision_admission::{REVISION_ADMISSION_SCHEMA, RevisionAdmission},
    revision_identity::RevisionIdentity,
};

use packet_input::PacketInput;
use serde::de::DeserializeOwned;

const ADMISSION: &str = "input/revision-admission.json";
const WORKER_PROOF: &str = "proof_receipt.json";
const WORKER_LEASE: &str = "resource_lease.json";
const EVENTS: &str = "task_ledger_events.ndjson";
const SNAPSHOT: &str = "review/task_ledger_snapshot.json";
const MAX_TASKS: usize = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PacketKind {
    Review,
    Worker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PacketError {
    Root,
    Missing(&'static str),
    Input(&'static str),
    InvalidProjection(&'static str),
    InvalidAdmission,
    WorkerRevision,
    WorkerHead,
    WorkerLeaseIdentity,
    #[cfg(test)]
    LedgerReplay,
    TaskCount,
}

fn read<'a>(packet: &'a mut PacketInput, name: &'static str) -> Result<&'a [u8], PacketError> {
    packet
        .read(name)
        .map_err(|_| PacketError::Input(name))?
        .ok_or(PacketError::Missing(name))
}

fn decode<T: DeserializeOwned>(
    packet: &mut PacketInput,
    name: &'static str,
) -> Result<T, PacketError> {
    strict_json::decode(read(packet, name)?).map_err(|_| PacketError::InvalidProjection(name))
}

fn bind_review(packet: &mut PacketInput) -> Result<RevisionRef, PacketError> {
    let admission: RevisionAdmission = decode(packet, ADMISSION)?;
    if admission.schema != REVISION_ADMISSION_SCHEMA {
        return Err(PacketError::InvalidAdmission);
    }
    let canonical = RevisionIdentity::from_canonical(&admission.identity_canonical)
        .map_err(|_| PacketError::InvalidAdmission)?;
    let claimed = RevisionRef::from_admission(&admission);
    if canonical.canonical_form() != admission.identity_canonical
        || canonical.revision_ref() != claimed
    {
        return Err(PacketError::InvalidAdmission);
    }
    Ok(claimed)
}

fn admission_revision(packet: &std::path::Path) -> Option<RevisionRef> {
    let mut packet = PacketInput::new(packet).ok()?;
    bind_review(&mut packet).ok()
}

#[cfg(test)]
fn bind_worker(packet: &mut PacketInput) -> Result<RevisionRef, PacketError> {
    let proof: ProofReceipt = decode(packet, WORKER_PROOF)?;
    let lease: ResourceLease = decode(packet, WORKER_LEASE)?;
    for (path, valid) in [
        (WORKER_PROOF, proof.schema == PROOF_RECEIPT_SCHEMA),
        (WORKER_LEASE, lease.schema == RESOURCE_LEASE_SCHEMA),
    ] {
        if !valid {
            return Err(PacketError::InvalidProjection(path));
        }
    }
    let revision = proof.revision.ok_or(PacketError::WorkerRevision)?;
    revision
        .validate()
        .map_err(|_| PacketError::WorkerRevision)?;
    if lease.revision.as_ref() != Some(&revision) {
        return Err(PacketError::WorkerRevision);
    }
    if revision.reviewed_commit != proof.head
        || !revision
            .reviewed_commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(PacketError::WorkerHead);
    }
    if proof.id.trim().is_empty() || proof.id != lease.consumer {
        return Err(PacketError::WorkerLeaseIdentity);
    }
    Ok(revision)
}

#[cfg(test)]
fn verified_current_tasks(
    root: &Path,
    kind: PacketKind,
) -> Result<(RevisionRef, Vec<TaskSnapshot>), PacketError> {
    let mut packet = PacketInput::new(root).map_err(|_| PacketError::Root)?;
    verified_current_tasks_from(&mut packet, kind)
}

#[cfg(test)]
fn verified_current_tasks_from(
    packet: &mut PacketInput,
    kind: PacketKind,
) -> Result<(RevisionRef, Vec<TaskSnapshot>), PacketError> {
    let revision = match kind {
        PacketKind::Review => bind_review(packet)?,
        PacketKind::Worker => bind_worker(packet)?,
    };
    let events = read(packet, EVENTS)?.to_vec();
    let tasks = verified_task_ledger_tasks(&events, read(packet, SNAPSHOT)?, &revision)
        .map_err(|_| PacketError::LedgerReplay)?;
    if tasks.len() > MAX_TASKS {
        return Err(PacketError::TaskCount);
    }
    Ok((revision, tasks))
}

#[test]
#[ignore = "requires independently prepared UB_TYPED_CASES corpus"]
fn current_packets_replay_same_tasks_and_refuse_unbound_legacy() -> anyhow::Result<()> {
    use std::{fs, path::PathBuf};

    let source = PathBuf::from(
        std::env::var_os("UB_TYPED_CASES")
            .ok_or_else(|| anyhow::anyhow!("missing typed corpus directory"))?,
    )
    .join("one");
    for (case, kind, count) in [
        ("model-off", PacketKind::Review, 3),
        ("model-on", PacketKind::Review, 3),
        ("sha256-review", PacketKind::Review, 3),
        ("worker", PacketKind::Worker, 2),
        ("worker-unresolved", PacketKind::Worker, 2),
        (
            "worker-preflight-DeterministicFailure",
            PacketKind::Worker,
            2,
        ),
        ("worker-preflight-TimedOut", PacketKind::Worker, 2),
        ("worker-preflight-SetupFailed", PacketKind::Worker, 2),
        ("worker-preflight-Cancelled", PacketKind::Worker, 2),
    ] {
        let root = source.join(case);
        let (revision, tasks) = verified_current_tasks(&root, kind)
            .map_err(|err| anyhow::anyhow!("{case}: {err:?}"))?;
        assert_eq!(tasks.len(), count, "{case}");
        assert!(
            tasks.iter().all(|t| t.revision_digest == revision.digest),
            "{case}"
        );
        let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(root.join(SNAPSHOT))?)?;
        assert_eq!(serde_json::to_value(tasks)?, snapshot["tasks"], "{case}");
    }
    let legacy = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/authority-incidents");
    for case in ["915", "916", "921"] {
        assert!(matches!(
            verified_current_tasks(&legacy.join(case), PacketKind::Review),
            Err(PacketError::Missing(ADMISSION))
        ));
    }
    Ok(())
}

#[test]
#[ignore = "requires independently prepared UB_TYPED_CASES corpus"]
fn identity_controls_fail_before_crediting_a_snapshot() -> anyhow::Result<()> {
    use std::{fs, path::PathBuf};
    let source = PathBuf::from(
        std::env::var_os("UB_TYPED_CASES")
            .ok_or_else(|| anyhow::anyhow!("missing typed corpus directory"))?,
    )
    .join("one");
    let review = tempfile::tempdir()?;
    let packet = review.path();
    fs::create_dir_all(packet.join("input"))?;
    fs::create_dir_all(packet.join("review"))?;
    for item in [ADMISSION, EVENTS, SNAPSHOT] {
        fs::copy(source.join("model-off").join(item), packet.join(item))?;
    }
    let stored = fs::read(packet.join(ADMISSION))?;
    for (field, value) in [
        ("identity_digest", "f".repeat(64)),
        ("reviewed_commit_oid", "f".repeat(40)),
        ("semantics", "merge_result".to_owned()),
    ] {
        let mut edited: serde_json::Value = serde_json::from_slice(&stored)?;
        edited[field] = value.into();
        fs::write(packet.join(ADMISSION), serde_json::to_vec(&edited)?)?;
        assert!(matches!(
            verified_current_tasks(packet, PacketKind::Review),
            Err(PacketError::InvalidAdmission)
        ));
    }
    fs::write(packet.join(ADMISSION), &stored)?;
    let mut snapshot = fs::read(packet.join(SNAPSHOT))?;
    snapshot.push(b' ');
    fs::write(packet.join(SNAPSHOT), snapshot)?;
    assert!(matches!(
        verified_current_tasks(packet, PacketKind::Review),
        Err(PacketError::LedgerReplay)
    ));

    let worker = tempfile::tempdir()?;
    let packet = worker.path();
    fs::create_dir_all(packet.join("review"))?;
    for item in [WORKER_LEASE, WORKER_PROOF, EVENTS, SNAPSHOT] {
        fs::copy(source.join("worker").join(item), packet.join(item))?;
    }
    let proof = fs::read(packet.join(WORKER_PROOF))?;
    let mut edited: serde_json::Value = serde_json::from_slice(&proof)?;
    edited["head"] = "f".repeat(40).into();
    fs::write(packet.join(WORKER_PROOF), serde_json::to_vec(&edited)?)?;
    assert!(matches!(
        verified_current_tasks(packet, PacketKind::Worker),
        Err(PacketError::WorkerHead)
    ));
    fs::write(packet.join(WORKER_PROOF), &proof)?;
    let lease = fs::read(packet.join(WORKER_LEASE))?;
    let mut edited: serde_json::Value = serde_json::from_slice(&lease)?;
    edited["consumer"] = "other-proof".into();
    fs::write(packet.join(WORKER_LEASE), serde_json::to_vec(&edited)?)?;
    assert!(matches!(
        verified_current_tasks(packet, PacketKind::Worker),
        Err(PacketError::WorkerLeaseIdentity)
    ));
    edited = serde_json::from_slice(&lease)?;
    edited["revision"]["digest"] = "f".repeat(64).into();
    fs::write(packet.join(WORKER_LEASE), serde_json::to_vec(&edited)?)?;
    assert!(matches!(
        verified_current_tasks(packet, PacketKind::Worker),
        Err(PacketError::WorkerRevision)
    ));
    Ok(())
}

mod current_integration;
mod current_metadata;
#[cfg(test)]
mod legacy_incidents;
mod raw_grants;
mod report_output;
mod route_lease;
mod sensor_compare;

mod attempt_custody;
mod transition_receipt;

#[cfg(feature = "local-task-projection-proof")]
mod local_cli;
#[cfg(feature = "local-task-projection-proof")]
pub(crate) use local_cli::dispatch as local_cli;
