//! Test-only canonical report for the retained legacy *review* shapes.
//! This deliberately refuses inputs with ledger/admission or unsupported surfaces.
//! It is not a CLI and cannot confer current proof or merge authority.
use super::proof_projection::grouped_shapes;
use super::{MAX_TASKS, PacketError, PacketInput, packet_input::INPUT_FILES, strict_json};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

const Q: &str = "work_queue.json";
const P: &str = "review/proof_portfolio.json";
const R: &str = "review/proof_receipts.json";
const G: &str = "review/gate_outcome.json";
const S: &str = "review/scheduler.json";
const SENSORS: &str = "sensors";
const MAX_ROWS_OUT: usize = 256;
const MAX_REPORT: usize = 512 * 1024;

// They are represented as unavailable on these retained inputs. Refusing a
// present unsupported surface prevents a partial port from silently dropping it.
const OUTSIDE_SLICE: &[&str] = &[
    "input/revision-admission.json",
    "review/task_ledger_snapshot.json",
    "task_ledger_events.ndjson",
    "review/resource_leases.json",
    "review/proof_requests.json",
    "review/fill-ledger.json",
    "review/receipt_routes.json",
    "review/calibration.json",
    "review/metrics.json",
    "review/ub-review-cost.json",
];

#[derive(Default)]
struct Projections {
    sources: BTreeMap<String, Value>,
    coverage: BTreeMap<String, &'static str>,
    issues: Bounded,
    observations: Bounded,
}
#[derive(Default)]
struct Bounded {
    rows: BTreeSet<(&'static str, &'static str, String)>,
    truncated: bool,
}
impl Bounded {
    fn push(&mut self, code: &'static str, path: &'static str, id: &str) {
        // ASCII diagnostic labels are the only currently supported shape.
        let row = (code, path, id.to_owned());
        if self.rows.contains(&row) {
            return;
        }
        if self.rows.len() == MAX_ROWS_OUT {
            self.truncated = true;
        } else {
            self.rows.insert(row);
        }
    }
    fn values(&self) -> Vec<Value> {
        self.rows
            .iter()
            .map(|(code, path, id)| json!({"code":code,"artifact":path,"identity":id}))
            .collect()
    }
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Projections {
    fn read(
        &mut self,
        packet: &mut PacketInput,
        path: &str,
        owner: &'static str,
    ) -> Result<Option<Value>, PacketError> {
        let Some(bytes) = packet.read(path).map_err(|_| PacketError::Input(owner))? else {
            self.coverage.insert(path.to_owned(), "unavailable");
            return Ok(None);
        };
        self.sources.insert(
            path.to_owned(),
            json!({"path":path,"bytes":bytes.len(),"sha256":digest(bytes)}),
        );
        self.coverage.insert(path.to_owned(), "read");
        strict_json::decode(bytes)
            .map(Some)
            .map_err(|_| PacketError::InvalidProjection(owner))
    }

    fn object(
        &mut self,
        packet: &mut PacketInput,
        path: &'static str,
        schema: &str,
    ) -> Result<Option<Value>, PacketError> {
        let value = self.read(packet, path, path)?;
        if value
            .as_ref()
            .is_some_and(|v| v.get("schema").and_then(Value::as_str) != Some(schema))
        {
            return Err(PacketError::InvalidProjection(path));
        }
        Ok(value)
    }
}

fn canonical(value: &Value) -> Result<Vec<u8>, PacketError> {
    let mut bytes =
        serde_json::to_vec(value).map_err(|_| PacketError::InvalidProjection("legacy report"))?;
    if bytes.len() >= MAX_REPORT {
        return Err(PacketError::Input("legacy report"));
    }
    bytes.push(b'\n');
    Ok(bytes)
}
fn checked_rows<'a>(value: &'a Value, path: &'static str) -> Result<&'a [Value], PacketError> {
    value
        .as_array()
        .filter(|a| a.len() <= MAX_TASKS && a.iter().all(Value::is_object))
        .map(Vec::as_slice)
        .ok_or(PacketError::InvalidProjection(path))
}
fn indexed<'a>(
    rows: &'a [Value],
    key: &str,
    path: &'static str,
) -> Result<BTreeMap<&'a str, &'a Value>, PacketError> {
    let mut index = BTreeMap::new();
    for row in rows {
        let id = identity(&row[key], path)?;
        if index.insert(id, row).is_some() {
            return Err(PacketError::InvalidProjection(path));
        }
    }
    Ok(index)
}
fn identity<'a>(value: &'a Value, path: &'static str) -> Result<&'a str, PacketError> {
    value
        .as_str()
        .filter(|id| {
            !id.trim().is_empty()
                && id.len() <= 120
                && id.bytes().all(|b| (0x20..0x7f).contains(&b))
        })
        .ok_or(PacketError::InvalidProjection(path))
}
fn oid(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        matches!(s.len(), 40 | 64)
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn sensor_paths(root: &Path) -> Result<Vec<String>, PacketError> {
    let dir = root.join(SENSORS);
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        _ => return Err(PacketError::Input(SENSORS)),
    }
    let mut paths = vec![];
    for entry in fs::read_dir(dir).map_err(|_| PacketError::Input(SENSORS))? {
        if paths.len() >= INPUT_FILES {
            return Err(PacketError::Input(SENSORS));
        }
        let name = entry
            .map_err(|_| PacketError::Input(SENSORS))?
            .file_name()
            .into_string()
            .map_err(|_| PacketError::Input(SENSORS))?;
        paths.push(format!("sensors/{name}/ub-review-sensor-status.json"));
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn inspect(root: &Path) -> Result<Vec<u8>, PacketError> {
    let stable = root.canonicalize().map_err(|_| PacketError::Root)?;
    let mut packet = PacketInput::new(&stable).map_err(|_| PacketError::Root)?;
    let mut p = Projections::default();
    for &path in OUTSIDE_SLICE {
        if packet
            .read(path)
            .map_err(|_| PacketError::Input(path))?
            .is_some()
        {
            return Err(PacketError::InvalidProjection(path));
        }
        p.coverage.insert(path.to_owned(), "unavailable");
    }
    p.coverage
        .insert("task_ledger".to_owned(), "legacy_unavailable");
    p.coverage.insert(
        "canonical_execution_equivalence".to_owned(),
        "not_available_before_860",
    );
    p.coverage.insert(
        "model_execution".to_owned(),
        "outside_sensor_proof_worker_ledger",
    );

    let queue_doc = p.object(&mut packet, Q, "ub-review.work_queue.v1")?;
    let queue = if let Some(doc) = &queue_doc {
        indexed(checked_rows(&doc["tasks"], Q)?, "id", Q)?
    } else {
        BTreeMap::new()
    };
    for row in queue.values() {
        if row["kind"] == "sensor" || row.get("lease").is_some() {
            for key in ["cpu", "memory_mb", "disk_mb", "timeout_sec"] {
                if !row["lease"][key]
                    .as_u64()
                    .is_some_and(|n| key != "cpu" || u32::try_from(n).is_ok())
                {
                    return Err(PacketError::InvalidProjection(Q));
                }
            }
        }
    }
    let portfolio = p.object(&mut packet, P, "ub-review.proof_portfolio.v1")?;
    let mut candidates = BTreeMap::new();
    if let Some(portfolio) = &portfolio {
        candidates = indexed(checked_rows(&portfolio["candidate_tasks"], P)?, "id", P)?;
        let decisions = indexed(checked_rows(&portfolio["decisions"], P)?, "task_id", P)?;
        if decisions.keys().ne(candidates.keys()) {
            p.issues.push("portfolio_decision_inventory", P, "");
        }
        if portfolio["candidate_count"].as_u64() != Some(candidates.len() as u64) {
            p.issues.push("portfolio_count_mismatch", P, "");
        }
        if let Some(selected) = portfolio["selected_task_ids"].as_array() {
            if selected.len() > MAX_TASKS {
                return Err(PacketError::TaskCount);
            }
            if selected.iter().all(Value::is_string) {
                let set: BTreeSet<_> = selected.iter().filter_map(Value::as_str).collect();
                if set.len() != selected.len() || set.iter().any(|id| !candidates.contains_key(id))
                {
                    p.issues.push("unexplained_selection", P, "");
                }
                if selected.is_empty()
                    && portfolio["budget_seconds"].as_u64() == Some(0)
                    && candidates
                        .values()
                        .any(|candidate| candidate["required"] == true)
                {
                    p.issues
                        .push("required_proof_starved_at_zero_remaining_budget", P, "");
                }
            } else {
                p.issues.push("invalid_selection", P, "");
            }
        } else {
            p.issues.push("invalid_selection", P, "");
        }
        if !oid(&portfolio["head"]) {
            p.issues.push("symbolic_head_persisted_as_authority", P, "");
        }
    }

    let proofs_doc = p.read(&mut packet, R, R)?;
    let proofs = if let Some(proofs) = &proofs_doc {
        checked_rows(proofs, R)?
    } else {
        &[]
    };
    drop(indexed(proofs, "id", R)?);
    let mut groups = BTreeMap::<String, Vec<String>>::new();
    let mut timeout_headroom = false;
    let mut number_of_commands = 0usize;
    for (i, proof) in proofs.iter().enumerate() {
        let id = identity(&proof["id"], R)?;
        if proof["schema"] != "ub-review.proof_receipt.v1" {
            return Err(PacketError::InvalidProjection(R));
        }
        if !oid(&proof["head"]) {
            p.issues.push("symbolic_head_persisted_as_authority", R, "");
        }
        for key in ["request_ids", "requested_by"] {
            if proof.get(key).is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|a| a.len() <= MAX_TASKS && a.iter().all(Value::is_string))
            }) {
                return Err(PacketError::InvalidProjection(R));
            }
        }
        let commands = checked_rows(&proof["commands"], R)?;
        let mut shape = BTreeMap::new();
        if commands.is_empty() {
            p.issues.push("empty_proof_receipt", R, id);
        }
        for (j, command) in commands.iter().enumerate() {
            number_of_commands += 1;
            if number_of_commands > MAX_TASKS {
                return Err(PacketError::TaskCount);
            }
            let side = command["side"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(PacketError::InvalidProjection(R))?;
            let status = command["status"]
                .as_str()
                .ok_or(PacketError::InvalidProjection(R))?;
            if shape.insert(side, status).is_some() {
                p.issues.push("duplicate_or_invalid_side", R, id);
            }
            let duration = command["duration_ms"]
                .as_u64()
                .ok_or(PacketError::InvalidProjection(R))?;
            if let Some(ceiling) = command["timeout_sec"].as_u64() {
                timeout_headroom |= u128::from(duration) < u128::from(ceiling) * 1000;
            }
            if matches!(status, "passed" | "failed" | "timed_out") {
                let in_queue = queue.contains_key(id);
                let in_portfolio = candidates.contains_key(id);
                if !in_queue {
                    p.issues.push("executed_proof_missing_from_queue", Q, id);
                }
                if !in_portfolio {
                    p.issues
                        .push("executed_proof_missing_from_portfolio", P, id);
                }
                if !in_queue
                    && !in_portfolio
                    && proof["requested_by"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == "impact-planner"))
                {
                    p.issues.push(
                        "executed_impact_receipt_missing_from_queue_and_portfolio",
                        R,
                        id,
                    );
                }
            }
            let fact = json!({"revision":proof["revision"],"kind":proof["kind"],
                              "mode":proof["test_patch_mode"],"side":command["side"],
                              "command":command["command"],"env":command["env"]});
            groups
                .entry(digest(&canonical(&fact)?))
                .or_default()
                .push(format!("{R}#/{i}/commands/{j}"));
        }
        if !grouped_shapes(proof, &shape) {
            p.issues.push("proof_result_command_mismatch", R, id);
        }
    }
    if timeout_headroom
        && portfolio.as_ref().is_some_and(|doc| {
            doc["budget_seconds"].as_u64() == Some(0)
                && doc["runtime"]["deadline_remaining_seconds"]
                    .as_u64()
                    .is_some_and(|n| n > 0)
        })
    {
        p.issues.push(
            "timeout_ceilings_exhausted_budget_before_actual_deadline",
            P,
            "",
        );
    }

    for path in sensor_paths(&stable)? {
        if let Some(sensor) = p.read(&mut packet, &path, SENSORS)? {
            let name = identity(&sensor["sensor"], SENSORS)?;
            let id = format!("sensor-{name}");
            if id.len() > 120 {
                return Err(PacketError::InvalidProjection(SENSORS));
            }
            if sensor["status"] == "ok"
                && queue
                    .get(id.as_str())
                    .is_some_and(|row| row["status"] == "planned")
            {
                p.issues.push("successful_sensor_left_planned", Q, &id);
            }
        }
    }
    if let Some(gate) = p.object(&mut packet, G, "ub-review.gate_outcome.v1")? {
        let required = gate["required_proof"]
            .as_object()
            .ok_or(PacketError::InvalidProjection(G))?;
        let get = |key| required.get(key).and_then(Value::as_u64).map(u128::from);
        if let (Some(matched), Some(passed), Some(failed), Some(skipped)) =
            (get("matched"), get("passed"), get("failed"), get("skipped"))
            && matched == passed + failed + skipped
        {
            if matched > passed {
                p.observations.push("required_proof_unproven", G, "");
                if gate["conclusion"] == "pass" {
                    p.issues
                        .push("legacy_pass_with_required_proof_unproven", G, "");
                }
            }
        } else {
            p.issues.push("required_count_mismatch", G, "");
        }
        if gate["conclusion"] == "pass" && gate["gate_result"] == "not_proven" {
            p.issues.push("legacy_pass_with_truthful_not_proven", G, "");
        }
    }
    if p.object(&mut packet, S, "ub-review.scheduler.v1")?
        .is_some()
    {
        p.coverage
            .insert("scheduler_task_counts".to_owned(), "not_exposed_by_v1");
    }
    let mut similar = Vec::new();
    let mut similar_truncated = false;
    for (fingerprint, mut refs) in groups.into_iter().filter(|(_, r)| r.len() > 1) {
        if similar.len() == MAX_ROWS_OUT {
            similar_truncated = true;
            break;
        }
        refs.sort();
        similar.push(json!({"candidate_fingerprint":fingerprint,"receipt_references":refs,"equivalence":"unproven"}));
    }
    let status = if p.issues.rows.is_empty() && !p.issues.truncated {
        "unverifiable"
    } else {
        "contradictory"
    };
    canonical(&json!({
        "schema":"ub-review.task_projection_reconciliation.v1", "packet_kind":"review", "mode":"legacy",
        "authority":"shadow-only","status":status,"revision":null, "input_unavailable":false,
        "issues":p.issues.values(), "issue_count_retained":p.issues.rows.len(),"issues_truncated":p.issues.truncated,
        "observations":p.observations.values(), "observations_truncated":p.observations.truncated,
        "counts":{"ledger_tasks":null,"executed_sensor_tasks":null,"executed_proof_command_tasks":null,
                  "proof_receipts":proofs_doc.as_ref().map(|_| proofs.len()),"queue_tasks":queue_doc.as_ref().map(|_|queue.len()),
                  "portfolio_candidates":portfolio.as_ref().map(|_|candidates.len())},
        "similar_command_candidates":similar,"similar_groups_truncated":similar_truncated,
        "source_artifacts":p.sources.into_values().collect::<Vec<_>>(),"coverage":p.coverage
    }))
}

#[derive(Deserialize)]
struct Oracle {
    bytes: usize,
    sha256: String,
}
#[test]
#[ignore = "requires independently prepared UB_LEGACY_CASES corpus"]
fn retained_legacy_reports_match_exact_canonical_bytes() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_LEGACY_CASES")?);
    let cases: BTreeMap<String, Oracle> = serde_json::from_slice(&fs::read(&manifest)?)?;
    let root = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus directory"))?;
    assert_eq!(cases.len(), 6);
    for (case, oracle) in cases {
        let got = inspect(&root.join("packets").join(&case))
            .map_err(|e| anyhow::anyhow!("{case}: {e:?}"))?;
        let expected = fs::read(root.join(format!("{case}.json")))?;
        assert_eq!(expected.len(), oracle.bytes, "{case}");
        assert_eq!(digest(&expected), oracle.sha256, "{case}");
        assert_eq!(
            String::from_utf8(got)?,
            String::from_utf8(expected)?,
            "{case}"
        );
    }
    Ok(())
}
#[test]
fn retained_legacy_port_refuses_unmigrated_authority_and_unsafe_inputs() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("input"))?;
    fs::write(dir.path().join("input/revision-admission.json"), b"{}")?;
    assert!(matches!(
        inspect(dir.path()),
        Err(PacketError::InvalidProjection(
            "input/revision-admission.json"
        ))
    ));
    fs::remove_file(dir.path().join("input/revision-admission.json"))?;
    fs::create_dir(dir.path().join("review"))?;
    fs::write(
        dir.path().join(G),
        b"{\"schema\":\"ub-review.gate_outcome.v1\",\"schema\":\"duplicate\"}",
    )?;
    assert!(matches!(
        inspect(dir.path()),
        Err(PacketError::InvalidProjection(G))
    ));
    Ok(())
}
