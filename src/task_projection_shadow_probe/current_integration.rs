//! Integration harness for a bounded current-fixture subdomain.
//! All reports are test-only and cannot be used to qualify installed packets.
use super::{
    PacketError, PacketInput, PacketKind, WORKER_PROOF, current_metadata, decode, proof_projection,
    raw_grants, report_output, route_lease, sensor_compare,
};
use crate::task_ledger::{
    TaskReceiptOutcome, TaskRequirement, TaskSnapshot, TaskSource, TaskTerminalDisposition,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[cfg(test)]
use std::{fs, io};

const CAP: usize = 256;
const GATE: &str = "review/gate_outcome.json";
const REQUESTS: &str = "review/proof_requests.json";
const PROOF: &str = "review/proof_receipts.json";
const FILL: &str = "review/fill-ledger.json";
type Finding = (String, String, String);

#[derive(Default)]
struct Channel {
    rows: BTreeSet<Finding>,
    truncated: bool,
}
impl Channel {
    fn put(&mut self, row: Finding) {
        if self.rows.contains(&row) {
            return;
        }
        if self.rows.len() >= CAP {
            self.truncated = true;
        } else {
            self.rows.insert(row);
        }
    }
    fn add(&mut self, code: &str, path: &str, id: &str) {
        self.put((code.to_owned(), path.to_owned(), id.to_owned()));
    }
    fn extend(&mut self, rows: impl IntoIterator<Item = Finding>, truncated: bool) {
        for row in rows {
            self.put(row);
        }
        self.truncated |= truncated;
    }
    fn values(&self) -> Vec<Value> {
        self.rows.iter().map(|(code,artifact,identity)|json!({"code":code,"artifact":artifact,"identity":identity})).collect()
    }
}

fn proof_outcomes_and_similarity(
    packet: &mut PacketInput,
    kind: PacketKind,
    tasks: &[TaskSnapshot],
    revision: &crate::RevisionRef,
    issues: &mut Channel,
    observations: &mut Channel,
) -> Result<Vec<Value>, PacketError> {
    let (path, worker) = match kind {
        PacketKind::Worker => (WORKER_PROOF, true),
        PacketKind::Review => (PROOF, false),
    };
    let proofs: Vec<Value> = if worker {
        vec![decode(packet, path)?]
    } else {
        decode(packet, path)?
    };
    let credits: BTreeSet<_> = tasks
        .iter()
        .filter_map(|task| match &task.receipt {
            Some(TaskReceiptOutcome::Created { reference }) => Some(reference.as_str()),
            _ => None,
        })
        .collect();
    let revision = serde_json::to_value(revision).map_err(|_| PacketError::InvalidAdmission)?;
    let mut groups = BTreeMap::<String, Vec<String>>::new();
    let mut passed_requests = BTreeSet::new();
    let mut full_requests = BTreeMap::<&str, Vec<(&str, bool)>>::new();
    for (i, p) in proofs.iter().enumerate() {
        let commands = p["commands"]
            .as_array()
            .ok_or(PacketError::InvalidProjection(path))?;
        let mut shape = BTreeMap::new();
        let mut all_credited = !commands.is_empty();
        let mut one_passed = false;
        for (j, c) in commands.iter().enumerate() {
            let side = c["side"]
                .as_str()
                .ok_or(PacketError::InvalidProjection(path))?;
            let status = c["status"]
                .as_str()
                .ok_or(PacketError::InvalidProjection(path))?;
            shape.insert(side, status);
            let reference = if worker {
                format!("{path}#/commands/{j}")
            } else {
                format!("{path}#/{i}/commands/{j}")
            };
            let credited = credits.contains(reference.as_str());
            all_credited &= credited;
            one_passed |= (credited || tasks.is_empty()) && status == "passed";
            let fingerprint =
                report_output::canonical(json!({"revision":p["revision"],"kind":p["kind"],
                "mode":p["test_patch_mode"],"side":side,"command":c["command"],"env":c["env"]}))
                .map_err(|_| PacketError::InvalidProjection(path))?;
            groups
                .entry(format!("{:x}", Sha256::digest(fingerprint)))
                .or_default()
                .push(reference);
        }
        if worker {
            continue;
        }
        let sound = p["revision"] == revision
            && shape.len() == commands.len()
            && proof_projection::grouped_shapes(p, &shape);
        if !sound && p["revision"] == revision {
            issues.add(
                "proof_result_command_mismatch",
                path,
                p["id"].as_str().unwrap_or(""),
            );
        }
        let result = p["result"].as_str().unwrap_or("");
        for request in p["request_ids"]
            .as_array()
            .ok_or(PacketError::InvalidProjection(path))?
        {
            let id = request
                .as_str()
                .ok_or(PacketError::InvalidProjection(path))?;
            if one_passed && p["revision"] == revision {
                passed_requests.insert(id);
            }
            full_requests
                .entry(id)
                .or_default()
                .push((result, sound && all_credited));
        }
    }
    if !worker {
        let gate: Value = decode(packet, GATE)?;
        let requests: Vec<Value> = decode(packet, REQUESTS)?;
        let counters = &gate["required_proof"];
        let count = |key| counters[key].as_u64().map(u128::from);
        if let (Some(matched), Some(passed), Some(failed), Some(skipped)) = (
            count("matched"),
            count("passed"),
            count("failed"),
            count("skipped"),
        ) && matched == passed + failed + skipped
        {
            if matched > passed {
                observations.add("required_proof_unproven", GATE, "");
                if gate["conclusion"] == "pass" {
                    issues.add("legacy_pass_with_required_proof_unproven", GATE, "");
                }
            }
        } else {
            issues.add("required_count_mismatch", GATE, "");
        }
        if gate["conclusion"] == "pass" && gate["gate_result"] == "not_proven" {
            issues.add("legacy_pass_with_truthful_not_proven", GATE, "");
        }
        let mut required = [0_u64; 4];
        for request in requests
            .iter()
            .filter(|request| request["required"] == true)
        {
            let id = request["id"]
                .as_str()
                .ok_or(PacketError::InvalidProjection(REQUESTS))?;
            if !passed_requests.contains(id) {
                observations.add("required_request_without_satisfying_receipt", REQUESTS, id);
            }
            if request["lane"] != "intelligent-ci-policy" {
                continue;
            }
            required[0] += 1;
            let matching = full_requests.get(id).map(Vec::as_slice).unwrap_or_default();
            if matching.len() > 1 {
                issues.add("ambiguous_required_receipt", path, id);
            }
            let slot = match matching.first().map(|x| x.0) {
                Some("head_passed" | "discriminating") => 1,
                Some("head_failed" | "timed_out") => 2,
                _ => 3,
            };
            required[slot] += 1;
            if gate["conclusion"] == "pass"
                && !matching.iter().any(|(result, proof)| {
                    *proof && matches!(*result, "head_passed" | "discriminating")
                })
            {
                issues.add("pass_without_required_receipt", GATE, id);
            }
        }
        if gate["required_proof"]["matched"].as_u64() != Some(required[0]) {
            issues.add("required_request_count_mismatch", GATE, "");
        }
        if gate["required_proof"]
            != json!({"matched":required[0],"passed":required[1],"failed":required[2],"skipped":required[3]})
        {
            issues.add("required_receipt_count_mismatch", GATE, "");
        }
    }
    Ok(groups.into_iter().filter(|(_,refs)|refs.len()>1).map(|(fingerprint,mut refs)|{
        refs.sort();
        json!({"candidate_fingerprint":fingerprint,"receipt_references":refs,"equivalence":"unproven"})
    }).collect())
}

// Compare the published fill selection against independently replayed execution.
fn fill_and_required_consumers(
    packet: &mut PacketInput,
    tasks: &[TaskSnapshot],
    fill_read: bool,
    issues: &mut Channel,
    observations: &mut Channel,
) -> Result<bool, PacketError> {
    let fill: Option<Value> = if fill_read {
        Some(decode(packet, FILL)?)
    } else {
        None
    };
    let mut index = BTreeMap::new();
    let mut invalid_rows = false;
    if let Some(fill) = &fill {
        if let Some(entries) = fill["entries"]
            .as_array()
            .filter(|rows| rows.len() <= super::MAX_TASKS && rows.iter().all(Value::is_object))
        {
            for row in entries {
                let kind = row["kind"].as_str();
                let id = row["check_id"].as_str();
                if index.insert((kind, id), row).is_some() {
                    issues.add(
                        "duplicate_fill_entry",
                        FILL,
                        id.unwrap_or("invalid-identity"),
                    );
                }
            }
        } else {
            issues.add("invalid_projection_rows", FILL, "entries");
            invalid_rows = true;
        }
    }
    for task in tasks {
        let id = task.id.as_str();
        if fill_read
            && task.source == TaskSource::Sensor
            && task.timing.process_started_at.is_some()
        {
            let check = id.strip_prefix("sensor-").unwrap_or(id);
            match index.get(&(Some("sensor"), Some(check))) {
                None => issues.add("executed_sensor_missing_from_fill", FILL, id),
                Some(row) if row["selected"] != true => {
                    issues.add("fill_execution_selection_mismatch", FILL, id);
                }
                Some(_) => {}
            }
        }
        if !id.starts_with("proof-request-")
            && (task.execution_disposition != Some(TaskTerminalDisposition::Succeeded)
                || !matches!(&task.receipt, Some(TaskReceiptOutcome::Created { .. })))
            && task
                .consumers
                .iter()
                .any(|c| c.requirement() == TaskRequirement::Required)
        {
            observations.add("required_consumer_unsatisfied", super::SNAPSHOT, id);
        }
    }
    Ok(invalid_rows)
}

pub(super) fn build(root: &Path, kind: PacketKind) -> Result<Value, PacketError> {
    // One packet cache and canonical replay for all five projection consumers.
    let root = root.canonicalize().map_err(|_| PacketError::Root)?;
    let mut packet = PacketInput::new(&root).map_err(|_| PacketError::Root)?;
    let prepared = current_metadata::prepare(&root, &mut packet, kind)?;
    let tasks = prepared.tasks.unwrap_or_default();
    let mut report = prepared.value;
    let mut issues = Channel::default();
    let mut observations = Channel::default();
    let summary = proof_projection::inspect_from(
        &mut packet,
        kind,
        &prepared.revision,
        &tasks,
        report["coverage"]["review/metrics.json"] == "invalid",
    )?;
    if let Some(code) = prepared.replay_issue {
        issues.add(code, super::SNAPSHOT, "");
    }
    for path in [super::SNAPSHOT, super::EVENTS] {
        if report["coverage"][path] == "unavailable" {
            issues.add("missing_projection", path, "");
        }
    }
    for issue in summary.issues {
        issues.put((issue.code.to_owned(), issue.artifact, issue.identity));
    }
    for observation in summary.observations {
        observations.put((
            observation.code.to_owned(),
            observation.artifact,
            observation.identity,
        ));
    }
    let grants = raw_grants::inspect_from(&mut packet, kind, &tasks)?;
    issues.extend(grants.rows, grants.overflow);
    let mut input_unavailable = prepared.replay_issue == Some("ledger_input_budget_or_path");
    if kind == PacketKind::Review {
        let sensors = sensor_compare::inspect_from(&mut packet, &tasks, &prepared.sensors)?;
        issues.extend(sensors.issues, sensors.overflow);
        let routes = route_lease::inspect_from(&mut packet, &prepared.revision)?;
        input_unavailable |= routes.input_unavailable;
        issues.extend(routes.issues, routes.overflow);
    }
    if let Some(coverage) = report["coverage"].as_object() {
        for (path, state) in coverage.iter().filter(|(_, v)| *v == "invalid") {
            let _ = state;
            issues.add("invalid_projection", path, "");
            input_unavailable = true;
        }
    }
    input_unavailable |= issues.rows.iter().any(|(code, _, _)| {
        matches!(
            code.as_str(),
            "invalid_lease_quantity"
                | "invalid_metric_duration"
                | "command_duration_sum_overflow"
                | "portfolio_revision_unavailable"
        )
    });
    input_unavailable |= fill_and_required_consumers(
        &mut packet,
        &tasks,
        report["coverage"][FILL] == "read",
        &mut issues,
        &mut observations,
    )?;
    let similar = proof_outcomes_and_similarity(
        &mut packet,
        kind,
        &tasks,
        &prepared.revision,
        &mut issues,
        &mut observations,
    )?;
    report["input_unavailable"] = json!(input_unavailable);
    report["status"] = json!(if !issues.rows.is_empty() || issues.truncated {
        "contradictory"
    } else if report["coverage"]["task_ledger"] == "replay_verified" {
        "coherent"
    } else {
        "unverifiable"
    });
    report["issue_count_retained"] = json!(issues.rows.len());
    report["issues_truncated"] = json!(issues.truncated);
    report["issues"] = json!(issues.values());
    report["observations_truncated"] = json!(observations.truncated);
    report["observations"] = json!(observations.values());
    report["similar_groups_truncated"] = json!(similar.len() > CAP);
    report["similar_command_candidates"] = json!(similar.into_iter().take(CAP).collect::<Vec<_>>());
    Ok(report)
}

#[test]
#[ignore = "requires independently prepared UB_INTEGRATION_CASES corpus"]
fn native_current_builder_and_output_match_entire_reference_reports() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_INTEGRATION_CASES")?);
    let corpus = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus"))?;
    for (name, kind) in [
        ("model-off", PacketKind::Review),
        ("model-on", PacketKind::Review),
        ("worker", PacketKind::Worker),
        ("worker-unresolved", PacketKind::Worker),
        ("worker-invalid-timeout", PacketKind::Worker),
        ("worker-invalid-memory", PacketKind::Worker),
        ("worker-invalid-disk", PacketKind::Worker),
        ("worker-invalid-cpu", PacketKind::Worker),
        ("worker-unresolved-invalid-quantity", PacketKind::Worker),
        ("structured-unavailable", PacketKind::Review),
        ("forged-task-snapshot", PacketKind::Review),
        ("invalid-optional-metrics", PacketKind::Review),
        ("snapshot-with-extra-outer-field", PacketKind::Review),
        ("snapshot-stale-revision", PacketKind::Review),
        ("snapshot-semantics-disagreement", PacketKind::Review),
        ("truncated-event-stream", PacketKind::Review),
        ("forged-plus-invalid-metrics", PacketKind::Review),
        ("missing-snapshot", PacketKind::Review),
        ("optional-metrics-unpublished", PacketKind::Review),
        ("equivalent-reformatted-metrics", PacketKind::Review),
    ] {
        let packet = corpus.join(name);
        let expected = fs::read(corpus.join(format!("{name}.json")))?;
        let temp = tempfile::tempdir()?;
        let review = temp.path().join("review");
        fs::create_dir(&review)?;
        let dest = review.join("task_projection_reconciliation.json");
        let stale = b"stale test report";
        fs::write(&dest, stale)?;
        let json: Value = serde_json::from_slice(&expected)?;
        let wanted = if json["input_unavailable"] == true {
            2
        } else if json["status"] == "coherent" {
            0
        } else {
            1
        };
        for mode in [
            report_output::OutputMode::ReadOnly,
            report_output::OutputMode::Replace,
        ] {
            let mut got = vec![];
            let code = report_output::execute(
                temp.path(),
                mode,
                &mut got,
                || build(&packet, kind).map_err(|e| io::Error::other(format!("{name}: {e:?}"))),
                || Ok(()),
            )?;
            assert_eq!(code, wanted, "{name} {mode:?}");
            assert_eq!(
                std::str::from_utf8(&got)?,
                std::str::from_utf8(&expected)?,
                "{name} {mode:?}"
            );
            if mode == report_output::OutputMode::ReadOnly {
                assert_eq!(fs::read(&dest)?, stale);
            } else {
                assert_eq!(fs::read(&dest)?, got);
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires independently prepared UB_INTEGRATION_CASES corpus"]
fn malformed_replay_keeps_bound_revision_but_not_execution_credit() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_INTEGRATION_CASES")?);
    let corpus = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus"))?;
    let report = build(&corpus.join("forged-task-snapshot"), PacketKind::Review)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert_eq!(report["coverage"]["task_ledger"], "unverifiable");
    assert!(report["revision"].is_object());
    assert!(report["counts"]["ledger_tasks"].is_null());
    assert!(report["counts"]["executed_proof_command_tasks"].is_null());
    assert_eq!(report["status"], "contradictory");
    Ok(())
}

#[test]
fn shared_accumulator_never_spends_two_rows_on_same_finding() {
    let mut d = Channel::default();
    for i in 0..CAP {
        d.add("test", "path", &i.to_string());
    }
    d.add("test", "path", "0");
    assert!(!d.truncated);
    d.add("test", "path", "new");
    assert!(d.truncated);
    assert_eq!(d.rows.len(), CAP);
}

#[test]
#[ignore = "requires independently prepared UB_INTEGRATION_CASES corpus"]
fn malformed_worker_quantity_cannot_substitute_for_bound_revision() -> anyhow::Result<()> {
    let manifest = std::path::PathBuf::from(std::env::var("UB_INTEGRATION_CASES")?);
    let corpus = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus"))?;
    let src = corpus.join("worker-invalid-timeout");
    let isolated = tempfile::tempdir()?;
    fs::copy(
        src.join(super::WORKER_PROOF),
        isolated.path().join(super::WORKER_PROOF),
    )?;
    let mut lease: Value = serde_json::from_slice(&fs::read(src.join(super::WORKER_LEASE))?)?;
    lease["revision"]["reviewed_commit"] = json!("a".repeat(40));
    fs::write(
        isolated.path().join(super::WORKER_LEASE),
        serde_json::to_vec(&lease)?,
    )?;
    assert!(matches!(
        build(isolated.path(), PacketKind::Worker),
        Err(PacketError::WorkerRevision)
    ));
    Ok(())
}

#[test]
#[ignore = "requires independently prepared UB_RETAINED_CASES corpus"]
fn retained_hosted_packet_comparison() -> anyhow::Result<()> {
    let corpus = std::path::PathBuf::from(std::env::var("UB_RETAINED_CASES")?);
    let manifest: Vec<Value> = serde_json::from_slice(&fs::read(corpus.join("manifest.json"))?)?;
    let mut compared = 0;
    let mut equal = 0;
    for row in &manifest {
        let n = row["id"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("artifact id"))?;
        let root = corpus.join(n.to_string());
        let python = fs::read(corpus.join(format!("{n}.python.json")))?;
        let run = row["run"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("run id"))?;
        let expected_exit = row["oracle_exit"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("oracle exit"))?;
        assert_eq!(format!("{:x}", Sha256::digest(&python)), row["oracle_sha"]);
        assert_eq!(row["original_equals_current_oracle"], true);
        let revision = super::bind_review(&mut PacketInput::new(&root)?)
            .map_err(|error| anyhow::anyhow!("retained artifact {n} admission: {error:?}"))?;
        let output = tempfile::tempdir()?;
        fs::create_dir(output.path().join("review"))?;
        let sink = output
            .path()
            .join("review/task_projection_reconciliation.json");
        let stale = b"old report";
        fs::write(&sink, stale)?;
        let report = build(&root, PacketKind::Review)
            .map_err(|e| anyhow::anyhow!("retained artifact {n}, run {run}: {e:?}"))?;
        let mut passed = true;
        for mode in [
            report_output::OutputMode::ReadOnly,
            report_output::OutputMode::Replace,
        ] {
            let mut native = Vec::new();
            let exit = report_output::execute(
                output.path(),
                mode,
                &mut native,
                || Ok(report.clone()),
                || Ok(()),
            )?;
            assert_eq!(u64::from(exit), expected_exit, "{run} {n} {mode:?}");
            assert_eq!(
                fs::read(&sink)?,
                match mode {
                    report_output::OutputMode::ReadOnly => stale.as_slice(),
                    report_output::OutputMode::Replace => native.as_slice(),
                }
            );
            let parity = super::transition_receipt::compare(
                Some(&revision),
                super::transition_receipt::Capture::Completed {
                    exit: u8::try_from(expected_exit)?,
                    stdout: &python,
                },
                super::transition_receipt::Capture::Completed {
                    exit,
                    stdout: &native,
                },
            );
            let receipt = serde_json::to_value(parity)?;
            assert_eq!(receipt["authority"], "shadow-only");
            assert_eq!(
                receipt["schema"],
                "ub-review.task_projection_migration_receipt.v1"
            );
            assert_eq!(
                receipt["comparison"], "match_unavailable_input",
                "retained {run} {n} {mode:?}"
            );
            passed &= native == python;
        }
        compared += 1;
        if passed {
            equal += 1;
            println!("{run} {n} exact, both output modes");
        } else {
            let reference: Value = serde_json::from_slice(&python)?;
            let keys: Vec<_> = report
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, v)| &reference[k] != *v)
                .map(|(k, _)| k.as_str())
                .collect();
            println!("{run} {n} differing_sections={keys:?}");
        }
    }
    println!(
        "eligible={} compared={compared} byte_equal={equal}",
        manifest.len()
    );
    assert!(manifest.len() >= 10, "retained packet floor not met");
    assert_eq!(manifest.len(), compared);
    assert_eq!(compared, equal, "unexplained retained packet differences");
    Ok(())
}
