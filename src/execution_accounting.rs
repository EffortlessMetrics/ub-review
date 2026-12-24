//! Terminal physical execution accounting (#1310). The historical fill
//! ledger describes investing in additional work. It is not a process log.
//! All physical joins here use the shared TaskLedger, never a display label,
//! a proof request count, or an inference from the aggregate proof result.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::proof_task_ledger::proof_command_task_id;
use crate::sensor_task_ledger::sensor_receipt_reference;
use crate::task_ledger::{
    TaskReceiptOutcome, TaskRequirement, TaskSnapshot, TaskSource, TaskState,
    TaskTerminalDisposition, TaskValueClass,
};
use crate::task_ledger_artifact::verified_snapshots;
use crate::{Plan, ProofReceipt, RevisionRef, remove_stale_file, sha256_hex};

const OUTPUT: &str = "review/execution_accounting.json";
const TEMP: &str = "review/.execution_accounting.json.tmp";
const EVENTS: &str = "task_ledger_events.ndjson";
const SNAPSHOT: &str = "review/task_ledger_snapshot.json";
const PROOFS: &str = "review/proof_receipts.json";
const PORTFOLIO: &str = "review/proof_portfolio_terminal.json";
const HISTORY: &str = "review/proof_portfolio_plan.json";

#[derive(Debug, Serialize, PartialEq, Eq)]
enum Authority {
    Required,
    Detective,
    Advisory,
    Diagnostic,
}

fn authority(task: &TaskSnapshot) -> Result<Authority> {
    let first = task
        .consumers
        .first()
        .context("task lacks authority metadata")?;
    ensure!(
        task.consumers
            .iter()
            .all(|other| other.requirement == first.requirement && other.value == first.value),
        "conflicting task authority metadata for {}",
        task.id.as_str()
    );
    match (first.requirement, first.value) {
        (TaskRequirement::Required, TaskValueClass::GateCritical) => Ok(Authority::Required),
        (TaskRequirement::Optional, TaskValueClass::ClaimDirected) => Ok(Authority::Detective),
        (TaskRequirement::Optional, TaskValueClass::Advisory) => Ok(Authority::Advisory),
        (TaskRequirement::Optional, TaskValueClass::Telemetry) => Ok(Authority::Diagnostic),
        _ => bail!("inconsistent task requirement and value class"),
    }
}

#[derive(Serialize)]
struct Accounting<'a> {
    schema: &'static str,
    scope: &'static str,
    authority: &'static str,
    revision: &'a RevisionRef,
    source_sha256: BTreeMap<String, String>,
    physical_executions: usize,
    tasks: Vec<Entry<'a>>,
}

#[derive(Serialize)]
struct Entry<'a> {
    task_id: &'a str,
    revision_digest: &'a str,
    source: &'a TaskSource,
    authority: Authority,
    state: TaskState,
    process_started: bool,
    process_ms: Option<u64>,
    terminal_reason: &'a Option<String>,
    existing_receipt: &'a Option<String>,
    // Declined work may have a status but never a process receipt.
    receipt_reference: Option<&'a str>,
    observation: Option<Observation>,
}

#[derive(Serialize)]
struct Observation {
    path: String,
    status: String,
    reason: String,
    duration_ms: u128,
    timed_out: bool,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proof: Option<ProofLink>,
}

#[derive(Serialize)]
struct ProofLink {
    receipt_id: String,
    kind: String,
    result: String,
    side: String,
}

#[derive(Deserialize)]
struct SensorStatus {
    sensor: String,
    required: bool,
    status: String,
    reason: String,
    duration_ms: u128,
    timed_out: bool,
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
struct Portfolio {
    schema: String,
    revision: RevisionRef,
    source_plan: String,
    source_plan_sha256: String,
    source_receipts: String,
    source_receipts_sha256: String,
    receipts: Vec<PortfolioReceipt>,
    missing_receipt_ids: Vec<String>,
}

#[derive(Deserialize)]
struct PortfolioReceipt {
    id: String,
    kind: String,
    result: String,
    source_index: usize,
}

// The command is the unit of physical execution. An aggregate may include
// several commands or none. Each command side has exactly one owner.
fn proof_observations(
    revision: &RevisionRef,
    portfolio: Portfolio,
    receipts: &[ProofReceipt],
    digests: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Observation>> {
    ensure!(
        portfolio.schema == "ub-review.proof_portfolio_terminal.v1"
            && portfolio.revision == *revision
            && portfolio.source_plan == HISTORY
            && portfolio.source_receipts == PROOFS
            && digests.get(HISTORY) == Some(&portfolio.source_plan_sha256)
            && digests.get(PROOFS) == Some(&portfolio.source_receipts_sha256),
        "terminal portfolio has stale revision or sources"
    );
    ensure!(
        portfolio.missing_receipt_ids.is_empty(),
        "unresolved portfolio receipt identities: {:?}",
        portfolio.missing_receipt_ids
    );
    ensure!(
        portfolio.receipts.len() == receipts.len(),
        "portfolio receipt count mismatch"
    );
    let mut ids = BTreeSet::new();
    let mut result = BTreeMap::new();
    for (index, link) in portfolio.receipts.iter().enumerate() {
        let receipt = &receipts[index];
        ensure!(
            link.source_index == index
                && link.id == receipt.id
                && link.kind == receipt.kind
                && link.result == receipt.result
                && !link.id.trim().is_empty()
                && ids.insert(&link.id)
                && receipt.revision.as_ref() == Some(revision),
            "stale, duplicate or unmatched portfolio receipt at index {index}"
        );
        for (number, cmd) in receipt.commands.iter().enumerate() {
            let task = proof_command_task_id(&receipt.id, &cmd.side)?;
            let observation = Observation {
                path: format!("{PROOFS}#/{index}/commands/{number}"),
                status: cmd.status.clone(),
                reason: cmd.reason.clone(),
                duration_ms: cmd.duration_ms,
                timed_out: cmd.timed_out,
                exit_code: cmd.exit_code,
                proof: Some(ProofLink {
                    receipt_id: receipt.id.clone(),
                    kind: receipt.kind.clone(),
                    result: receipt.result.clone(),
                    side: cmd.side.clone(),
                }),
            };
            ensure!(
                result
                    .insert(task.as_str().to_owned(), observation)
                    .is_none(),
                "duplicate physical proof task {}",
                task.as_str()
            );
        }
    }
    Ok(result)
}

fn validate_attempt(
    task: &TaskSnapshot,
    row: &Observation,
    disposition: TaskTerminalDisposition,
) -> Result<()> {
    use TaskTerminalDisposition::*;
    let sensor = task.source == TaskSource::Sensor;
    let status = row.status.as_str();
    ensure!(
        sensor == row.proof.is_none()
            && !row.reason.trim().is_empty()
            && row.timed_out == (disposition == TimedOut)
            && match disposition {
                Succeeded => status == if sensor { "ok" } else { "passed" },
                DeterministicFailure => status == "failed",
                TimedOut => status == "timed_out",
                Cancelled => !sensor && status == "skipped",
                // A spawn failure can produce a failed sensor status before a
                // process starts. Missing tools also terminate during setup.
                SetupFailed if sensor => matches!(status, "missing" | "failed"),
                SetupFailed => status == "skipped",
            },
        "receipt contradicts task disposition for {}",
        task.id.as_str()
    );
    Ok(())
}

fn join<'a>(
    revision: &RevisionRef,
    tasks: &'a [TaskSnapshot],
    mut rows: BTreeMap<String, Observation>,
    mut observed: BTreeMap<String, String>,
    digests: &BTreeMap<String, String>,
) -> Result<Vec<Entry<'a>>> {
    let mut ids = BTreeSet::new();
    let mut entries = Vec::with_capacity(tasks.len());
    for task in tasks {
        let id = task.id.as_str();
        ensure!(
            ids.insert(id) && task.revision_digest == revision.digest,
            "duplicate or stale physical task {id}"
        );
        let observation = rows.remove(id);
        let process_started = task.timing.process_started_at.is_some();
        let sensor = task.source == TaskSource::Sensor;
        let receipt_reference = match task.state {
            TaskState::ResourcesReleased(disposition) => {
                ensure!(
                    task.resources_released
                        && task.execution_disposition == Some(disposition)
                        && match disposition {
                            TaskTerminalDisposition::Succeeded
                            | TaskTerminalDisposition::DeterministicFailure => process_started,
                            TaskTerminalDisposition::SetupFailed => !process_started,
                            TaskTerminalDisposition::TimedOut
                            | TaskTerminalDisposition::Cancelled => true,
                        },
                    "inconsistent execution or release state for {id}"
                );
                let Some(TaskReceiptOutcome::Created { reference }) = &task.receipt else {
                    bail!("missing execution receipt for {id}: {:?}", task.receipt);
                };
                let row = observation
                    .as_ref()
                    .with_context(|| format!("missing receipt row for {id}"))?;
                ensure!(row.path == *reference, "receipt identity mismatch for {id}");
                validate_attempt(task, row, disposition)?;
                if sensor {
                    let digest = observed
                        .remove(reference)
                        .with_context(|| format!("no current sensor attempt for {id}"))?;
                    ensure!(
                        digests.get(reference) == Some(&digest),
                        "sensor receipt changed for {id}"
                    );
                }
                Some(reference.as_str())
            }
            TaskState::TerminallyDeclined(_) => {
                ensure!(
                    !process_started && task.receipt.is_none() && task.terminal_reason.is_some(),
                    "declined task has execution evidence: {id}"
                );
                // The broker materializes a zero-duration skipped command
                // as a description of a refusal. It has no process receipt.
                if sensor || id.starts_with("proof-command-") {
                    let status = observation.as_ref().context("missing skipped status")?;
                    let reason = if sensor {
                        status.reason.clone()
                    } else {
                        crate::proof_task_ledger::canonical_reason(&status.reason)
                    };
                    ensure!(
                        sensor == status.proof.is_none()
                            && status.status == "skipped"
                            && Some(&reason) == task.terminal_reason.as_ref()
                            && status.duration_ms == 0
                            && !status.timed_out
                            && status.exit_code.is_none(),
                        "declined work has conflicting status: {id}"
                    );
                } else {
                    ensure!(observation.is_none(), "consumer has command evidence: {id}");
                }
                None
            }
            _ => bail!("task {id} is not terminal"),
        };
        entries.push(Entry {
            task_id: id,
            revision_digest: &task.revision_digest,
            source: &task.source,
            authority: authority(task)?,
            state: task.state,
            process_started,
            process_ms: task.timing.process_ms,
            terminal_reason: &task.terminal_reason,
            existing_receipt: &task.existing_receipt,
            receipt_reference,
            observation,
        });
    }
    ensure!(
        rows.is_empty() && observed.is_empty(),
        "orphaned sensor or proof receipt"
    );
    Ok(entries)
}

fn read_source(out: &Path, path: &str, digests: &mut BTreeMap<String, String>) -> Result<Vec<u8>> {
    let bytes =
        fs::read(out.join(path)).with_context(|| format!("read accounting source {path}"))?;
    ensure!(
        digests
            .insert(path.to_owned(), sha256_hex(&bytes))
            .is_none(),
        "duplicate accounting source {path}"
    );
    Ok(bytes)
}

pub(crate) fn clear(out: &Path) -> Result<()> {
    remove_stale_file(&out.join(OUTPUT))?;
    remove_stale_file(&out.join(TEMP))
}

pub(crate) fn publish(
    out: &Path,
    revision: &RevisionRef,
    plan: &Plan,
    mut observed: BTreeMap<String, String>,
) -> Result<()> {
    clear(out)?;
    revision.validate()?;
    let mut digests = BTreeMap::new();
    let proof_bytes = read_source(out, PROOFS, &mut digests)?;
    let proof_digest = observed
        .remove(PROOFS)
        .context("no current proof publication")?;
    ensure!(
        digests.get(PROOFS) == Some(&proof_digest),
        "final proof publication changed"
    );
    let proofs: Vec<ProofReceipt> = serde_json::from_slice(&proof_bytes)?;
    let portfolio = serde_json::from_slice(&read_source(out, PORTFOLIO, &mut digests)?)?;
    read_source(out, HISTORY, &mut digests)?;
    let mut rows = proof_observations(revision, portfolio, &proofs, &digests)?;
    for sensor in &plan.sensors {
        let path = sensor_receipt_reference(sensor);
        crate::work_queue::sensor_receipt_path(out, &sensor.id, &path)?;
        let status: SensorStatus = serde_json::from_slice(&read_source(out, &path, &mut digests)?)?;
        ensure!(
            sensor.id == status.sensor && sensor.required == status.required,
            "sensor identity or requirement mismatch for {}",
            sensor.id
        );
        let observation = Observation {
            path,
            status: status.status,
            reason: status.reason,
            duration_ms: status.duration_ms,
            timed_out: status.timed_out,
            exit_code: status.exit_code,
            proof: None,
        };
        ensure!(
            rows.insert(format!("sensor-{}", sensor.id), observation)
                .is_none(),
            "duplicate planned sensor {}",
            sensor.id
        );
    }
    // Refuse extra terminal receipts even if no adapter claimed them. A
    // reused output directory must not silently import a previous attempt.
    let sensors = out.join("sensors");
    if sensors.try_exists()? {
        ensure!(
            fs::symlink_metadata(&sensors)?.is_dir(),
            "invalid sensors directory"
        );
        for entry in fs::read_dir(sensors)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let id = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid sensor name"))?;
            if entry
                .path()
                .join("ub-review-sensor-status.json")
                .try_exists()?
            {
                ensure!(
                    rows.contains_key(&format!("sensor-{id}")),
                    "orphan sensor receipt {id}"
                );
            }
        }
    }
    let tasks = if rows.is_empty()
        && !out.join(EVENTS).try_exists()?
        && !out.join(SNAPSHOT).try_exists()?
    {
        vec![]
    } else {
        verified_snapshots(
            &read_source(out, EVENTS, &mut digests)?,
            &read_source(out, SNAPSHOT, &mut digests)?,
            revision,
        )?
    };
    let entries = join(revision, &tasks, rows, observed, &digests)?;
    let report = Accounting {
        schema: crate::artifacts::EXECUTION_ACCOUNTING_SCHEMA,
        scope: "sensor_attempts_and_proof_commands_v1",
        authority: "shadow-only",
        revision,
        source_sha256: digests,
        physical_executions: entries.iter().filter(|task| task.process_started).count(),
        tasks: entries,
    };
    let bytes = serde_json::to_vec_pretty(&report)?;
    let staged = out.join(TEMP);
    let mut file = fs::File::create_new(&staged)?;
    file.write_all(&bytes)?;
    drop(file);
    fs::rename(staged, out.join(OUTPUT))?;
    Ok(())
}

#[cfg(test)]
mod tests;
