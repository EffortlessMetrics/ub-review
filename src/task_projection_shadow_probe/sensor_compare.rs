//! Shadow comparison only: replayed sensor tasks, work queue and retained receipts.
use super::{MAX_TASKS, PacketError, PacketInput, decode, strict_json};
use crate::task_ledger::{
    TaskReceiptOutcome, TaskResourceClass, TaskSource, TaskTerminalDisposition,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const QUEUE: &str = "work_queue.json";
const SENSORS: &str = "sensors";
#[cfg(test)]
use super::{PacketKind, packet_input::INPUT_FILES, verified_current_tasks_from};
#[cfg(test)]
use std::{fs, io, path::Path};
const MAX_ISSUES: usize = 256;
type Issue = (String, String, String);
#[derive(Default)]
pub(super) struct ResultRows {
    pub(super) issues: BTreeSet<Issue>,
    pub(super) overflow: bool,
}
impl ResultRows {
    fn add(&mut self, code: &str, path: &str, identity: &str) {
        // This slice deliberately does not claim full Python label parity.
        let bounded = |s: &str| {
            s.chars()
                .take(120)
                .map(|c| if c.is_control() { '?' } else { c })
                .collect::<String>()
        };
        let row = (code.to_owned(), bounded(path), bounded(identity));
        if self.issues.contains(&row) {
            return;
        }
        if self.issues.len() == MAX_ISSUES {
            self.overflow = true;
        } else {
            self.issues.insert(row);
        }
    }
}

#[cfg(test)]
fn paths(root: &Path) -> Result<Vec<String>, PacketError> {
    let dir = root.join(SENSORS);
    match dir.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(PacketError::InvalidProjection(SENSORS)),
    }
    let iter = fs::read_dir(dir).map_err(|_| PacketError::Input(SENSORS))?;
    let mut paths = Vec::new();
    for entry in iter {
        if paths.len() == INPUT_FILES {
            return Err(PacketError::Input(SENSORS));
        }
        let entry = entry.map_err(|_| PacketError::Input(SENSORS))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| PacketError::Input(SENSORS))?;
        paths.push(format!("sensors/{name}/ub-review-sensor-status.json"));
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
fn inspect(root: &Path) -> Result<ResultRows, PacketError> {
    let stable_root = root.canonicalize().map_err(|_| PacketError::Root)?;
    let mut packet = PacketInput::new(&stable_root).map_err(|_| PacketError::Root)?;
    let (_, tasks) = verified_current_tasks_from(&mut packet, PacketKind::Review)?;
    inspect_from(&mut packet, &tasks, &paths(&stable_root)?)
}

pub(super) fn inspect_from(
    packet: &mut PacketInput,
    tasks: &[crate::task_ledger::TaskSnapshot],
    paths: &[String],
) -> Result<ResultRows, PacketError> {
    let doc: Value = decode(packet, QUEUE)?;
    if doc.get("schema").and_then(Value::as_str) != Some("ub-review.work_queue.v1") {
        return Err(PacketError::InvalidProjection(QUEUE));
    }
    let rows = doc
        .get("tasks")
        .and_then(Value::as_array)
        .filter(|a| a.len() <= MAX_TASKS && a.iter().all(Value::is_object))
        .ok_or(PacketError::InvalidProjection(QUEUE))?;

    let mut queue = BTreeMap::new();
    // A duplicate does not redirect the lease used by any replayed task.
    for row in rows {
        if let Some(id) = row.get("id").and_then(Value::as_str).filter(|s| {
            !s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .is_empty()
        }) {
            queue.entry(id).or_insert(row);
        }
    }

    let mut receipt_rows = BTreeMap::<String, Value>::new();
    for path in paths {
        if let Some(bytes) = packet.read(path).map_err(|_| PacketError::Input(SENSORS))? {
            let row: Value =
                strict_json::decode(bytes).map_err(|_| PacketError::InvalidProjection(SENSORS))?;
            if !row.is_object() {
                return Err(PacketError::InvalidProjection(SENSORS));
            }
            receipt_rows.insert(path.clone(), row);
        }
    }

    let mut found = ResultRows::default();
    let mut quantities = BTreeMap::new();
    let ids: BTreeSet<_> = tasks.iter().map(|task| task.id.as_str()).collect();
    for (id, row) in &queue {
        let sensor = row.get("kind").and_then(Value::as_str) == Some("sensor");
        if sensor && !ids.is_empty() && !ids.contains(id) {
            found.add("queue_sensor_without_ledger", QUEUE, id);
        }
        if !sensor && row.get("lease").is_none() {
            continue;
        }
        let mut values = [0; 4];
        let mut valid = true;
        for (i, name) in ["cpu", "memory_mb", "disk_mb", "timeout_sec"]
            .into_iter()
            .enumerate()
        {
            if let Some(value) = row
                .get("lease")
                .and_then(|l| l.get(name))
                .and_then(Value::as_u64)
                .filter(|n| i != 0 || u32::try_from(*n).is_ok())
            {
                values[i] = value;
            } else {
                valid = false;
                found.add("invalid_lease_quantity", QUEUE, &format!("{id}:{name}"));
            }
        }
        if valid {
            quantities.insert(*id, (values[0], values[2]));
        }
    }

    let mut credited = BTreeMap::new();
    for task in tasks {
        let id = task.id.as_str();
        let executed = task.timing.process_started_at.is_some();
        if executed && task.source == TaskSource::Sensor {
            match queue.get(id) {
                None => found.add("executed_sensor_missing_from_queue", QUEUE, id),
                Some(row) if row.get("status").and_then(Value::as_str) == Some("planned") => {
                    let code =
                        if task.execution_disposition == Some(TaskTerminalDisposition::Succeeded) {
                            "successful_sensor_left_planned"
                        } else {
                            "terminal_task_left_planned"
                        };
                    found.add(code, QUEUE, id);
                }
                _ => {}
            }
        }
        if let Some(TaskReceiptOutcome::Created { reference }) = &task.receipt
            && let Some(row) = receipt_rows.get(reference)
        {
            if let Some(name) = row.get("sensor").and_then(Value::as_str)
                && id != format!("sensor-{name}")
            {
                found.add("receipt_task_identity_mismatch", reference, id);
            }
            let terminal = terminal_status(row);
            if executed && terminal != task.execution_disposition {
                found.add("conflicting_terminal", reference, id);
            }
            credited.insert(reference.as_str(), task);
        }
    }
    // Reservation comparison is for the exact credited task, not the sensor's
    // display name, and still applies if setup failed after resource admission.
    for task in credited.values() {
        let id = task.id.as_str();
        if let Some((cpu, disk)) = quantities.get(id)
            && task.timing.admitted_at.is_some()
        {
            let mut expected = vec![(TaskResourceClass::Cpu, *cpu)];
            if *disk > 0 {
                expected.push((TaskResourceClass::Disk, *disk));
            }
            if task.reservations.len() != expected.len()
                || !expected.iter().all(|(class, units)| {
                    task.reservations
                        .iter()
                        .any(|r| r.class() == *class && r.units() == *units)
                })
            {
                found.add("sensor_reservation_mismatch", QUEUE, id);
            }
        }
    }
    for (path, row) in &receipt_rows {
        let Some(terminal) = terminal_status(row) else {
            continue;
        };
        let Some(sensor) = row.get("sensor").and_then(Value::as_str) else {
            continue;
        };
        let id = format!("sensor-{sensor}");
        if !ids.is_empty() && !credited.contains_key(path.as_str()) {
            found.add("receipt_without_task", path, &id);
        }
        if terminal == TaskTerminalDisposition::Succeeded
            && queue
                .get(id.as_str())
                .and_then(|r| r.get("status"))
                .and_then(Value::as_str)
                == Some("planned")
        {
            found.add("successful_sensor_left_planned", QUEUE, &id);
        }
    }
    Ok(found)
}

fn terminal_status(row: &Value) -> Option<TaskTerminalDisposition> {
    match row.get("status").and_then(Value::as_str)? {
        "ok" => Some(TaskTerminalDisposition::Succeeded),
        "failed" => Some(TaskTerminalDisposition::DeterministicFailure),
        "timed_out" => Some(TaskTerminalDisposition::TimedOut),
        _ => None,
    }
}

#[test]
#[ignore = "requires independently prepared UB_SENSOR_CASES corpus"]
fn sensor_reconciliation_matches_python_slice() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_SENSOR_CASES")?);
    let root = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus parent"))?;
    let cases: BTreeMap<String, BTreeSet<Issue>> = serde_json::from_slice(&fs::read(&manifest)?)?;
    assert!(cases.len() >= 22);
    for (name, expected) in cases {
        let got = inspect(&root.join(&name)).map_err(|e| anyhow::anyhow!("{name}: {e:?}"))?;
        assert_eq!(got.issues, expected, "{name}");
        assert!(!got.overflow, "{name}");
    }
    Ok(())
}

#[test]
fn sensor_inventory_budget_and_issue_budget_are_bounded() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join(SENSORS);
    fs::create_dir(&dir)?;
    for i in 0..=INPUT_FILES {
        fs::create_dir(dir.join(i.to_string()))?;
    }
    assert!(matches!(
        paths(temp.path()),
        Err(PacketError::Input(SENSORS))
    ));
    let mut found = ResultRows::default();
    for i in 0..=MAX_ISSUES {
        found.add("test", QUEUE, &i.to_string());
    }
    assert_eq!(found.issues.len(), MAX_ISSUES);
    assert!(found.overflow);
    Ok(())
}

#[cfg(unix)]
#[test]
fn inventory_does_not_walk_a_sensor_directory_symlink() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let target = tempfile::tempdir()?;
    std::os::unix::fs::symlink(target.path(), temp.path().join(SENSORS))?;
    assert!(matches!(
        paths(temp.path()),
        Err(PacketError::InvalidProjection(SENSORS))
    ));
    Ok(())
}
