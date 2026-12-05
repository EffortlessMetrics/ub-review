//! Current report kernel: revision, replayed counts and byte-bound provenance.
//! This is not a complete report; no status, issue classification or gate result.
use super::{
    ADMISSION, EVENTS, MAX_TASKS, PacketError, PacketInput, PacketKind, SNAPSHOT, WORKER_LEASE,
    WORKER_PROOF, bind_review, decode, packet_input::INPUT_FILES, strict_json,
};
use crate::{
    task_ledger::{TaskSnapshot, TaskSource},
    task_ledger_artifact::shadow_replay_task_ledger,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

const QUEUE: &str = "work_queue.json";
const PORTFOLIO: &str = "review/proof_portfolio.json";
const REVIEW_PROOF: &str = "review/proof_receipts.json";
const SENSORS: &str = "sensors";
const SCHEMA: &str = "ub-review.task_projection_reconciliation.v1";

#[derive(Clone, Copy)]
enum Shape {
    Object(Option<&'static str>),
    Array,
}
const PLAN: &[(&str, Shape)] = &[
    (QUEUE, Shape::Object(Some("ub-review.work_queue.v1"))),
    (
        PORTFOLIO,
        Shape::Object(Some("ub-review.proof_portfolio.v1")),
    ),
    (
        "review/gate_outcome.json",
        Shape::Object(Some("ub-review.gate_outcome.v1")),
    ),
    ("review/proof_requests.json", Shape::Array),
    (
        "review/fill-ledger.json",
        Shape::Object(Some("ub-review.fill_ledger.v1")),
    ),
    (
        "review/scheduler.json",
        Shape::Object(Some("ub-review.scheduler.v1")),
    ),
    (
        "review/receipt_routes.json",
        Shape::Object(Some("ub-review.receipt_routes.v1")),
    ),
    (
        "review/calibration.json",
        Shape::Object(Some("ub-review.calibration.v0")),
    ),
    ("review/metrics.json", Shape::Object(None)),
    (
        "review/ub-review-cost.json",
        Shape::Object(Some("ub-review.cost_receipt.v1")),
    ),
];

pub(super) fn review_projection_paths() -> impl Iterator<Item = &'static str> {
    PLAN.iter().map(|(path, _)| *path).chain([
        ADMISSION,
        EVENTS,
        SNAPSHOT,
        REVIEW_PROOF,
        "review/resource_leases.json",
    ])
}

fn load(
    packet: &mut PacketInput,
    path: &str,
    shape: Shape,
    invalid: &mut BTreeSet<String>,
) -> Option<Value> {
    match packet.read(path) {
        Ok(Some(bytes)) => match strict_json::decode::<Value>(bytes) {
            Ok(value)
                if match shape {
                    Shape::Object(schema) => {
                        value.is_object() && schema.is_none_or(|s| value["schema"] == s)
                    }
                    Shape::Array => value.is_array(),
                } =>
            {
                Some(value)
            }
            _ => {
                invalid.insert(path.to_owned());
                None
            }
        },
        Ok(None) => None,
        Err(_) => {
            invalid.insert(path.to_owned());
            None
        }
    }
}
fn row_ids(rows: &Value) -> usize {
    rows.as_array()
        .filter(|rows| rows.len() <= MAX_TASKS && rows.iter().all(Value::is_object))
        .map_or(0, |rows| {
            rows.iter()
                .filter_map(|row| row["id"].as_str())
                .filter(|id| {
                    !id.trim_matches(|c: char| {
                        c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
                    })
                    .is_empty()
                })
                .collect::<BTreeSet<_>>()
                .len()
        })
}
fn proof_rows(rows: &[Value]) -> usize {
    if rows.len() > MAX_TASKS || !rows.iter().all(Value::is_object) {
        return 0;
    }
    rows.iter()
        .filter(|row| {
            row["id"].as_str().is_some_and(|id| !id.trim().is_empty())
                && ["requested_by", "request_ids"].into_iter().all(|k| {
                    row.get(k).is_none_or(|value| {
                        value
                            .as_array()
                            .is_some_and(|a| a.iter().all(Value::is_string))
                    })
                })
        })
        .count()
}
pub(super) fn sensor_paths(root: &Path) -> Result<Vec<String>, PacketError> {
    let dir = root.join(SENSORS);
    match dir.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        _ => return Err(PacketError::Input(SENSORS)),
    }
    let mut names = vec![];
    for entry in fs::read_dir(dir).map_err(|_| PacketError::Input(SENSORS))? {
        if names.len() >= INPUT_FILES {
            return Err(PacketError::Input(SENSORS));
        }
        let name = entry
            .map_err(|_| PacketError::Input(SENSORS))?
            .file_name()
            .into_string()
            .map_err(|_| PacketError::Input(SENSORS))?;
        names.push(format!("sensors/{name}/ub-review-sensor-status.json"));
    }
    names.sort();
    Ok(names)
}

/// Bind identity independently of lease quantities for the shadow report.
/// Bad quantities remain evidence about the packet, not permission to run.
/// The typed worker binder used by production and by earlier tests does not change.
pub(super) fn shadow_worker_revision(
    packet: &mut PacketInput,
) -> Result<crate::RevisionRef, PacketError> {
    let proof: Value = decode(packet, WORKER_PROOF)?;
    let lease: Value = decode(packet, WORKER_LEASE)?;
    if proof["schema"] != "ub-review.proof_receipt.v1" {
        return Err(PacketError::InvalidProjection(WORKER_PROOF));
    }
    if lease["schema"] != "ub-review.resource_lease.v1" {
        return Err(PacketError::InvalidProjection(WORKER_LEASE));
    }
    let revision: crate::RevisionRef = serde_json::from_value(proof["revision"].clone())
        .map_err(|_| PacketError::WorkerRevision)?;
    revision
        .validate()
        .map_err(|_| PacketError::WorkerRevision)?;
    let expected = serde_json::to_value(&revision).map_err(|_| PacketError::WorkerRevision)?;
    if expected != proof["revision"] || expected != lease["revision"] {
        return Err(PacketError::WorkerRevision);
    }
    if proof["head"].as_str() != Some(revision.reviewed_commit.as_str())
        || !revision
            .reviewed_commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(PacketError::WorkerHead);
    }
    let id = proof["id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or(PacketError::WorkerLeaseIdentity)?;
    if lease["consumer"].as_str() != Some(id) {
        return Err(PacketError::WorkerLeaseIdentity);
    }
    Ok(revision)
}

fn replay(
    packet: &mut PacketInput,
    revision: &crate::RevisionRef,
    invalid: &mut BTreeSet<String>,
) -> (Option<Vec<TaskSnapshot>>, Option<&'static str>) {
    let supplied = load(
        packet,
        SNAPSHOT,
        Shape::Object(Some("ub-review.task_ledger_snapshot.v1")),
        invalid,
    );
    let events = match packet.read(EVENTS) {
        Ok(Some(events)) => Some(events.to_vec()),
        Ok(None) => None,
        Err(_) => {
            return (None, Some("ledger_input_budget_or_path"));
        }
    };
    let both_absent = events.is_none() && supplied.is_none();
    let (Some(supplied), Some(events)) = (supplied, events) else {
        return (None, (!both_absent).then_some("incomplete_ledger_pair"));
    };
    let Ok(Some(bytes)) = packet.read(SNAPSHOT) else {
        return (None, Some("ledger_input_budget_or_path"));
    };
    match shadow_replay_task_ledger(&events, bytes, &supplied, revision) {
        Ok(tasks) if tasks.len() <= MAX_TASKS => (Some(tasks), None),
        Ok(_) => (None, Some("ledger_input_budget_or_path")),
        Err(code) => (None, Some(code)),
    }
}

#[cfg(test)]
fn inspect(root: &Path, kind: PacketKind) -> Result<Value, PacketError> {
    let stable = root.canonicalize().map_err(|_| PacketError::Root)?;
    let mut packet = PacketInput::new(&stable).map_err(|_| PacketError::Root)?;
    Ok(prepare(&stable, &mut packet, kind)?.value)
}

pub(super) struct Prepared {
    pub(super) value: Value,
    pub(super) revision: crate::RevisionRef,
    pub(super) tasks: Option<Vec<TaskSnapshot>>,
    pub(super) replay_issue: Option<&'static str>,
    pub(super) sensors: Vec<String>,
}

pub(super) fn prepare(
    stable: &Path,
    packet: &mut PacketInput,
    kind: PacketKind,
) -> Result<Prepared, PacketError> {
    let worker = kind == PacketKind::Worker;
    let revision = if worker {
        shadow_worker_revision(packet)?
    } else {
        bind_review(packet)?
    };
    let mut invalid = BTreeSet::new();
    let (tasks, replay_issue) = replay(packet, &revision, &mut invalid);
    let mut meta = BTreeMap::from([
        (
            "canonical_execution_equivalence".to_owned(),
            "not_available_before_860",
        ),
        (
            "model_execution".to_owned(),
            "outside_sensor_proof_worker_ledger",
        ),
        (
            "task_ledger".to_owned(),
            if tasks.is_some() {
                "replay_verified"
            } else {
                "unverifiable"
            },
        ),
    ]);
    let mut queue_count = None;
    let mut candidate_count = None;
    for &(path, shape) in PLAN {
        if let Some(row) = load(packet, path, shape, &mut invalid) {
            match path {
                QUEUE => queue_count = Some(row_ids(&row["tasks"])),
                PORTFOLIO => candidate_count = Some(row_ids(&row["candidate_tasks"])),
                "review/fill-ledger.json" => {
                    meta.insert(
                        "fill_proof_identity".to_owned(),
                        "not_equivalent_to_command_task_identity",
                    );
                }
                "review/scheduler.json" => {
                    meta.insert("scheduler_task_counts".to_owned(), "not_exposed_by_v1");
                }
                "review/ub-review-cost.json" => {
                    meta.insert("cost_task_counts".to_owned(), "not_exposed_by_v1");
                    meta.insert("whole_workflow_cost".to_owned(), "not_measured_by_v1");
                }
                _ => {}
            }
        }
    }
    let (proof_path, shape) = if worker {
        meta.insert(ADMISSION.to_owned(), "not_published_by_worker");
        meta.insert(
            "worker_preflight_lease".to_owned(),
            "not_separately_published",
        );
        meta.insert(
            "worker_revision_binding".to_owned(),
            "proof_receipt_resource_lease_join",
        );
        (
            WORKER_PROOF,
            Shape::Object(Some("ub-review.proof_receipt.v1")),
        )
    } else {
        load(
            packet,
            "review/resource_leases.json",
            Shape::Array,
            &mut invalid,
        );
        (REVIEW_PROOF, Shape::Array)
    };
    let count = load(packet, proof_path, shape, &mut invalid).map(|proof| {
        if worker {
            proof_rows(std::slice::from_ref(&proof))
        } else {
            proof.as_array().map_or(0, |rows| proof_rows(rows))
        }
    });
    if worker {
        // Bounded cache entry is already populated by the typed worker binder.
        load(
            packet,
            WORKER_LEASE,
            Shape::Object(Some("ub-review.resource_lease.v1")),
            &mut invalid,
        );
    }
    // Only discover retained sensor artifacts, never infer them from queue rows.
    let sensors = sensor_paths(stable)?;
    for path in &sensors {
        load(packet, path, Shape::Object(None), &mut invalid);
    }
    let mut sources = vec![];
    for (path, cache) in packet.cached_evidence() {
        let state = match cache {
            Ok(Some(bytes)) => {
                sources.push(json!({"path":path,"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes))}));
                "read"
            }
            Ok(None) => "unavailable",
            Err(_) => "invalid",
        };
        meta.insert(path.to_owned(), state);
    }
    // A rejected parse can still have physically read, digest-bound bytes.
    for path in invalid {
        meta.insert(path, "invalid");
    }

    let sensor_count = tasks.as_ref().map(|rows| {
        rows.iter()
            .filter(|task| {
                task.source == TaskSource::Sensor && task.timing.process_started_at.is_some()
            })
            .count()
    });
    let proof_executions = tasks.as_ref().map(|rows| {
        rows.iter()
            .filter(|task| {
                task.source != TaskSource::Sensor && task.timing.process_started_at.is_some()
            })
            .count()
    });
    let value = json!({
        "schema":SCHEMA,"packet_kind":if worker {"worker"} else {"review"},"mode":"current","authority":"shadow-only",
        "revision":revision,"coverage":meta,"source_artifacts":sources,
        "counts":{"ledger_tasks":tasks.as_ref().map(Vec::len),
                  "executed_sensor_tasks":sensor_count,"executed_proof_command_tasks":proof_executions,
                  "proof_receipts":count,"portfolio_candidates":candidate_count,"queue_tasks":queue_count}
    });
    Ok(Prepared {
        value,
        revision,
        tasks,
        sensors,
        replay_issue,
    })
}

#[test]
#[ignore = "requires independently prepared UB_CURRENT_CASES corpus"]
fn current_report_metadata_and_provenance_match_same_input_bytes() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_CURRENT_CASES")?);
    let cases = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus parent"))?;
    for (name, kind) in [
        ("model-off", PacketKind::Review),
        ("model-on", PacketKind::Review),
        ("worker", PacketKind::Worker),
        ("worker-unresolved", PacketKind::Worker),
        ("structured-unavailable", PacketKind::Review),
        ("forged-task-snapshot", PacketKind::Review),
        ("optional-metrics-unpublished", PacketKind::Review),
        ("invalid-optional-metrics", PacketKind::Review),
        ("equivalent-reformatted-metrics", PacketKind::Review),
    ] {
        // Rust consumes only packet artifacts, never side-loading the oracle.
        let got = inspect(&cases.join(name), kind)
            .map_err(|error| anyhow::anyhow!("{name}: {error:?}"))?;
        let oracle: Value = serde_json::from_slice(&fs::read(cases.join(format!("{name}.json")))?)?;
        assert!(
            got.get("status").is_none(),
            "incomplete facts cannot claim a verdict"
        );
        for field in [
            "schema",
            "packet_kind",
            "mode",
            "authority",
            "revision",
            "coverage",
            "source_artifacts",
            "counts",
        ] {
            assert_eq!(got[field], oracle[field], "{name}/{field}");
        }
    }
    Ok(())
}

#[test]
fn read_once_provenance_does_not_hash_reopened_content() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("fixture.json");
    fs::write(&path, b"first")?;
    let mut packet = PacketInput::new(temp.path())?;
    assert_eq!(packet.read("fixture.json"), Ok(Some(b"first".as_slice())));
    // A controlled mutation verifies cache behavior, not race-proof custody.
    fs::write(&path, b"changed")?;
    assert_eq!(packet.read("fixture.json"), Ok(Some(b"first".as_slice())));
    let observed: Vec<_> = packet.cached_evidence().collect();
    assert_eq!(observed, [("fixture.json", Ok(Some(b"first".as_slice())))]);
    Ok(())
}
