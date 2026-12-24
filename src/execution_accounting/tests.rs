use super::*;
use crate::tests::{sensor_plan, test_plan};
use crate::{
    ProofTaskLedger, SensorTaskLedger, publish_terminal_portfolio, write_proof_receipt_artifacts,
};
use serde_json::{Value, json};
use std::time::Instant;

fn revision() -> RevisionRef {
    RevisionRef {
        digest: "a".repeat(64),
        reviewed_commit: "b".repeat(40),
        semantics: "candidate_head".to_owned(),
    }
}

type Pins = BTreeMap<String, String>;

fn fixture(out: &Path) -> Result<(Plan, Pins)> {
    fixture_with_requirement(out, true)
}

fn fixture_with_requirement(out: &Path, require_success: bool) -> Result<(Plan, Pins)> {
    use TaskTerminalDisposition::*;
    let mut sensors = Vec::new();
    for status in ["ok", "failed", "timed_out", "missing", "skipped"] {
        let mut sensor = sensor_plan(status, "probe", status != "skipped");
        sensor.required = status == "missing" || (status == "ok" && require_success);
        sensor.reason = "retained status detail".into();
        sensors.push(sensor);
    }
    let plan = test_plan(sensors);
    let revision = revision();
    let ledger = SensorTaskLedger::initialize(&revision, &plan, false, &Instant::now())?;
    let recorder = ledger.recorder();
    for sensor in &plan.sensors {
        let status = sensor.id.as_str();
        let path = sensor_receipt_reference(sensor);
        let bytes = serde_json::to_vec_pretty(&json!({
            "sensor":status, "status":status,"reason":sensor.reason,
            "duration_ms":if matches!(status,"missing"|"skipped") {0} else {731},
            "timed_out":status=="timed_out","required":sensor.required,
            "exit_code":match status { "ok"=>Some(0),"failed"=>Some(1),_=>None }
        }))?;
        fs::create_dir_all(out.join("sensors").join(status))?;
        fs::write(out.join(&path), &bytes)?;
        if !sensor.run {
            continue;
        }
        ledger.setup_started(sensor)?;
        recorder.observe_receipt(path, sha256_hex(&bytes))?;
        if status == "missing" {
            ledger.setup_failed(sensor, true)?;
        } else {
            ledger.run_started(sensor)?;
            ledger.process_finished(
                sensor,
                match status {
                    "ok" => Succeeded,
                    "failed" => DeterministicFailure,
                    _ => TimedOut,
                },
            )?;
            ledger.cleanup_finished(sensor)?;
            ledger.receipt_recorded_and_resources_released(sensor, true)?;
        }
    }
    write_proof_receipt_artifacts(out, &[], Some(&revision))?;
    publish_terminal_portfolio(out, &revision, &[], &[], &[])?;
    ProofTaskLedger::new(recorder.clone()).reconcile_published_receipts(out)?;
    let pins = recorder.seal_and_write(out)?;
    assert!(recorder.seal_and_write(out).is_err());
    assert!(ledger.setup_started(&plan.sensors[0]).is_err());
    assert!(
        recorder
            .observe_receipt("late".into(), "missing".into())
            .is_err()
    );
    Ok((plan, pins))
}

#[test]
fn terminal_accounting_preserves_sensor_status_and_separates_actual_execution() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let out = temp.path();
    let (plan, pins) = fixture(out)?;
    publish(out, &revision(), &plan, pins.clone())?;
    let original = fs::read(out.join(OUTPUT))?;
    publish(out, &revision(), &plan, pins)?;
    assert_eq!(original, fs::read(out.join(OUTPUT))?);
    let report: Value = serde_json::from_slice(&original)?;
    assert_eq!(report["revision"], json!(revision()));
    assert_eq!(report["physical_executions"], 3);
    let tasks = report["tasks"].as_array().context("missing rows")?;
    assert_eq!(tasks.len(), plan.sensors.len());
    for sensor in &plan.sensors {
        let id = sensor.id.as_str();
        let task = tasks
            .iter()
            .find(|t| t["task_id"] == format!("sensor-{id}"))
            .context("missing task")?;
        let path = sensor_receipt_reference(sensor);
        let raw = fs::read(out.join(&path))?;
        let status: Value = serde_json::from_slice(&raw)?;
        assert_eq!(report["source_sha256"][&path], sha256_hex(&raw));
        for key in ["status", "reason", "duration_ms", "exit_code", "timed_out"] {
            assert_eq!(task["observation"][key], status[key]);
        }
        assert_eq!(
            task["authority"],
            if sensor.required {
                "Required"
            } else {
                "Diagnostic"
            }
        );
        assert_eq!(
            task["process_started"],
            !matches!(id, "skipped" | "missing")
        );
        assert_eq!(task["receipt_reference"].is_null(), id == "skipped");
        if id == "missing" {
            assert_eq!(task["state"]["ResourcesReleased"], "SetupFailed");
        }
        if id == "skipped" {
            assert_eq!(task["state"]["TerminallyDeclined"], "Refused");
        }
    }
    // A new proof publication invalidates the previous marker immediately.
    write_proof_receipt_artifacts(out, &[], Some(&revision()))?;
    assert!(!out.join(OUTPUT).exists());
    Ok(())
}

#[test]
fn snapshot_or_receipt_substitution_cannot_leave_a_complete_marker() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let out = temp.path();
    let (plan, pins) = fixture(out)?;
    let rev = revision();
    let first = sensor_receipt_reference(&plan.sensors[0]);
    for path in [SNAPSHOT, EVENTS, HISTORY, PORTFOLIO, PROOFS, &first] {
        publish(out, &rev, &plan, pins.clone())?;
        let file = out.join(path);
        let mut raw = fs::read(&file)?;
        fs::remove_file(&file)?;
        assert!(publish(out, &rev, &plan, pins.clone()).is_err(), "{path}");
        assert!(!out.join(OUTPUT).exists());
        raw.push(b' ');
        fs::write(&file, &raw)?;
        if path != PORTFOLIO {
            assert!(publish(out, &rev, &plan, pins.clone()).is_err(), "{path}");
            assert!(!out.join(OUTPUT).exists());
        }
        raw.pop();
        fs::write(&file, &raw)?;
    }
    let mut wrong = rev.clone();
    wrong.digest = "1".repeat(64);
    assert!(publish(out, &wrong, &plan, pins.clone()).is_err());
    let mut missing = pins.clone();
    missing.remove(&first);
    assert!(publish(out, &rev, &plan, missing).is_err());
    let mut orphan = pins.clone();
    orphan.insert("unexpected".into(), "unknown".into());
    assert!(publish(out, &rev, &plan, orphan).is_err());
    let mut omitted = plan.clone();
    omitted.sensors.remove(0);
    assert!(publish(out, &rev, &omitted, pins.clone()).is_err());
    let orphan_file = out.join("sensors/unclaimed/ub-review-sensor-status.json");
    fs::create_dir_all(out.join("sensors/unclaimed"))?;
    fs::write(&orphan_file, b"{}")?;
    assert!(publish(out, &rev, &plan, pins.clone()).is_err());
    fs::remove_file(orphan_file)?;
    let mut duplicate = plan.clone();
    duplicate.sensors.push(plan.sensors[0].clone());
    assert!(publish(out, &rev, &duplicate, pins).is_err());
    assert!(!out.join(OUTPUT).exists());
    Ok(())
}

#[test]
fn duplicate_commands_stale_receipts_and_unresolved_portfolio_entries_are_rejected() -> Result<()> {
    let rev = revision();
    let digests = BTreeMap::from([(PROOFS.into(), "aa".into()), (HISTORY.into(), "bb".into())]);
    let mut row: ProofReceipt = serde_json::from_value(json!({
        "revision":rev, "schema":crate::PROOF_RECEIPT_SCHEMA,"id":"proof-a","kind":"focused-head",
        "request_ids":["first","late"],"requested_by":["policy"],"base":"B","head":"H",
        "test_patch_mode":"head-only","result":"head_passed","reason":"completed",
        "commands":[{"side":"head","command":"cargo test","status":"passed","reason":"completed",
            "duration_ms":15,"timed_out":false,"exit_code":0,"timeout_sec":60,"stdout":"out","stderr":"err"}]
    }))?;
    let terminal = json!({"schema":"ub-review.proof_portfolio_terminal.v1","revision":rev,
        "source_plan":HISTORY,"source_plan_sha256":"bb","source_receipts":PROOFS,"source_receipts_sha256":"aa",
        "receipts":[{"id":row.id,"kind":row.kind,"source_index":0,"result":row.result}],"missing_receipt_ids":[]});
    let collect = |view: Value, receipt: &ProofReceipt| {
        proof_observations(
            &rev,
            serde_json::from_value(view)?,
            std::slice::from_ref(receipt),
            &digests,
        )
    };
    let initial = collect(terminal.clone(), &row)?;
    assert_eq!(initial.len(), 1);
    assert_eq!(
        initial["proof-command-proof-a-head"].path,
        "review/proof_receipts.json#/0/commands/0"
    );
    let mut unbound = terminal.clone();
    unbound["missing_receipt_ids"] = json!(["absent"]);
    assert!(collect(unbound, &row).is_err());
    let mut swapped = terminal.clone();
    swapped["receipts"][0]["source_index"] = json!(1);
    assert!(collect(swapped, &row).is_err());
    row.commands.push(row.commands[0].clone());
    assert!(collect(terminal.clone(), &row).is_err());
    row.commands.pop();
    row.revision = None;
    assert!(collect(terminal, &row).is_err());
    Ok(())
}

#[test]
fn same_revision_valid_pair_cannot_replace_current_sensor_authority() -> Result<()> {
    let old = tempfile::tempdir()?;
    let current = tempfile::tempdir()?;
    let (old_plan, old_pins) = fixture_with_requirement(old.path(), false)?;
    let (plan, pins) = fixture(current.path())?;
    publish(old.path(), &revision(), &old_plan, old_pins)?;
    publish(current.path(), &revision(), &plan, pins.clone())?;
    for name in [EVENTS, SNAPSHOT] {
        fs::copy(old.path().join(name), current.path().join(name))?;
    }
    let outcome = publish(current.path(), &revision(), &plan, pins);
    assert!(outcome.is_err());
    assert!(!current.path().join(OUTPUT).exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_unknown_sensor_directory_is_not_silently_ignored() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let out = temp.path();
    let (plan, pins) = fixture(out)?;
    std::os::unix::fs::symlink(out.join("sensors/ok"), out.join("sensors/alias"))?;
    assert!(publish(out, &revision(), &plan, pins).is_err());
    assert!(!out.join(OUTPUT).exists());
    Ok(())
}
