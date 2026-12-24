//! Check ownership before reducing the selected sensor set on a reused run.

use super::{EVENTS, OUTPUT, SNAPSHOT, SensorStatus};
use crate::artifacts::EXECUTION_ACCOUNTING_SCHEMA;
use crate::task_ledger::TaskSource;
use crate::task_ledger_artifact::verified_snapshots;
use crate::{Plan, RevisionRef, sha256_hex};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Deserialize)]
struct PriorGeneration {
    schema: String,
    scope: String,
    authority: String,
    revision: RevisionRef,
    source_sha256: BTreeMap<String, String>,
}

fn regular(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "expected a regular run artifact at {}",
        path.display()
    );
    Ok(fs::read(path)?)
}

impl PriorGeneration {
    fn read(&self, out: &Path, key: &str) -> Result<Vec<u8>> {
        let bytes = regular(&out.join(key))?;
        ensure!(
            self.source_sha256.get(key) == Some(&sha256_hex(&bytes)),
            "edited or unclaimed prior file {key}. Choose a fresh --out directory"
        );
        Ok(bytes)
    }
}

/// Never turn a directory name from an earlier run into a path supplied
/// by a JSON document. Resolve only the canonical status filename.
pub(super) fn status_ids(out: &Path) -> Result<BTreeSet<String>> {
    let dir = out.join("sensors");
    let mut ids = BTreeSet::new();
    match fs::symlink_metadata(&dir) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid sensors directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(ids),
        Err(error) => return Err(error.into()),
    }
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "linked sensor directory {}",
            entry.path().display()
        );
        if !kind.is_dir() {
            continue;
        }
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid sensor name"))?;
        let key = format!("sensors/{id}/ub-review-sensor-status.json");
        let path = crate::work_queue::sensor_receipt_path(out, &id, &key)?;
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                ensure!(metadata.is_file(), "non-file sensor status for {id}");
                ids.insert(id);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(ids)
}

/// Preserve only verified prior status bytes outside the current inventory.
/// Check every conflict before touching the prior completion marker.
pub(crate) fn prepare_reuse(out: &Path, plan: &Plan) -> Result<()> {
    let mut surplus = status_ids(out)?;
    for sensor in &plan.sensors {
        surplus.remove(&sensor.id);
    }
    if surplus.is_empty() {
        return Ok(());
    }
    let context = "cannot verify prior sensor ownership. Choose a fresh --out directory";
    ensure!(
        fs::symlink_metadata(out.join("review"))
            .context(context)?
            .is_dir(),
        "invalid prior review directory"
    );
    let prior: PriorGeneration =
        serde_json::from_slice(&regular(&out.join(OUTPUT)).context(context)?)?;
    ensure!(
        prior.schema == EXECUTION_ACCOUNTING_SCHEMA
            && prior.scope == super::SCOPE
            && prior.authority == "shadow-only",
        "unrecognized prior sensor accounting"
    );
    let tasks = verified_snapshots(
        &prior.read(out, EVENTS)?,
        &prior.read(out, SNAPSHOT)?,
        &prior.revision,
    )?;
    let owners = tasks
        .iter()
        .filter(|t| t.source == TaskSource::Sensor)
        .map(|task| task.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut moves = Vec::new();
    for id in surplus {
        let key = format!("sensors/{id}/ub-review-sensor-status.json");
        let raw = prior.read(out, &key)?;
        let status: SensorStatus = serde_json::from_slice(&raw)?;
        ensure!(
            status.sensor == id && owners.contains(format!("sensor-{id}").as_str()),
            "unclaimed sensor status for {id}"
        );
        let active = out.join(&key);
        let archive = active.with_file_name(format!("previous-status-{}.json", sha256_hex(&raw)));
        let archived = match fs::symlink_metadata(&archive) {
            Ok(_) => {
                ensure!(
                    regular(&archive)? == raw,
                    "conflicting previous sensor status for {id}"
                );
                true
            }
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        moves.push((active, archive, archived, raw));
    }
    super::clear(out)?;
    for (active, archive, archived, raw) in moves {
        // Keep the existing bytes even across interruption. The caller
        // owns this output directory exclusively for the whole run.
        if !archived {
            fs::hard_link(&active, &archive)?;
        }
        ensure!(
            regular(&archive)? == raw && regular(&active)? == raw,
            "prior status changed during retirement"
        );
        fs::remove_file(active)?;
    }
    Ok(())
}
