#!/usr/bin/env python3
"""Run #957 regressions or independently replay frozen #962 packets offline."""
from __future__ import annotations

import argparse
import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("task_projections", HERE / "reconcile-task-projections.py")
assert spec is not None and spec.loader is not None
subject = importlib.util.module_from_spec(spec)
spec.loader.exec_module(subject)
verifier = subject.verifier_module()


def write_json(root: Path, path: str, value: object) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(subject.canonical(value))


def read_json(root: Path, path: str) -> object:
    return json.loads((root / path).read_bytes())


def coherent(root: Path, *, model_on: bool = False, worker: bool = False,
             oid_width: int = 40) -> tuple[dict, list]:
    canonical = ("ub-review.revision-identity.v1\nsemantics=candidate_head\n"
                 f"base={'b' * oid_width} {'c' * oid_width}\nhead={'d' * oid_width} {'e' * oid_width}\n"
                 f"reviewed={'d' * oid_width} {'e' * oid_width}\nmerge=-\n"
                 f"changed_paths={'f' * 64}\ndiff={'a' * 64}\n")
    digest = hashlib.sha256(b"ub-review.revision-identity.digest.v1\x00" + canonical.encode()).hexdigest()
    binding = {"digest": digest, "semantics": "candidate_head", "reviewed_commit": "d" * oid_width}
    if not worker:
        write_json(root, "input/revision-admission.json", {
            "schema": "ub-review.revision_admission.v1", "identity_canonical": canonical,
            "identity_digest": digest, "semantics": "candidate_head",
            "reviewed_commit_oid": "d" * oid_width, "pr_head_commit": "d" * oid_width,
            "worktree_dirty": False})
    head_command = {"side": "head", "command": "cargo test --locked --test selected", "env": {},
                    "status": "passed", "exit_code": 0, "timed_out": False,
                    "timeout_sec": 60, "duration_ms": 10,
                    "stdout": "proof/proof-a/head/stdout.txt",
                    "stderr": "proof/proof-a/head/stderr.txt", "reason": "completed"}
    commands = [head_command]
    if worker:
        commands.insert(0, {"side": "nightly-preflight", "command": "cargo +nightly --version",
                            "env": {}, "status": "passed", "exit_code": 0,
                            "timed_out": False, "timeout_sec": 60, "duration_ms": 2,
                            "stdout": "proof/proof-a/nightly-preflight/stdout.txt",
                            "stderr": "proof/proof-a/nightly-preflight/stderr.txt",
                            "reason": "completed"})
    proof = {"schema": "ub-review.proof_receipt.v1", "id": "proof-a", "kind": "focused-test" if worker else "focused-head",
             "base": "b" * oid_width, "head": "d" * oid_width, "revision": binding,
             "test_patch_mode": "head-only", "requested_by": ["model" if model_on else "impact-planner"],
             "request_ids": [] if worker else ["request-a"], "result": "passed" if worker else "head_passed", "reason": "completed",
             "commands": commands}
    proof_path = "proof_receipt.json" if worker else "review/proof_receipts.json"
    head_ref = proof_path + ("#/commands/1" if worker else "#/0/commands/0")
    write_json(root, proof_path, proof if worker else [proof])
    lease = {"schema": "ub-review.resource_lease.v1", "id": "lease-proof-a", "kind": "focused-test",
             "consumer": "proof-a", "status": "granted", "revision": binding,
             "cpu": 1, "memory_mb": 8, "disk_mb": 8, "network": False,
             "scratch": False, "timeout_sec": 60, "reason": "test"}
    write_json(root, "resource_lease.json" if worker else "review/resource_leases.json", lease if worker else [lease])
    source = "Worker" if worker else ({"ReviewerTurn": {"model_on": True}} if model_on else "Required")
    events = []

    def executed(task_id: str, task_source: object, reference: str, reservations: list,
                 required: bool, offset: int) -> None:
        for event in [
            {"Proposed": {"revision": binding, "source": task_source, "limits": {"timeout_ceiling_ms": 60000}}},
            {"ConsumerAttached": {"consumer": {"id": "gate" if required else "reviewer",
                                               "requirement": "Required" if required else "Optional",
                                               "value": "GateCritical" if required else "Advisory"}}},
            "Selected", {"Queued": {"at": offset}},
            {"Admitted": {"at": offset + 1, "reservations": reservations}},
            {"SetupStarted": {"at": offset + 2}}, {"RunStarted": {"at": offset + 3}},
            {"ProcessFinished": {"at": offset + 13, "disposition": "Succeeded"}},
            {"CleanupFinished": {"at": offset + 14}},
            {"ReceiptCreated": {"at": offset + 15, "reference": reference}},
            {"ResourcesReleased": {"at": offset + 16}},
        ]:
            events.append((task_id, event))

    head_reservations = [{"class": "Cpu", "units": 1}, {"class": "Memory", "units": 8},
                         {"class": "Disk", "units": 8}, {"class": "Test", "units": 1}]
    if worker:
        executed("proof-command-proof-a-nightly-preflight", source,
                 "proof_receipt.json#/commands/0",
                 [{"class": "Cpu", "units": 1}, {"class": "Test", "units": 1}],
                 False, 1)
        executed("proof-command-proof-a-head", source, head_ref, head_reservations,
                 False, 20)
    else:
        executed("proof-command-proof-a-head", source, head_ref, head_reservations,
                 not model_on, 1)
        lane = "model" if model_on else "intelligent-ci-policy"
        events.extend([
            ("proof-request-request-a", {"Proposed": {"revision": binding, "source": source, "limits": {"timeout_ceiling_ms": 60000}}}),
            ("proof-request-request-a", {"ConsumerAttached": {"consumer": {
                "id": lane, "requirement": "Required" if not model_on else "Optional",
                "value": "GateCritical" if not model_on else "ClaimDirected"}}}),
            ("proof-request-request-a", {"TerminallyDeclined": {"at": 30, "disposition": "Superseded", "reason": "grouped into proof-a", "existing_receipt": None}}),
        ])
        sensor_path = "sensors/check/ub-review-sensor-status.json"
        executed("sensor-check", "Sensor", sensor_path, [{"class": "Cpu", "units": 1}, {"class": "Disk", "units": 8}], True, 31)
        write_json(root, sensor_path, {"sensor": "check", "status": "ok", "required": True,
                                      "duration_ms": 10, "timeout_sec": 60, "exit_code": 0})
        write_json(root, "work_queue.json", {"schema": "ub-review.work_queue.v1", "tasks": [
            {"id": "sensor-check", "kind": "sensor", "status": "completed", "receipt_path": sensor_path,
             "lease": {"cpu": 1, "memory_mb": 0, "disk_mb": 8, "timeout_sec": 60}},
            {"id": "proof-a", "kind": "focused-head", "status": "completed", "receipt_path": proof_path}]})
        write_json(root, "review/proof_portfolio.json", {"schema": "ub-review.proof_portfolio.v1", "head": "d" * oid_width,
                   "budget_seconds": 60, "candidate_count": 1,
                   "candidate_tasks": [{"id": "proof-a", "kind": "focused-head", "required": not model_on}],
                   "decisions": [{"task_id": "proof-a", "status": "selected"}], "selected_task_ids": ["proof-a"]})
        write_json(root, "review/proof_requests.json", [{
            "schema": "ub-review.proof_request.v1", "id": "request-a", "lane": lane,
            "requested_by": [lane], "command": head_command["command"], "cost": "focused-test",
            "timeout_sec": 60, "reason": "covered", "status": "satisfied", "required": not model_on}])
        write_json(root, "review/gate_outcome.json", {"schema": "ub-review.gate_outcome.v1", "revision": binding,
                   "conclusion": "pass", "gate_result": "pass",
                   "required_proof": {"matched": int(not model_on), "passed": int(not model_on), "failed": 0, "skipped": 0}})
        write_json(root, "review/receipt_routes.json", {"schema": "ub-review.receipt_routes.v1", "revision": binding,
                   "source_artifacts": ["review/proof_receipts.json", "review/resource_leases.json"],
                   "routes": [{"schema": "ub-review.receipt_route.v1", "id": "receipt-route-proof-a",
                               "receipt_id": "proof-a", "phase": "model-request-receipt",
                               "receipt_kind": "focused-head", "result": "head_passed",
                               "requested_by": proof["requested_by"], "request_ids": ["request-a"],
                               "consumers": [*proof["requested_by"], "compiler"], "reason": "completed",
                               "lease_ids": ["lease-proof-a"]}]})
        write_json(root, "review/calibration.json", {"schema": "ub-review.calibration.v0", "counts": {"proof_requests_executed": 1}})
        write_json(root, "review/fill-ledger.json", {"schema": "ub-review.fill_ledger.v1", "entries": [{"check_id": "check", "kind": "sensor", "selected": True}]})
        span = {"started_at_offset_ms": 0, "finished_at_offset_ms": 47}
        timing = {**span, "wall_ms": 0}
        overlap = {"investigation_proof_overlap_ms": 0, "model_proof_overlap_ms": 0, "proof_overlap_ms": 0}
        stages = [("evidence", "investigation", "sensors-and-packet"),
                  ("proof", "proof", "initial-diff-broker"), ("compiler", "coordination", "final")]
        clocks = {"concurrency_model": "profiled-stream-scheduler-v0",
                  "scheduler_profile": "default-three-stream-v0",
                  "local_proof_wall_excludes_model_wait": True, "elapsed_wall_ms": 47,
                  "streams": dict.fromkeys(["coordination", "investigation", "proof"], timing),
                  "scheduler_roles": dict.fromkeys(["evidence", "model", "proof"], timing),
                  "loops": dict.fromkeys(["evidence", "model", "proof", "compiler"], timing),
                  "phases": [{**span, "loop_id": loop, "stream_id": stream, "stage": stage,
                              "status": "completed", "duration_ms": 0} for loop, stream, stage in stages]}
        run = {**clocks, **overlap, "proof_command_duration_ms_sum": 10, "model_call_duration_ms_sum": 0,
               "coordination_wall_ms": 0, "investigation_wall_ms": 0, "proof_wall_ms": 0, "evidence_wall_ms": 0,
               "model_wall_ms": 0, "local_proof_wall_ms": 0, "compiler_wall_ms": 0}
        write_json(root, "review/metrics.json", {"schema_version": 1, "run": run})
        write_json(root, "review/scheduler.json", {"schema": "ub-review.scheduler.v1", **clocks, "overlaps": overlap})
    seal(root, binding, events)
    if not worker:
        terminal_packet(root)
        delivery_packet(root, model_on)
    return binding, events


def seal(root: Path, binding: dict, events: list) -> None:
    event_bytes, snapshot_bytes = verifier._task_ledger_self_test_artifacts(events, binding)
    (root / "task_ledger_events.ndjson").write_bytes(event_bytes)
    (root / "review").mkdir(exist_ok=True)
    (root / "review/task_ledger_snapshot.json").write_bytes(snapshot_bytes)


def terminal_packet(root: Path) -> None:
    """Independent, small #1306/#1309/#1310 fixture for one receipt and one sensor."""
    def sha(path: str) -> str:
        return hashlib.sha256((root / path).read_bytes()).hexdigest()

    sensor_path = "sensors/check/ub-review-sensor-status.json"
    receipt_path = "review/proof_receipts.json"
    proof = read_json(root, receipt_path)[0]
    revision = proof["revision"]
    snapshot = read_json(root, "review/task_ledger_snapshot.json")
    sensor = read_json(root, sensor_path)
    sensor.update(reason="completed", timed_out=False)
    write_json(root, "plan.json", {"base": "HEAD~1", "head": "HEAD",
                                  "sensors": [{"id": "check", "run": True, "required": True,
                                               "timeout_sec": 60, "artifact_budget_mb": 8}]})
    write_json(root, sensor_path, sensor)
    request = read_json(root, "review/proof_requests.json")[0]
    required = request["required"]
    status = proof["result"]
    command = proof["commands"][0]
    out, err = (root / command[key] for key in ("stdout", "stderr"))
    out.parent.mkdir(parents=True, exist_ok=True)
    passed = command["status"] == "passed"
    result = "ok" if passed else "FAILED"
    out.write_text(f"running 1 test\ntest selected ... {result}\n"
                   f"test result: {result}. {int(passed)} passed; {int(not passed)} failed; "
                   "0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n")
    err.write_text("Running tests/selected.rs (target/debug/deps/selected-1)\n")
    tasks = [
        {"id": "sensor-check", "kind": "sensor", "source": "tool-registry",
         "schema": "ub-review.work_queue_task.v1", "status": "planned",
         "receipt_path": sensor_path, "task_path": "resolved-tools.json",
         "lease": {"cpu": 1, "memory_mb": 0, "disk_mb": 8, "timeout_sec": 60}},
        {"id": "proof-a", "kind": "focused-test", "source": "proof-planner",
         "schema": "ub-review.work_queue_task.v1", "status": "planned",
         "priority": "high", "lease": {"cpu": 1, "memory_mb": 8, "disk_mb": 8, "timeout_sec": 60},
         "receipt_path": receipt_path, "task_path": "proof_tasks.ndjson"}]
    for task in tasks:
        task.update(packet_policy="include-if-ready", deadline_sec=60, consumers=["compiler"],
                    gate_policy="review-context", initial_packet_status="ready_for_initial_packet")
    tasks[0].update(consumers=["gate"], gate_policy="gate-required")
    tasks[0]["lease"]["network"] = False
    write_json(root, "work_queue_plan.json", {"schema": "ub-review.work_queue.v1", "tasks": tasks})
    (root / "work_events_plan.ndjson").write_bytes(b"".join(
        subject.canonical({"schema": "ub-review.work_event.v1", "kind": "task_planned",
                           "task_id": task["id"], "task_kind": task["kind"],
                           **{k: task[k] for k in ("source", "packet_policy", "deadline_sec", "consumers",
                                                   "gate_policy", "status", "initial_packet_status", "receipt_path")}})
        for task in tasks))
    request.update(status={"head_passed": "satisfied", "head_failed": "failed",
                           "skipped_profile": "deferred", "test_execution_unproven": "executed"}[status])
    write_json(root, "review/proof_requests.json", [request])
    leases_path = "review/resource_leases.json"
    routes = read_json(root, "review/receipt_routes.json")
    route = routes["routes"][0]
    route.update(status="missing-evidence" if status in ("skipped_profile", "test_execution_unproven") else "tool-confirmed",
                 source_artifacts=[receipt_path, receipt_path + "#proof-a", leases_path,
                                   *(leases_path + "#" + lease["id"] for lease in read_json(root, leases_path))])
    write_json(root, "review/receipt_routes.json", routes)
    if (root / "review/review.json").exists():
        review = read_json(root, "review/review.json")
        for field in ("proof_requests", "proof_receipts", "resource_leases"):
            review[field] = read_json(root, f"review/{field}.json")
        write_json(root, "review/review.json", review)
    for name in ["proof_requests", "proof_receipts", "resource_leases", "receipt_routes"]:
        data = read_json(root, f"review/{name}.json")
        rows = data["routes"] if name == "receipt_routes" else data
        (root / f"{name}.ndjson").write_bytes(b"".join(subject.canonical(row) for row in rows))
    catalog = {k: tasks[1][k] for k in ("id", "kind", "source", "priority", "packet_policy", "deadline_sec",
                                        "consumers", "gate_policy", "lease", "status")}
    catalog.update(schema="ub-review.proof_task.v1", request_ids=["request-a"])
    write_json(root, "proof_tasks.ndjson", catalog)
    projected = [
        {**{k: row[k] for k in ["id", "kind", "source", "receipt_path", "task_path"]},
         "plan_status": "planned", "plan_task": row, "status": status if i else "ok",
         "reason": f"proof-a={status} join=request_and_task_identity" if i else "completed",
         "request_ids": ["request-a"] if i else [], "receipt_ids": ["proof-a"] if i else []}
        for i, row in reversed(list(enumerate(tasks)))]
    write_json(root, "work_queue_terminal.json", {
        "schema": "ub-review.work_queue_terminal.v1", "source_plan": "work_queue_plan.json",
        "source_plan_sha256": sha("work_queue_plan.json"),
        "source_receipts": [receipt_path, sensor_path], "tasks": projected})
    (root / "work_events_terminal.ndjson").write_bytes(b"".join(
        subject.canonical({"schema": "ub-review.work_event_terminal.v1",
                           "kind": "task_terminal_projected", "task_id": row["id"], "task_kind": row["kind"],
                           **{k: row[k] for k in ["source", "status", "reason", "request_ids", "receipt_ids"]}})
        for row in projected))
    plan = "review/proof_portfolio_plan.json"
    portfolio = "review/proof_portfolio_terminal.json"
    candidate = {"id": "proof-a", "kind": proof["kind"], "required": required,
                 "request_ids": ["request-a"], "estimated_cost_sec": 60}
    decision = {"task_id": "proof-a", "kind": proof["kind"], "status": "answered_by_existing_receipt",
                "reason": "task already has terminal receipt(s): proof-a",
                "required": required, "request_ids": ["request-a"], "estimated_cost_sec": 60,
                "receipt_ids": ["proof-a"]}
    gate = read_json(root, "review/gate_outcome.json")
    unmet = {k: decision[k] for k in ("task_id", "kind", "status", "reason", "request_ids", "receipt_ids")}
    unmet["receipts_present"] = False
    gate["planner_required_proofs"] = {
        "denominator": "required planner proof portfolio tasks",
        "gate_required_requests": gate["required_proof"]["matched"], "total": int(required),
        "proven": 0, "unproven": int(required), "unproven_tasks": [unmet] if required else []}
    if required:
        reasons = gate.setdefault("not_proven_reasons", [])
        if not any(reason.startswith("required-planner-proof:") for reason in reasons):
            reasons.append("required-planner-proof: 1 of 1 comparisons unproven")
        if gate.get("gate_result") == "pass":
            gate.update(analysis_result="not_proven", gate_result="not_proven")
    write_json(root, "review/gate_outcome.json", gate)
    write_json(root, plan, {"schema": "ub-review.proof_portfolio_plan.v1", "revision": revision,
                            "rounds": [{"phase": "seeded-required", "candidates": [candidate],
                                        "decisions": [decision], "produced_receipt_ids": ["proof-a"]}],
                            "planner_request_ids": {"proof-a": ["request-a"]}})
    write_json(root, portfolio, {
        "schema": "ub-review.proof_portfolio_terminal.v1", "revision": revision,
        "source_plan": plan, "source_plan_sha256": sha(plan),
        "source_receipts": receipt_path, "source_receipts_sha256": sha(receipt_path),
        "candidates": [{"id": "proof-a", "kind": proof["kind"], "rounds": [0],
                        "request_ids": ["request-a"], "shared_evidence_ids": [],
                        "receipt_state": "receipt_recorded"}],
        "receipts": [{"id": "proof-a", "kind": proof["kind"], "source_index": 0,
                      "request_ids": ["request-a"], "round": 0, "candidate_id": "proof-a", "result": status}],
        "missing_receipt_ids": []})
    entries = []
    for task in snapshot["tasks"]:
        reference = (task["receipt"] or {}).get("Created", {}).get("reference")
        observed = None
        if reference:
            source = sensor if reference == sensor_path else proof["commands"][0]
            observed = {"path": reference, **{k: source[k] for k in
                        ["status", "reason", "duration_ms", "timed_out", "exit_code"]}}
            if reference != sensor_path:
                observed["proof"] = {"receipt_id": "proof-a", "kind": proof["kind"],
                                     "side": "head", "result": status}
        entries.append({"task_id": task["id"], "revision_digest": revision["digest"], "source": task["source"],
                        "authority": {"GateCritical": "Required", "ClaimDirected": "Detective",
                                      "Advisory": "Advisory"}[task["consumers"][0]["value"]],
                        "state": task["state"], "process_started": task["timing"]["process_started_at"] is not None,
                        "process_ms": task["timing"]["process_ms"], "terminal_reason": task["terminal_reason"],
                        "existing_receipt": task["existing_receipt"], "receipt_reference": reference,
                        "observation": observed})
    paths = [sensor_path, receipt_path, plan, portfolio, "review/task_ledger_snapshot.json", "task_ledger_events.ndjson"]
    write_json(root, "review/execution_accounting.json", {
        "schema": "ub-review.execution_accounting.v1", "revision": revision,
        "scope": "sensor_attempts_and_proof_commands_v1", "authority": "shadow-only",
        "source_sha256": {k: sha(k) for k in paths},
        "physical_executions": sum(row["process_started"] for row in entries), "tasks": entries})


def delivery_packet(root: Path, model_on: bool) -> None:
    terminal = {"schema": "ub-review.terminal_state.v1", "status": "artifact-only", "reviewer_value_present": False,
                "review_payload_status": "skipped_empty_smoke", "model_mode": "auto" if model_on else "off",
                "model_lanes": 0, "usable_model_lanes": 0, "proof_receipts": 1, "inline_comments": 0,
                "summary_only_findings": 0, "substantive_summary_only_findings": 0}
    write_json(root, "review/terminal_state.json", terminal)
    run = {"posting": "artifact-only", "model_mode": terminal["model_mode"], "run_pass": "opened"}
    embedded = {k: read_json(root, f"review/{k}.json")
                for k in ("proof_receipts", "proof_requests", "resource_leases")}
    write_json(root, "review/review.json", {**run, **embedded, "terminal_state": terminal,
                                          "model_lanes": [], "missing_or_failed_sensor_evidence": []})
    for tools in ["tool-gate-outcomes.json", "review/tool-gate-outcomes.json"]:
        write_json(root, tools, {"schema": "ub-review.tool_gate_outcomes.v1", "outcomes": []})
    metrics = read_json(root, "review/metrics.json")
    metrics.update(**run, terminal_state=terminal["status"], post_status="not_attempted_by_run", proof_receipts=1,
                   base="HEAD~1", head="HEAD", review_payload_status=terminal["review_payload_status"],
                   models={"model_lanes": 0, "model_lane_status_counts": {},
                           "provider_preflight_calls_attempted": 0, "model_lane_calls_attempted": 0},
                   follow_up_results={"calls_attempted": 0}, missing_or_failed_model_evidence=0,
                   sensors={"total": 1, "planned": 1, "skipped_by_plan": 0, "status_counts": {"ok": 1}},
                   missing_or_failed_sensor_evidence=0)
    write_json(root, "review/metrics.json", metrics)
    write_json(root, "review/github-review-skip.json",
               {"schema_version": 1, "status": "skipped", "terminal_state": terminal["status"],
                "reason": "No public review requested", "missing_or_failed_sensor_evidence": 0,
                "missing_or_failed_model_evidence": 0,
                "run_pass": "opened", "model_mode": terminal["model_mode"], "inline_comments": 0,
                "summary_only_findings": 0, "review_payload_status": terminal["review_payload_status"],
                "github_review_json": None})
    gate = read_json(root, "review/gate_outcome.json")
    gate.setdefault("analysis_result", "clean")
    gate.setdefault("not_proven_reasons", [])
    gate.update(reasons=[], tool_gates={"evaluated": 0, "passed": 0, "failed": 0},
                evidence_gaps_blocking=0, evidence_gaps_advisory=0,
                terminal_status=terminal["status"], publication_result="not_needed", model_coverage={
                    "disposition": "unscheduled" if model_on else "disabled", "lanes_total": 0, "lanes_usable": 0,
                    "budget_exhausted_lanes": 0, "budget_exhausted": False},
                sensor_coverage={"required_total": 1, "required_completed": 1, "optional_total": 0,
                                 "optional_completed": 0, "failed": 0, "timed_out": 0, "skipped": 0})
    write_json(root, "review/gate_outcome.json", gate)


class ShadowSources(unittest.TestCase):
    def test_diff_stream_replays_non_ascii_and_split_token_within_the_total_budget(self):
        files = ["src/lib.rs"]
        # Split a token and a UTF-8 code point at different chunk boundaries.
        text = "x" * 5 + 'UNSAFE' + "x" * 2 + "⛳" + '"\\\n'
        raw = text.encode()
        identity = hashlib.sha256(b"ub-review.revision-identity.diff.v1\0" + raw).hexdigest()
        flags, category, _ = subject.diff_scope(files, True)
        self.assertEqual(category, "source-ub")
        context = {"base": "origin/main", "head": "HEAD", "changed_files": files, "patch": text,
                   "flags": flags, "diff_class": category}
        data = json.dumps(context, ensure_ascii=False, indent=2).encode()
        with tempfile.TemporaryDirectory() as directory, patch.object(subject, "MAX_FILE_BYTES", 7):
            root = Path(directory)
            (root / "input").mkdir()
            (root / "input/diff.patch").write_bytes(raw)
            path = root / "input/diff-context.json"
            path.write_bytes(data)

            def replay():
                reader = object.__new__(subject.Finalization)
                reader.packet = subject.Packet(root)
                reader.plan = {"base": "origin/main", "head": "HEAD"}
                reader.run_sources = {}
                result = reader.diff_identity(files, identity)
                self.assertEqual(reader.packet.total, len(raw) + len(data))
                self.assertEqual(reader.run_sources["input/diff-context.json"], hashlib.sha256(data).hexdigest())
                return result

            self.assertEqual(replay()[1], category)
            with self.assertRaises(subject.PacketError):
                subject.Packet(root).read("input/diff-context.json", True)
            with patch.object(subject, "MAX_INPUT_BYTES", len(raw) + len(data) - 1):
                with self.assertRaisesRegex(subject.FinalizationError, "diff_input_budget"):
                    replay()
            path.write_bytes(data.replace(b"source-ub", b"source-general"))
            with self.assertRaisesRegex(subject.FinalizationError, "stale_diff_context"):
                replay()
            (root / "input/diff.patch").write_bytes(raw + b"x")
            with self.assertRaisesRegex(subject.FinalizationError, "stale_diff_inputs"):
                replay()

    def test_focused_commands_match_broker_quoting_and_reject_non_execution(self):
        cases = (
            ("cargo test --locked --test=smoke -- --exact", True, "cargo test --locked '--test=smoke' -- --exact"),
            ("cargo check --locked --package=a", False, "cargo check --locked '--package=a'"),
            ("cargo xtask policy-check", False, "cargo xtask policy-check"),
            ("cargo test --locked --lib", True, None),
            ("cargo test --test api -- --exact", True, None),
            ("cargo test --locked --test smoke -- --list", True, None),
            ("cargo check --locked --help", False, None),
            ("cargo xtask policy-check --fix", False, None),
            ("cargo run --locked -p other -- check-pr", False, None),
        )
        for command, test, display in cases:
            with self.subTest(command=command):
                self.assertEqual(subject.focused_display(command.split(), test), display)

    def test_compiler_failure_requires_a_primary_span_in_the_error_block(self):
        arrow = b" --> src/lib.rs:1:3\n  |\n"
        error = b"error[E0308]: mismatched types\n"
        warning = b"warning: function is never used\n" + arrow
        valid = warning + error + arrow
        for tool in ("cargo-check", "cargo-clippy", "cargo-doc"):
            self.assertTrue(subject.violation_witness(tool, b"", valid, 101))
            self.assertTrue(subject.violation_witness(tool, b"", b"error: unused import\n" + arrow, 101))
            self.assertFalse(subject.violation_witness(tool, b"", valid, 2))
            for other in (warning + b"error: failed to run custom build command\n",
                          warning + b"error: failed to write, no space left on device\n",
                          error + warning, error + arrow.replace(b":1:3", b":0:3"),
                          error + arrow.replace(b"  |", b"  note")):
                self.assertFalse(subject.violation_witness(tool, b"", other, 101))

    def test_only_a_marked_workspace_sensor_disambiguates_repeated_unit_labels(self):
        argv = "cargo test --workspace --all-targets --locked".split()
        run = (b"running 1 test\ntest shared ... ok\ntest result: ok. 1 passed; 0 failed; "
               b"0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n")
        err = (b"    Running unittests src/main.rs (target/debug/deps/alpha-0123456789abcdef)\n"
               b"    Running unittests src/main.rs (target/debug/deps/beta-123456789abcdef0)\n")

        def marked(output, diagnostics, command=argv):
            return verifier.cargo_cases_in_streams(output, diagnostics, command, True, workspace_sensor=True)

        self.assertEqual(len(marked(run * 2, err)), 2)
        self.assertEqual(len(marked(run * 2, err.replace(b"/", b"\\").replace(b")\n", b".exe)\r\n"))), 2)
        self.assertFalse(verifier.cargo_cases_in_streams(run * 2, err, argv, True))
        self.assertFalse(marked(run * 2, err, argv[:2]))
        for old, new in [(b"alpha-", b"beta-"), (b"beta-", b"not.valid-"),
                         (b"unittests src/main.rs", b"tests/same.rs"),
                         (b"0123456789abcdef", b"bad"), (b"target/", b"target/../"),
                         (b"debug/deps", b"release/deps"), (b")\n", b"\n")]:
            with self.subTest(value=new):
                self.assertFalse(marked(run * 2, err.replace(old, new)))
        self.assertFalse(marked(run * 2, err.replace(b"target/", b"other/", 1)))
        self.assertFalse(marked(run * 2, err + b" Doc-tests extra\n"))
        for prefix in [b"running test\n", b"running tests\n"]:
            with self.subTest(prefix=prefix):
                self.assertEqual(marked(prefix + run * 2, err), marked(run * 2, err))
        for prefix in [b"running  test\n", b"running  tests\n",
                       b"running nested tests\n", b"running 184467440737095516160 tests\n"]:
            with self.subTest(prefix=prefix):
                self.assertFalse(marked(prefix + run * 2, err))
        for bad in [run, run * 3, b"running 1 test\n" + run * 2, (run * 2).replace(b"1 passed", b"0 passed")]:
            self.assertFalse(marked(bad, err))

    def test_zero_exit_no_target_does_not_buy_build_credit(self):
        warm = b"    Finished `dev` profile [unoptimized] target(s) in 0.00s\n"
        self.assertTrue(subject.cargo_built(warm))
        self.assertFalse(subject.cargo_built(b""))
        self.assertFalse(subject.cargo_built(b"warning: target filter `bins` specified, but no targets matched\n" + warm))

    def test_only_explicit_terminal_expiry_is_a_policy_violation(self):
        begin = b"     Running `target/debug/xtask policy-check`\n"
        error = b"error: /repo/policy/allow.toml exception `sample` `expires` (2026-12-22) is before the evaluation date\n"
        self.assertTrue(subject.expired_exception(begin + error))
        for other in (error, begin + error.replace(b"error:", b"warning:"), begin + error.replace(b"12-22", b"02-31"),
                      begin + error + b"error: missing compiler\n", begin + b"error: cache unavailable"):
            self.assertFalse(subject.expired_exception(other))

    def test_threshold_requires_complete_pass_but_accepts_already_breached_lower_bound(self):
        raw = {"schema_version": "0.6", "counts": {"unsuppressed_exposure_gaps": 1}, "preview_skipped": ["python"]}
        self.assertEqual(subject.threshold_count(raw), (1, False))
        self.assertEqual(subject.threshold_count({**raw, "preview_skipped": []}), (1, True))
        self.assertIsNone(subject.threshold_count({**raw, "new_unsuppressed": 0}))
        self.assertIsNone(subject.threshold_count({**raw, "schema_version": "0.8"}))
        self.assertIsNone(subject.threshold_count({"new_unsuppressed": False}))
        self.assertEqual(subject.threshold_count({"new_unsuppressed": 0}), (0, True))

    def test_model_summaries_and_guardrail_notes_are_never_findings(self):
        row = {"severity": "medium", "confidence": "high", "evidence": "src/lib.rs:2", "reason": "return value changed"}
        self.assertTrue(verifier.substantive_summary_finding(row))
        self.assertFalse(verifier.substantive_summary_finding({**row, "evidence": "Lane model summary"}))
        for reason in ("lane is clean", "inline guard rejected line", "emission blocked by line_valid=false",
                       "supply-chain tightening with no new scope"):
            self.assertFalse(verifier.substantive_summary_finding({**row, "reason": reason}))
        self.assertFalse(verifier.substantive_summary_finding({**row, "severity": "low", "confidence": "low"}))


class Projections(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.binding, self.events = coherent(self.root)

    def report(self):
        return subject.reconcile(self.root)

    def codes(self):
        return {x["code"] for x in self.report()["issues"]}

    def change(self, name, mutate):
        value = read_json(self.root, name)
        mutate(value)
        write_json(self.root, name, value)

    def test_coherent_model_off_on_and_worker(self):
        for model_on, worker in [(False, False), (True, False), (False, True)]:
            with self.subTest(model_on=model_on, worker=worker), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                coherent(root, model_on=model_on, worker=worker)
                report = subject.reconcile(root, kind="worker" if worker else "review")
                self.assertEqual(report["status"], "coherent", report["issues"])
                self.assertEqual(report["counts"]["executed_proof_command_tasks"],
                                 2 if worker else 1)
                self.assertEqual(report["authority"], "shadow-only")

    def test_sensor_plan_limits_must_match_both_queue_and_ledger(self):
        original = read_json(self.root, "plan.json")
        for field, value in (("timeout_sec", 1), ("timeout_sec", False), ("artifact_budget_mb", 800)):
            with self.subTest(field=field, value=value):
                plan = copy.deepcopy(original)
                plan["sensors"][0][field] = value
                write_json(self.root, "plan.json", plan)
                self.assertIn("sensor_limit_mismatch", self.codes())
                if field == "timeout_sec":
                    self.assertIn("sensor_ledger_limit_mismatch", self.codes())

    def test_planner_fields_must_match_the_immutable_queue(self):
        name = "proof_tasks.ndjson"
        original = read_json(self.root, name)
        for key, value in (("status", "deferred_by_budget"), ("gate_policy", "trust-affecting"),
                           ("priority", "low"), ("deadline_sec", True), ("consumers", ["opposition"]),
                           ("lease", dict(original["lease"], cpu=400)), ("lease", dict(original["lease"], cpu=True))):
            with self.subTest(key=key, value=value):
                write_json(self.root, name, {**original, key: value})
                self.assertIn("planner_task_mismatch", self.codes())

    def test_route_copies_cannot_overrule_their_sources(self):
        name = "review/receipt_routes.json"
        original = read_json(self.root, name)
        for key, value in (("status", "missing-evidence"), ("request_ids", ["other"]), ("phase", "other"),
                           ("consumers", ["wrong"]), ("source_artifacts", []), ("reason", "invented")):
            with self.subTest(key=key):
                doc = copy.deepcopy(original)
                doc["routes"][0][key] = value
                write_json(self.root, name, doc)
                (self.root / "receipt_routes.ndjson").write_bytes(subject.canonical(doc["routes"][0]))
                self.assertEqual(self.codes(), {"route_projection_mismatch"})

    def test_request_copies_cannot_overrule_the_ledger_or_receipt(self):
        name = "review/proof_requests.json"
        request = read_json(self.root, name)[0]
        for code, fields in (
                ("request_terminal_mismatch", {"status": "failed"}),
                ("request_terminal_mismatch", {"status": "deduplicated"}),
                ("request_consumer_mismatch", {"requested_by": [request["lane"], "unexpected"]}),
                ("request_consumer_mismatch", {"required": False}),
                ("request_limits_mismatch", {"timeout_sec": 42}),
                ("invalid_source_request_fields", {"timeout_sec": True}),
                ("request_disposition_mismatch", {"status": "unsupported"}),
                ("declined_request_has_receipt", {"status": "invalid"}),
                ("source_request_inventory_mismatch", {"id": "replacement"})):
            with self.subTest(fields=fields):
                altered = dict(request, **fields)
                write_json(self.root, name, [altered])
                (self.root / "proof_requests.ndjson").write_bytes(subject.canonical(altered))
                self.change("review/review.json", lambda row: row.update(proof_requests=[altered]))
                self.assertIn(code, self.codes())

    def test_request_terminalization_preserves_deduplication_and_deferred_proof(self):
        self.assertEqual(subject.request_status("a", []), "deferred")
        for result, status in (("discriminating", "satisfied"), ("head_passed", "satisfied"),
                               ("base_patch_failed", "failed"), ("timed_out", "failed"),
                               ("skipped_profile", "deferred"), ("skipped_budget", "deferred"),
                               ("test_execution_unproven", "executed"), ("non_discriminating", "executed")):
            with self.subTest(result=result):
                receipts = [{"result": result, "request_ids": ["a", "b"]}]
                self.assertEqual(subject.request_status("a", receipts), status)
                self.assertEqual(subject.request_status("b", receipts), "deduplicated")

    def test_consistent_scheduler_copies_can_still_disagree_with_source_clocks(self):
        metrics = read_json(self.root, "review/metrics.json")
        scheduler = read_json(self.root, "review/scheduler.json")
        for key in ("compiler_wall_ms", "proof_overlap_ms", "model", "proof"):
            with self.subTest(key=key):
                doc, other = copy.deepcopy(metrics), copy.deepcopy(scheduler)
                run = doc["run"]
                if key == "compiler_wall_ms":
                    run[key] = 15
                elif key == "proof_overlap_ms":
                    run[key] = other["overlaps"][key] = 1
                else:
                    field = "loops" if key == "model" else "streams"
                    for value in [run, other]:
                        value[field][key]["started_at_offset_ms"] = 3
                write_json(self.root, "review/metrics.json", doc)
                write_json(self.root, "review/scheduler.json", other)
                self.assertEqual(self.codes(), {"inconsistent_run_clocks"})

    def test_required_clock_projections_and_scalar_types(self):
        for name, code, mutate in [
                ("scheduler", "scheduler_metric_mismatch", lambda s: s["loops"]["model"].update(wall_ms=False)),
                ("scheduler", "scheduler_metric_mismatch", lambda s: s["overlaps"].update(proof_overlap_ms=123)),
                ("scheduler", "scheduler_metric_mismatch", lambda s: s.pop("loops")),
                ("scheduler", "scheduler_missing_phase", lambda s: s["phases"].pop()),
                ("metrics", "invalid_metric_duration", lambda m: m["run"].update(proof_command_duration_ms_sum=None)),
                ("metrics", "invalid_run_timing", lambda m: m["run"]["loops"]["model"].update(wall_ms=False)),
                ("metrics", "invalid_run_timing", lambda m: m["run"]["loops"]["compiler"].update(finished_at_offset_ms=-1))]:
            with self.subTest(name=name, code=code):
                path = f"review/{name}.json"
                before = (self.root / path).read_bytes()
                self.change(path, mutate)
                self.assertIn(code, self.codes())
                (self.root / path).write_bytes(before)

    def test_current_terminal_surfaces_are_mandatory(self):
        for path in ["work_queue_plan.json", "work_queue_terminal.json", "work_events_terminal.ndjson",
                     "review/proof_portfolio_plan.json", "review/proof_portfolio_terminal.json",
                     "review/execution_accounting.json", "review/terminal_state.json",
                     "review/review.json", "review/github-review-skip.json", "review/scheduler.json"]:
            with self.subTest(path=path):
                target = self.root / path
                original = target.read_bytes()
                target.unlink()
                try:
                    self.assertNotEqual(self.report()["status"], "coherent")
                finally:
                    target.write_bytes(original)

    def test_cargo_execution_requires_retained_case_streams(self):
        stream = self.root / "proof/proof-a/head/stdout.txt"
        for data in [b"", b"running 0 tests\n", b"error[E0061]: compilation failed\n"]:
            with self.subTest(data=data):
                stream.write_bytes(data)
                self.assertIn("invalid_proof_execution_evidence", self.codes())
                self.assertIn("pass_without_required_receipt", self.codes())
        stream.unlink()
        self.assertIn("missing_projection", self.codes())
        stream.symlink_to(self.root / "plan.json")
        result = self.report()
        self.assertTrue(result["input_unavailable"])
        self.assertIn("invalid_proof_execution_evidence", {row["code"] for row in result["issues"]})

    def test_current_proof_cannot_be_relabelled_as_missing_or_different_head(self):
        self.change("review/proof_receipts.json", lambda rows: rows[0].update(head="7" * 40))
        terminal_packet(self.root)
        self.assertIn("proof_head_mismatch", self.codes())
        self.change("review/proof_receipts.json", lambda rows: rows[0].update(
            head=self.binding["reviewed_commit"], result="test_execution_unproven"))
        terminal_packet(self.root)
        self.assertIn("invalid_proof_execution_evidence", self.codes())


    def test_invalid_scalar_types_retain_independent_queue_diagnostics(self):
        self.change("work_queue_terminal.json", lambda row: row["tasks"][1].update(status="planned"))
        for path, field in [("review/github-review-skip.json", "review_payload_status"),
                            ("review/proof_receipts.json", "result"),
                            ("sensors/check/ub-review-sensor-status.json", "status")]:
            with self.subTest(path=path):
                before = (self.root / path).read_bytes()
                try:
                    self.change(path, lambda row: (row[0] if isinstance(row, list) else row).update({field: []}))
                    report = self.report()
                    self.assertEqual(report["status"], "contradictory")
                    self.assertIn("successful_sensor_left_planned", {i["code"] for i in report["issues"]})
                finally:
                    (self.root / path).write_bytes(before)

    def test_current_gate_needs_clean_matching_inputs(self):
        for path, code, mutate in [
            ("input/revision-admission.json", "unverified_worktree", lambda d: d.update(worktree_dirty=True)),
            ("review/metrics.json", "revision_label_mismatch", lambda d: d.update(head="bad")),
            ("review/metrics.json", "disabled_model_execution", lambda d: d["models"].update(model_lane_calls_attempted=1)),
            ("review/review.json", "embedded_review_mismatch", lambda d: d["proof_receipts"][0].update(result="head_failed")),
            ("review/gate_outcome.json", "planner_required_evidence_mismatch",
             lambda d: d["planner_required_proofs"].update(proven=1)),
            ("review/gate_outcome.json", "tool_gate_projection_mismatch", lambda d: d["tool_gates"].update(evaluated=1)),
            ("review/gate_outcome.json", "gate_inputs_unavailable", lambda d: d.update(reasons=[{}])),
            ("review/metrics.json", "sensor_metric_mismatch", lambda d: d["sensors"].update(planned=False))]:
            with self.subTest(path=path, code=code):
                before = (self.root / path).read_bytes()
                try:
                    self.change(path, mutate)
                    self.assertIn(code, self.codes())
                finally:
                    (self.root / path).write_bytes(before)


    def test_terminal_one_field_mutations_are_rejected(self):
        for path, mutate in [
                ("work_queue_terminal.json", lambda doc: doc["tasks"][0].update(status="planned")),
                ("work_queue_plan.json", lambda doc: doc["tasks"][0].update(id="other")),
                ("review/proof_portfolio_plan.json", lambda doc: doc["rounds"][0]["candidates"][0].update(required=False)),
                ("review/proof_portfolio_terminal.json", lambda doc: doc["receipts"][0].update(source_index=1)),
                ("review/proof_portfolio_terminal.json", lambda doc: doc["receipts"][0].update(round=False)),
                ("review/execution_accounting.json", lambda doc: doc.update(physical_executions=1)),
                ("review/execution_accounting.json", lambda doc: doc["tasks"][0].update(authority="Diagnostic")),
                ("review/execution_accounting.json", lambda doc: doc["tasks"][0]["observation"].update(duration_ms=11)),
                ("review/execution_accounting.json", lambda doc: doc["tasks"].append(doc["tasks"][0])),
                ("review/execution_accounting.json", lambda doc: doc["revision"].update(digest="1"*64)),
                ("review/metrics.json", lambda doc: doc.update(post_status="posted")),
                ("review/review.json", lambda doc: doc.update(posting="post")),
                ("review/gate_outcome.json", lambda doc: doc.update(publication_result="posted")),
                ("review/github-review-skip.json", lambda doc: doc.update(status="posted")),
                ("review/terminal_state.json", lambda doc: doc.update(proof_receipts=0))]:
            with self.subTest(path=path):
                target = self.root / path
                before = target.read_bytes()
                self.change(path, mutate)
                try:
                    self.assertNotEqual(self.report()["status"], "coherent")
                finally:
                    target.write_bytes(before)


    def test_deterministic_and_read_only(self):
        before = {str(p.relative_to(self.root)): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        self.assertEqual(subject.canonical(self.report()), subject.canonical(self.report()))
        after = {str(p.relative_to(self.root)): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        self.assertEqual(before, after)
        for source in self.report()["source_artifacts"]:
            data = (self.root / source["path"]).read_bytes()
            self.assertEqual(source["bytes"], len(data))
            self.assertEqual(source["sha256"], hashlib.sha256(data).hexdigest())

    def test_portfolio_head_must_bind_to_admitted_commit(self):
        path = "review/proof_portfolio_terminal.json"
        for head in ["a" * 40, None, "HEAD", "d" * 39, 7]:
            with self.subTest(head=head):
                self.change(path, lambda row: row["revision"].update(reviewed_commit=head))
                result = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"),
                                         str(self.root)], capture_output=True, timeout=10)
                self.assertIn(result.returncode, [1, 2], result.stderr)
                report = json.loads(result.stdout)
                self.assertEqual(report["status"], "contradictory")
                self.assertIn("portfolio_revision_mismatch", {row["code"] for row in report["issues"]})
        self.change(path, lambda row: row.update(revision=self.binding))
        self.assertEqual(self.report()["status"], "coherent")

    def test_symbolic_compatibility_plane_does_not_mask_other_issues(self):
        self.change("review/proof_portfolio.json", lambda row: row.update(head="HEAD"))
        self.change("work_queue.json", lambda row: row["tasks"][0].update(status="planned"))
        (self.root / "review/fill-ledger.json").unlink()
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertIn("portfolio_revision_unavailable", {row["code"] for row in report["observations"]})
        self.change("work_queue_terminal.json", lambda row: row["tasks"][1].update(status="planned"))
        self.assertIn("successful_sensor_left_planned", self.codes())

    def test_sha256_portfolio_preserves_admitted_identity(self):
        coherent(self.root, oid_width=64)
        self.assertEqual(self.report()["status"], "coherent")
        self.change("review/proof_portfolio_terminal.json", lambda row: row["revision"].update(reviewed_commit="a" * 64))
        report = self.report()
        self.assertEqual(report["status"], "contradictory")
        self.assertFalse(report["input_unavailable"])
        self.assertIn("portfolio_revision_mismatch", {row["code"] for row in report["issues"]})

    def test_current_missing_planes_never_pass(self):
        for name in ["input/revision-admission.json", "task_ledger_events.ndjson", "review/task_ledger_snapshot.json",
                     "work_queue_terminal.json", "review/proof_portfolio_terminal.json", "review/proof_receipts.json",
                     "review/resource_leases.json", "review/gate_outcome.json", "review/proof_requests.json",
                     "review/receipt_routes.json"]:
            with self.subTest(name=name):
                path = self.root / name
                old = path.read_bytes()
                path.unlink()
                self.assertNotEqual(self.report()["status"], "coherent")
                path.write_bytes(old)

    def test_planned_sensor_and_missing_impact(self):
        self.change("work_queue_terminal.json", lambda x: x["tasks"][1].update(status="planned"))
        self.assertIn("successful_sensor_left_planned", self.codes())
        self.change("work_queue_terminal.json", lambda x: x["tasks"].pop(0))
        self.change("review/proof_portfolio_plan.json", lambda x: x.update(rounds=[]))
        self.assertIn("executed_impact_receipt_missing_from_queue_and_portfolio", self.codes())

    def test_receipt_without_task(self):
        seal(self.root, self.binding, [(t, e) for t, e in self.events if t != "proof-command-proof-a-head"])
        self.assertIn("receipt_without_task", self.codes())

    def test_missing_release_rejected_by_canonical_replay(self):
        seal(self.root, self.binding, [(t, e) for t, e in self.events if not (t == "proof-command-proof-a-head" and isinstance(e, dict) and "ResourcesReleased" in e)])
        self.assertIn("unreleased_resources", self.codes())

    def test_forged_snapshot_rejected(self):
        self.change("review/task_ledger_snapshot.json", lambda x: x["tasks"][0].update(resources_released=False))
        self.assertIn("forged_snapshot", self.codes())

    def test_digest_corruption_and_reordering(self):
        path = self.root / "task_ledger_events.ndjson"
        original = path.read_bytes()
        lines = original.splitlines(keepends=True)
        path.write_bytes(b"".join([lines[1], lines[0], *lines[2:]]))
        self.assertIn("event_order", self.codes())
        record = json.loads(lines[0])
        record["digest"] = "0" * 64
        path.write_bytes(verifier._task_ledger_json(record) + b"\n" + b"".join(lines[1:]))
        self.assertIn("source_digest_mismatch", self.codes())

    def test_wrong_revision_and_side_and_terminal(self):
        self.change("review/proof_receipts.json", lambda x: x[0]["revision"].update(reviewed_commit="c" * 40))
        self.assertIn("revision_mismatch", self.codes())
        self.change("review/proof_receipts.json", lambda x: x[0]["commands"][0].update(side="base-plus-tests", status="failed"))
        self.assertIn("receipt_task_identity_mismatch", self.codes())
        self.assertIn("conflicting_terminal", self.codes())

    def test_duplicate_and_wrong_lease(self):
        self.change("review/resource_leases.json", lambda x: x.append(copy.deepcopy(x[0])))
        self.assertIn("duplicate_identity", self.codes())
        self.assertIn("ambiguous_command_lease", self.codes())
        self.change("review/resource_leases.json", lambda x: x.pop())
        self.change("review/resource_leases.json", lambda x: x[0].update(cpu=9))
        self.assertIn("lease_reservation_mismatch", self.codes())

    def test_routes_and_counts(self):
        self.change("review/receipt_routes.json", lambda x: x["routes"][0].update(result="head_failed", lease_ids=["absent"]))
        self.assertIn("route_receipt_mismatch", self.codes())
        self.assertIn("route_lease_mismatch", self.codes())
        self.change("review/calibration.json", lambda x: x["counts"].update(proof_requests_executed=99))
        self.assertIn("calibration_proof_count_mismatch", self.codes())
        self.change("review/scheduler.json", lambda x: x.update(elapsed_wall_ms=999))
        self.assertIn("scheduler_metric_mismatch", self.codes())
        self.change("review/metrics.json", lambda x: x["run"].update(proof_command_duration_ms_sum=0))
        self.assertIn("proof_duration_projection_mismatch", self.codes())

    def test_receipt_routes_require_complete_unique_inventories(self):
        path = "review/receipt_routes.json"
        original = read_json(self.root, path)
        cases = [
            ("missing route", "receipt_without_route",
             lambda rows: rows.clear()),
            ("missing lease", "route_lease_inventory_mismatch",
             lambda rows: rows[0].update(lease_ids=[])),
            ("duplicate lease", "route_lease_inventory_mismatch",
             lambda rows: rows[0].update(lease_ids=["lease-proof-a", "lease-proof-a"])),
            ("extra route", "route_receipt_mismatch",
             lambda rows: rows.append(dict(rows[0], id="extra", receipt_id="absent"))),
            ("duplicate receipt route", "duplicate_receipt_route",
             lambda rows: rows.append(dict(rows[0], id="duplicate"))),
        ]
        for name, code, mutate in cases:
            with self.subTest(name=name):
                document = copy.deepcopy(original)
                mutate(document["routes"])
                write_json(self.root, path, document)
                report = self.report()
                self.assertEqual(report["status"], "contradictory")
                self.assertFalse(report["input_unavailable"])
                self.assertIn(code, {row["code"] for row in report["issues"]})
        write_json(self.root, path, original)

    def test_receipt_routes_include_refused_leases_without_order_authority(self):
        leases = read_json(self.root, "review/resource_leases.json")
        leases.append(dict(leases[0], id="lease-refused", status="refused",
                           cpu=0, memory_mb=0, disk_mb=0))
        write_json(self.root, "review/resource_leases.json", leases)
        self.assertIn("route_lease_inventory_mismatch", self.codes())
        self.change("review/receipt_routes.json", lambda row: row["routes"][0].update(
            lease_ids=["lease-refused", "lease-proof-a"]))
        terminal_packet(self.root)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])

    def test_lease_quantities_match_unsigned_rust_domains(self):
        original = {"cpu": 1, "memory_mb": 8, "disk_mb": 8, "timeout_sec": 60}
        for key in original:
            maximum = (1 << (32 if key == "cpu" else 64)) - 1
            for value in [None, "1", True, -1, 1.5, [], {}, maximum + 1]:
                with self.subTest(key=key, value=value):
                    packet = subject.Packet(self.root)
                    lease = dict(original, **{key: value})
                    self.assertIsNone(packet.lease_quantities(lease, "lease", "test"))
                    self.assertTrue(packet.input_unavailable)
                    self.assertIn(("invalid_lease_quantity", "lease", f"test:{key}"), packet.issues)
            missing = dict(original)
            missing.pop(key)
            packet = subject.Packet(self.root)
            self.assertIsNone(packet.lease_quantities(missing, "lease", "test"))
            for value in [0, maximum]:
                with self.subTest(key=key, valid_value=value):
                    packet = subject.Packet(self.root)
                    lease = dict(original, **{key: value})
                    self.assertEqual(packet.lease_quantities(lease, "lease", "test"), lease)
                    self.assertFalse(packet.input_unavailable)

    def test_malformed_lease_cli_retains_json_and_replaces_stale_report(self):
        for surface in ["review", "worker", "sensor"]:
            with self.subTest(surface=surface), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                coherent(root, worker=surface == "worker")
                if surface == "worker":
                    path = "resource_lease.json"
                    document = read_json(root, path)
                    document["memory_mb"] = []
                    proof = read_json(root, "proof_receipt.json")
                    proof["head"] = "c" * 40
                    write_json(root, "proof_receipt.json", proof)
                    independent = "worker_revision_head_mismatch"
                else:
                    queue = read_json(root, "work_queue_terminal.json")
                    queue["tasks"][1]["status"] = "planned"
                    write_json(root, "work_queue_terminal.json", queue)
                    independent = "successful_sensor_left_planned"
                    path = "work_queue_plan.json" if surface == "sensor" else "review/resource_leases.json"
                    document = read_json(root, path)
                    lease = document["tasks"][0]["lease"] if surface == "sensor" else document[0]
                    lease["disk_mb"] = "invalid"
                write_json(root, path, document)
                command = [sys.executable, str(HERE / "reconcile-task-projections.py"), str(root)]
                if surface == "worker":
                    command.extend(["--kind", "worker"])
                for publish in [False, True]:
                    with self.subTest(publish=publish):
                        stale = {"schema": subject.SCHEMA, "status": "coherent", "stale": True}
                        write_json(root, subject.REPORT_PATH, stale)
                        result = subprocess.run([*command, *(["--write-report"] if publish else [])],
                                                capture_output=True, timeout=10)
                        self.assertEqual(result.returncode, 2, result.stderr)
                        report = json.loads(result.stdout)
                        self.assertTrue(report["input_unavailable"])
                        codes = {row["code"] for row in report["issues"]}
                        self.assertIn("invalid_lease_quantity", codes)
                        self.assertIn(independent, codes)
                        self.assertLessEqual(len(result.stdout), subject.MAX_REPORT_BYTES)
                        self.assertEqual(read_json(root, subject.REPORT_PATH), report if publish else stale)

    def test_malformed_grant_consumers_preserve_the_cli_report(self):
        path = "review/resource_leases.json"
        leases = read_json(self.root, path)
        # A well-formed consumer without a receipt remains an ordinary contradiction.
        leases.append(dict(leases[0], id="unknown", consumer="another-proof"))
        write_json(self.root, path, leases)
        unknown = {"code": "granted_lease_without_receipt", "artifact": path, "identity": "unknown"}
        report = self.report()
        self.assertFalse(report["input_unavailable"])
        self.assertIn(unknown, report["issues"])

        invalid = [dict(leases[0], id="missing")]
        del invalid[0]["consumer"]
        for index, consumer in enumerate(([], {}, None, True, 1, "", "  ")):
            invalid.append(dict(leases[0], id=f"bad-{index}", consumer=consumer))
        write_json(self.root, path, leases + invalid)
        self.change("work_queue_terminal.json", lambda row: row["tasks"][1].update(status="planned"))
        command = [sys.executable, str(HERE / "reconcile-task-projections.py"), str(self.root)]
        for publish in (False, True):
            with self.subTest(publish=publish):
                stale = {"schema": subject.SCHEMA, "status": "coherent", "stale": True}
                write_json(self.root, subject.REPORT_PATH, stale)
                result = subprocess.run([*command, *(["--write-report"] if publish else [])],
                                        capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertLessEqual(len(result.stdout), subject.MAX_REPORT_BYTES)
                report = json.loads(result.stdout)
                self.assertTrue(report["input_unavailable"])
                self.assertEqual(report["status"], "contradictory")
                self.assertEqual(report["coverage"]["task_ledger"], "replay_verified")
                self.assertEqual(report["counts"]["executed_proof_command_tasks"], 1)
                self.assertIn("successful_sensor_left_planned", {x["code"] for x in report["issues"]})
                self.assertEqual([x for x in report["issues"] if x["code"] == unknown["code"]], [unknown])
                self.assertEqual({x["identity"] for x in report["issues"]
                                  if x["code"] == "invalid_lease_consumer" and x["artifact"] == path},
                                 {lease["id"] for lease in invalid})
                self.assertEqual(read_json(self.root, subject.REPORT_PATH), report if publish else stale)

    def test_required_missing_link_under_pass(self):
        self.change("review/proof_receipts.json", lambda x: x[0].update(request_ids=[]))
        self.assertIn("pass_without_required_receipt", self.codes())

    def test_required_doc_capacity_deferral_points_to_the_gate_task(self):
        # Reduced from #1666, with the fixture's independent, successful receipt.
        request_id = "proof-0001-d97c389baa65"
        gate_path = "review/gate_outcome.json"
        request_path = "review/proof_requests.json"
        request = {"schema": "ub-review.proof_request.v1", "id": request_id,
                   "lane": "intelligent-ci-policy", "required": True, "status": "deferred",
                   "command": "cargo doc --workspace --no-deps --locked"}
        self.change(request_path, lambda rows: rows.append(request))
        task = {"task_id": "proof-build-f5e93291b352", "kind": "focused-build",
                "status": "deferred_by_safe_wind_down", "reason": "proof task capacity is exhausted",
                "request_ids": [request_id], "receipt_ids": [], "receipts_present": False}
        self.change(gate_path, lambda gate: gate.update(
            gate_result="not_proven", required_proof={"matched": 2, "passed": 1, "failed": 0, "skipped": 1},
            planner_required_proofs={"total": 1, "proven": 0, "unproven": 1, "unproven_tasks": [task]}))
        code = "required_request_reported_capacity_deferral"

        def observations(report):
            return [row for row in report["observations"] if row["code"] == code]

        report = self.report()
        self.assertEqual(observations(report), [
            {"code": code, "artifact": gate_path + "#/planner_required_proofs/unproven_tasks/0",
             "identity": request_id}])
        self.assertIn({"code": "pass_without_required_receipt", "artifact": gate_path,
                       "identity": request_id}, report["issues"])
        # A shared task can serve optional and already-receipted requests too.
        self.change(request_path, lambda rows: rows.append(dict(request, id="optional", required=False)))
        self.change(gate_path, lambda gate: gate["planner_required_proofs"]["unproven_tasks"][0].update(
            request_ids=["optional", "request-a", "unrelated", request_id]))
        self.assertEqual(observations(self.report()), observations(report))
        for updates in ({"task_id": " "}, {"task_id": None}, {"status": "selected"}, {"reason": "proof-time allocation is exhausted"},
                        {"request_ids": ["request-a", "optional"]}):
            with self.subTest(updates=updates):
                self.change(gate_path, lambda gate: gate["planner_required_proofs"].update(
                    unproven_tasks=[dict(task, **updates)]))
                self.assertEqual(observations(self.report()), [])
        self.change(gate_path, lambda gate: gate["planner_required_proofs"].update(unproven_tasks=[task]))
        receipt_path = "review/proof_receipts.json"
        receipts = read_json(self.root, receipt_path)
        write_json(self.root, receipt_path, [])
        empty = self.report()
        self.assertEqual(empty["counts"]["proof_receipts"], 0)
        self.assertEqual(observations(empty), observations(report))
        (self.root / receipt_path).unlink()
        missing = self.report()
        self.assertIsNone(missing["counts"]["proof_receipts"])
        self.assertEqual(observations(missing), [])
        self.assertIn({"code": "missing_projection", "artifact": receipt_path, "identity": ""},
                      missing["issues"])
        for invalid in ([None], [dict(receipts[0], request_ids="invalid")], [{}]):
            with self.subTest(invalid=invalid):
                write_json(self.root, receipt_path, invalid)
                self.assertEqual(observations(self.report()), [])
        write_json(self.root, receipt_path, receipts)
        self.change(gate_path, lambda gate: gate.update(
            revision=dict(self.binding, digest="0" * 64), planner_required_proofs={"unproven_tasks": [task]}))
        self.assertEqual(observations(self.report()), [])

    def test_answered_head_only_task_is_not_a_capacity_deferral(self):
        # A head-only receipt can answer configured proof without satisfying
        # planner red/green credit. The recorded status still matters.
        task = {"task_id": "proof-a", "kind": "focused-head",
                "status": "answered_by_existing_receipt",
                "reason": "task already has terminal receipt(s): proof-a",
                "request_ids": ["request-a"], "receipt_ids": ["proof-a"], "receipts_present": False}
        self.change("review/gate_outcome.json", lambda gate: gate.update(
            gate_result="not_proven", planner_required_proofs={"total": 1, "proven": 0, "unproven": 1, "unproven_tasks": [task]}))
        report = self.report()
        self.assertFalse(report["input_unavailable"])
        self.assertEqual(report["counts"]["executed_proof_command_tasks"], 1)
        self.assertIn("planner_required_evidence_mismatch", {row["code"] for row in report["issues"]})
        self.assertIn("legacy_pass_with_truthful_not_proven", {row["code"] for row in report["observations"]})
        self.assertNotIn("required_request_reported_capacity_deferral",
                         {row["code"] for row in report["observations"]})

    def test_accounting_coherence_is_not_a_product_pass(self):
        # A correctly accounted deterministic failure is coherent, not clean.
        changed = []
        for task, event in self.events:
            event = copy.deepcopy(event)
            if task == "proof-command-proof-a-head" and isinstance(event, dict) and "ProcessFinished" in event:
                event["ProcessFinished"]["disposition"] = "DeterministicFailure"
            changed.append((task, event))
        seal(self.root, self.binding, changed)
        self.change("review/proof_receipts.json", lambda x: (x[0].update(result="head_failed"), x[0]["commands"][0].update(status="failed", exit_code=1)))
        self.change("review/receipt_routes.json", lambda x: x["routes"][0].update(result="head_failed"))
        self.change("review/gate_outcome.json", lambda x: x.update(conclusion="fail", gate_result="finding", analysis_result="findings", required_proof={"matched": 1, "passed": 0, "failed": 1, "skipped": 0}))
        self.change("review/gate_outcome.json", lambda gate: gate.update(
            reasons=[{"kind": "required-proof", "id": "request-a", "detail": "failed",
                      "receipt": "review/proof_receipts.json#proof-a"}]))
        for name in ("review/terminal_state.json", "review/github-review-skip.json", "review/metrics.json"):
            self.change(name, lambda row: row.update(review_payload_status="skipped_gate_failure_artifact_only"))
        self.change("review/review.json", lambda row: row["terminal_state"].update(
            review_payload_status="skipped_gate_failure_artifact_only"))
        terminal_packet(self.root)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertIn("required_proof_unproven", {x["code"] for x in report["observations"]})

    def test_malformed_json_and_boolean_counts(self):
        (self.root / "review/calibration.json").write_bytes(b'{"schema":"ub-review.calibration.v0","schema":"other"}')
        self.assertIn("invalid_projection", self.codes())
        self.change("review/gate_outcome.json", lambda x: x["required_proof"].update(matched=True))
        self.assertIn("required_count_mismatch", self.codes())

    def test_source_budget_and_symlink_refusal(self):
        with patch.object(subject, "MAX_FILE_BYTES", 16):
            self.assertNotEqual(self.report()["status"], "coherent")
        target = self.root / "review/calibration.json"
        target.unlink()
        target.symlink_to(self.root / "review/gate_outcome.json")
        self.assertIn("invalid_projection", self.codes())

    def test_issue_output_is_bounded(self):
        packet = subject.Packet(self.root)
        for index in range(1000):
            packet.issue("test", "x" * 10000, str(index))
        self.assertEqual(len(packet.issues), subject.MAX_ISSUES)
        self.assertTrue(packet.overflow)
        self.assertTrue(all(len(row[1]) <= 120 for row in packet.issues))

    def test_report_publication_and_stale_invalidation(self):
        report = self.report()
        subject.publish_report(self.root, report)
        self.assertEqual((self.root / subject.REPORT_PATH).read_bytes(), subject.canonical(report))
        self.assertFalse(list((self.root / "review").glob(".task-projections-*")))
        (self.root / "review/proof_receipts.json").write_text('null')
        completed = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"), str(self.root), "--write-report"], capture_output=True, timeout=10)
        self.assertEqual(completed.returncode, 2)
        self.assertNotEqual(read_json(self.root, subject.REPORT_PATH)["status"], "coherent")

    def test_model_requiredness_never_becomes_gate_policy(self):
        self.change("review/proof_requests.json", lambda x: x[0].update(lane="model", requested_by=["model"], required=True))
        for name, event in self.events:
            if name == "proof-request-request-a" and "ConsumerAttached" in event:
                event["ConsumerAttached"]["consumer"]["id"] = "model"
        seal(self.root, self.binding, self.events)
        self.change("review/gate_outcome.json", lambda x: x.update(required_proof={"matched": 0, "passed": 0, "failed": 0, "skipped": 0}))
        terminal_packet(self.root)
        self.assertEqual(self.report()["status"], "coherent", self.report()["issues"])

    def test_required_counts_are_cross_checked_even_under_fail(self):
        self.change("review/gate_outcome.json", lambda x: x.update(conclusion="fail", required_proof={"matched": 1, "passed": 0, "failed": 1, "skipped": 0}))
        self.assertIn("required_receipt_count_mismatch", self.codes())

    def test_similar_commands_are_not_deduplicated(self):
        self.change("review/proof_receipts.json", lambda x: x.append(copy.deepcopy(x[0])))
        report = self.report()
        self.assertIn("duplicate_identity", {x["code"] for x in report["issues"]})
        self.assertEqual(len(report["similar_command_candidates"]), 1)
        self.assertEqual(report["similar_command_candidates"][0]["equivalence"], "unproven")
        self.assertEqual(report["counts"]["proof_receipts"], 2)

    def test_receipt_and_ledger_duration_are_not_conflated(self):
        self.change("review/proof_receipts.json", lambda x: x[0]["commands"][0].update(duration_ms=12))
        self.change("review/metrics.json", lambda x: x["run"].update(proof_command_duration_ms_sum=12))
        terminal_packet(self.root)
        self.assertEqual(self.report()["status"], "coherent", self.report()["issues"])
        self.assertIn("receipt_ledger_duration_domains_differ", {x["code"] for x in self.report()["observations"]})

    def test_malformed_command_duration_cannot_match_zero_metrics(self):
        path = "review/proof_receipts.json"
        original = read_json(self.root, path)
        self.change("review/metrics.json", lambda row: row["run"].update(proof_command_duration_ms_sum=0))
        for value in [None, True, -1, 1.5, "0", [], {}, 1 << 128, "missing"]:
            with self.subTest(value=value):
                proof = copy.deepcopy(original)
                command = proof[0]["commands"][0]
                if value == "missing":
                    command.pop("duration_ms")
                else:
                    command["duration_ms"] = value
                write_json(self.root, path, proof)
                stale = {"schema": subject.SCHEMA, "status": "coherent", "stale": True}
                write_json(self.root, subject.REPORT_PATH, stale)
                result = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"),
                                         str(self.root), "--write-report"], capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 2, result.stderr)
                report = json.loads(result.stdout)
                self.assertTrue(report["input_unavailable"])
                self.assertIn("invalid_command_duration", {row["code"] for row in report["issues"]})
                self.assertEqual(read_json(self.root, subject.REPORT_PATH), report)

    def test_command_duration_uses_full_u128_domain(self):
        for duration in [0, 1 << 64, (1 << 128) - 1]:
            with self.subTest(duration=duration):
                self.change("review/proof_receipts.json", lambda rows: rows[0]["commands"][0].update(duration_ms=duration))
                self.change("review/metrics.json", lambda row: row["run"].update(proof_command_duration_ms_sum=duration))
                terminal_packet(self.root)
                report = self.report()
                self.assertFalse(report["input_unavailable"])
                self.assertEqual(report["status"], "coherent", report["issues"])

    def test_duration_validation_does_not_require_metrics(self):
        (self.root / "review/metrics.json").unlink()
        self.change("review/proof_receipts.json", lambda rows: rows[0]["commands"][0].update(duration_ms=None))
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertIn("invalid_command_duration", {row["code"] for row in report["issues"]})
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            coherent(root, worker=True)
            proof = read_json(root, "proof_receipt.json")
            for command in proof["commands"]:
                command["duration_ms"] = (1 << 128) - 1
            write_json(root, "proof_receipt.json", proof)
            report = subject.reconcile(root, kind="worker")
            self.assertTrue(report["input_unavailable"])
            self.assertIn("command_duration_sum_overflow", {row["code"] for row in report["issues"]})

    def test_atomic_publish_failure_removes_temporary_file(self):
        with patch.object(subject.os, "replace", side_effect=OSError("injected rename failure")):
            with self.assertRaises(OSError):
                subject.publish_report(self.root, self.report())
        self.assertFalse((self.root / subject.REPORT_PATH).exists())
        self.assertFalse(list((self.root / "review").glob(".task-projections-*")))

    def test_incomplete_input_cannot_leave_old_coherent_report(self):
        subject.publish_report(self.root, self.report())
        (self.root / "sensors").rename(self.root / "sensor-backup")
        (self.root / "sensors").symlink_to(self.root / "sensor-backup", target_is_directory=True)
        result = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"), str(self.root), "--write-report"], capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        report = read_json(self.root, subject.REPORT_PATH)
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["status"], "contradictory")
        self.assertIn("invalid_sensor_inventory", {row["code"] for row in report["issues"]})

    def test_classification_matches_current_rust_authority(self):
        source = (HERE.parent / "src/gate.rs").read_text()
        self.assertIn("request.required && request.lane == REQUIRED_PROOF_POLICY_LANE", source)
        self.assertIn('"head_passed" | "discriminating" => RequiredProofClass::Passed', source)
        self.assertIn('"head_failed" | "timed_out" => RequiredProofClass::Failed', source)
        calibration = (HERE.parent / "src/calibration.rs").read_text()
        self.assertIn("let proof_requests_executed = proof_receipts.len();", calibration)

    def test_candidate_requiredness_and_deferred_queue(self):
        self.change("review/proof_portfolio_plan.json", lambda x: x["rounds"][0]["candidates"][0].update(required=False))
        self.assertIn("candidate_requiredness_mismatch", self.codes())
        self.change("review/proof_portfolio_plan.json", lambda x: x["rounds"][0]["decisions"][0].update(status="deferred_by_safe_wind_down"))
        self.change("work_queue_terminal.json", lambda x: x["tasks"][0].update(status="planned"))
        self.assertIn("terminal_portfolio_task_left_planned", self.codes())

    def test_empty_receipt_cannot_satisfy_required_work(self):
        self.change("review/proof_receipts.json", lambda x: x[0].update(commands=[]))
        self.assertIn("empty_proof_receipt", self.codes())
        self.assertIn("pass_without_required_receipt", self.codes())

    def test_existing_receipt_link_must_resolve(self):
        events = copy.deepcopy(self.events)
        events.extend([
            ("reused", {"Proposed": {"revision": self.binding, "source": "Impact", "limits": {"timeout_ceiling_ms": 60000}}}),
            ("reused", {"ConsumerAttached": {"consumer": {"id": "reader", "requirement": "Optional", "value": "Advisory"}}}),
            ("reused", {"TerminallyDeclined": {"at": 99, "disposition": "SatisfiedByExistingReceipt", "reason": "exact retained receipt", "existing_receipt": "review/proof_receipts.json#/0/commands/0"}}),
        ])
        seal(self.root, self.binding, events)
        terminal_packet(self.root)
        self.assertEqual(self.report()["status"], "coherent", self.report()["issues"])
        events[-1][1]["TerminallyDeclined"]["existing_receipt"] = "review/proof_receipts.json#/9/commands/0"
        seal(self.root, self.binding, events)
        self.assertIn("existing_receipt_missing", self.codes())

    def test_setup_failure_is_not_a_cancelled_process(self):
        events = []
        for task_id, event in copy.deepcopy(self.events):
            if task_id == "proof-command-proof-a-head" and isinstance(event, dict):
                if "RunStarted" in event or "CleanupFinished" in event:
                    continue
                if "ProcessFinished" in event:
                    event = {"SetupFailed": {"at": 14}}
            events.append((task_id, event))
        seal(self.root, self.binding, events)
        self.change("review/proof_receipts.json", lambda rows: rows[0].update(result="skipped_profile"))
        self.change("review/proof_receipts.json", lambda rows: rows[0]["commands"][0].update(status="skipped", exit_code=None, duration_ms=0))
        self.change("review/gate_outcome.json", lambda row: row.update(
            conclusion="pass", gate_result="not_proven", analysis_result="not_proven",
            not_proven_reasons=["required-proof: 1 of 1 required proof requests produced no passing receipt"],
            required_proof={"matched": 1, "passed": 0, "failed": 0, "skipped": 1}))
        self.change("review/receipt_routes.json", lambda row: row["routes"][0].update(result="skipped_profile"))
        self.change("review/metrics.json", lambda row: row["run"].update(proof_command_duration_ms_sum=0))
        terminal_packet(self.root)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["counts"]["executed_proof_command_tasks"], 0)
        self.assertIn("required_consumer_unsatisfied", {row["code"] for row in report["observations"]})

    def test_worker_preflight_has_separate_task_not_an_invented_lease(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            binding, events = coherent(root, worker=True)
            report = subject.reconcile(root, kind="worker")
            self.assertEqual(report["status"], "coherent", report["issues"])
            self.assertEqual(report["counts"]["executed_proof_command_tasks"], 2)
            self.assertEqual(report["coverage"]["worker_preflight_lease"], "not_separately_published")
            self.assertEqual(report["coverage"]["worker_revision_binding"],
                             "proof_receipt_resource_lease_join")
            self.assertEqual(report["coverage"]["input/revision-admission.json"],
                             "not_published_by_worker")
            proof = read_json(root, "proof_receipt.json")
            proof["commands"][0].update(status="skipped", exit_code=None, duration_ms=0)
            write_json(root, "proof_receipt.json", proof)
            seal(root, binding, [event for event in events if event[0] != "proof-command-proof-a-nightly-preflight"])
            report = subject.reconcile(root, kind="worker")
            self.assertIn("worker_preflight_task_mismatch", {row["code"] for row in report["issues"]})

    def test_worker_binding_rejects_receipt_lease_or_head_disagreement(self):
        for code in ["worker_revision_mismatch", "worker_revision_head_mismatch"]:
            with self.subTest(code=code), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                coherent(root, worker=True)
                path = "resource_lease.json" if code == "worker_revision_mismatch" else "proof_receipt.json"
                value = read_json(root, path)
                if code == "worker_revision_mismatch":
                    value["revision"]["reviewed_commit"] = "c" * 40
                else:
                    value["head"] = "c" * 40
                write_json(root, path, value)
                report = subject.reconcile(root, kind="worker")
                self.assertNotEqual(report["status"], "coherent")
                self.assertIn(code, {row["code"] for row in report["issues"]})

    def test_unresolved_worker_matches_production_result_and_refused_lease(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            binding, events = coherent(root, worker=True)
            proof = read_json(root, "proof_receipt.json")
            proof["result"] = "skipped_unresolved"
            proof["commands"][1].update(status="skipped", exit_code=None,
                                         duration_ms=0,
                                         reason="typed proof intent unresolved")
            write_json(root, "proof_receipt.json", proof)
            lease = read_json(root, "resource_lease.json")
            lease.update(status="refused", cpu=0, memory_mb=0, disk_mb=0,
                         scratch=False,
                         reason="executor adapter could not resolve the typed proof intent")
            write_json(root, "resource_lease.json", lease)

            head_task = "proof-command-proof-a-head"
            unresolved_events = []
            for task_id, event in events:
                if task_id != head_task:
                    unresolved_events.append((task_id, event))
                elif isinstance(event, dict) and (
                        "Proposed" in event or "ConsumerAttached" in event):
                    unresolved_events.append((task_id, event))
            unresolved_events.append((head_task, {
                "TerminallyDeclined": {
                    "at": 50,
                    "disposition": "Refused",
                    "reason": "executor adapter could not resolve the typed proof intent",
                    "existing_receipt": None,
                }
            }))
            seal(root, binding, unresolved_events)

            report = subject.reconcile(root, kind="worker")
            self.assertEqual(report["status"], "coherent", report["issues"])
            self.assertEqual(report["counts"]["executed_proof_command_tasks"], 1)

            # Unavailable preflight is still a real task: the producer can
            # publish a skipped receipt after setup failure or cancellation.
            preflight_task = "proof-command-proof-a-nightly-preflight"
            for status, disposition in [("failed", "DeterministicFailure"),
                                        ("timed_out", "TimedOut"),
                                        ("skipped", "SetupFailed"),
                                        ("skipped", "Cancelled")]:
                with self.subTest(preflight=status, disposition=disposition):
                    preflight_events = []
                    for task_id, event in copy.deepcopy(unresolved_events):
                        if task_id == preflight_task and isinstance(event, dict):
                            if disposition == "SetupFailed" and ("RunStarted" in event or "CleanupFinished" in event):
                                continue
                            if "ProcessFinished" in event:
                                event = ({"SetupFailed": {"at": 14}} if disposition == "SetupFailed"
                                         else {"ProcessFinished": {"at": 14, "disposition": disposition}})
                        preflight_events.append((task_id, event))
                    seal(root, binding, preflight_events)
                    proof["commands"][0].update(status=status, exit_code=1 if status == "failed" else None,
                                                 timed_out=status == "timed_out", duration_ms=0)
                    write_json(root, "proof_receipt.json", proof)
                    report = subject.reconcile(root, kind="worker")
                    self.assertEqual(report["status"], "coherent", report["issues"])
                    if status == "skipped":
                        proof["commands"][0]["status"] = "passed"
                        write_json(root, "proof_receipt.json", proof)
                        forged = subject.reconcile(root, kind="worker")
                        self.assertIn("worker_preflight_task_mismatch", {row["code"] for row in forged["issues"]})
                        proof["commands"][0]["status"] = status
                        write_json(root, "proof_receipt.json", proof)

            no_preflight = [row for row in unresolved_events if row[0] != preflight_task]
            seal(root, binding, no_preflight)
            report = subject.reconcile(root, kind="worker")
            self.assertIn("worker_preflight_task_mismatch", {row["code"] for row in report["issues"]})
            proof["commands"][0].update(status="passed", exit_code=0, timed_out=False, duration_ms=2)
            write_json(root, "proof_receipt.json", proof)
            seal(root, binding, unresolved_events)

            missing_head_events = [row for row in unresolved_events
                                   if row[0] != head_task]
            seal(root, binding, missing_head_events)
            report = subject.reconcile(root, kind="worker")
            self.assertIn("worker_unresolved_head_task_mismatch",
                          {row["code"] for row in report["issues"]})
            seal(root, binding, unresolved_events)

            lease["status"] = "granted"
            write_json(root, "resource_lease.json", lease)
            report = subject.reconcile(root, kind="worker")
            self.assertIn("worker_unresolved_lease_mismatch",
                          {row["code"] for row in report["issues"]})

            lease["status"] = "refused"
            write_json(root, "resource_lease.json", lease)
            proof["commands"][1]["status"] = "passed"
            write_json(root, "proof_receipt.json", proof)
            report = subject.reconcile(root, kind="worker")
            self.assertIn("proof_result_command_mismatch",
                          {row["code"] for row in report["issues"]})

    def test_legacy_mode_never_grants_current_coherence(self):
        original = subject.reconcile(self.root, legacy=True)
        self.assertEqual(original["status"], "contradictory")
        self.assertIn("legacy_pass_with_truthful_not_proven", {r["code"] for r in original["issues"]})
        coherent(self.root, model_on=True)
        self.assertEqual(subject.reconcile(self.root, legacy=True)["status"], "unverifiable")

    def test_discriminating_claim_requires_the_base_witness(self):
        self.change("review/proof_receipts.json", lambda rows: rows[0].update(result="discriminating"))
        self.change("review/receipt_routes.json", lambda row: row["routes"][0].update(result="discriminating"))
        self.assertIn("proof_result_command_mismatch", self.codes())
        self.assertIn("pass_without_required_receipt", self.codes())

    def test_result_classification_side_matrix(self):
        proof = read_json(self.root, "review/proof_receipts.json")[0]
        proof.update(kind="focused-red-green", test_patch_mode="base-plus-tests")
        base = copy.deepcopy(proof["commands"][0])
        base["side"] = "base-plus-tests"
        proof["commands"].append(base)
        for status, results in [("failed", {"discriminating"}), ("passed", {"non_discriminating"}), ("timed_out", {"timed_out"}), ("skipped", {"base_patch_failed", "skipped_profile"})]:
            base["status"] = status
            for result in ["head_passed", "head_failed", "discriminating", "non_discriminating", "timed_out", "base_patch_failed", "skipped_profile"]:
                with self.subTest(status=status, result=result):
                    proof["result"] = result
                    self.assertEqual(subject.proof_result_consistent(proof, "review"), result in results)

    def test_missing_projection_count_is_unknown_not_zero(self):
        (self.root / "review/proof_receipts.json").unlink()
        (self.root / "work_queue_terminal.json").unlink()
        (self.root / "review/proof_portfolio_terminal.json").unlink()
        counts = self.report()["counts"]
        for key in ["proof_receipts", "queue_tasks", "portfolio_candidates"]:
            self.assertIsNone(counts[key])

    def test_rejected_bytes_still_consume_the_aggregate_read_budget(self):
        for name in ["a", "b", "c"]:
            (self.root / name).write_bytes(b"x" * 32)
        packet = subject.Packet(self.root)
        with patch.object(subject, "MAX_FILE_BYTES", 8), patch.object(subject, "MAX_INPUT_BYTES", 16):
            for name in ["a", "b", "c"]:
                with self.assertRaises(subject.PacketError):
                    packet.read(name)
            # One extra byte is the probe that establishes an exceeded limit.
            self.assertEqual(packet.total, 17)
            self.assertEqual(len(packet.raw), 3)

    def test_observation_overflow_is_not_a_contradiction(self):
        class ManyObservations(subject.Packet):
            def __init__(self, root):
                super().__init__(root)
                for i in range(subject.MAX_ISSUES + 1):
                    self.observe("measured_duration_difference", "test", str(i))
        with patch.object(subject, "Packet", ManyObservations):
            report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertTrue(report["observations_truncated"])
        self.assertFalse(report["issues_truncated"])
        self.assertEqual(report["issue_count_retained"], 0)

    def test_cli_exit_codes_distinguish_invalid_input_and_contradictions(self):
        path = self.root / "review/calibration.json"
        original = path.read_bytes()
        for data in [b"{", b"null", b'[]', b'{"schema":"unsupported"}']:
            with self.subTest(data=data):
                path.write_bytes(data)
                run = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"), str(self.root)], capture_output=True, timeout=10)
                self.assertEqual(run.returncode, 2)
                self.assertTrue(json.loads(run.stdout)["input_unavailable"])
        path.write_bytes(original)
        self.change("work_queue_terminal.json", lambda row: row["tasks"][1].update(status="planned"))
        run = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"), str(self.root)], capture_output=True, timeout=10)
        self.assertEqual(run.returncode, 1)
        self.assertFalse(json.loads(run.stdout)["input_unavailable"])

    def test_malformed_proof_fields_do_not_suppress_other_findings(self):
        name = "review/proof_receipts.json"
        original = read_json(self.root, name)
        self.change("work_queue_terminal.json", lambda row: row["tasks"][1].update(status="planned"))
        cases = [("id", None), ("id", []), ("id", {}), ("id", 1),
                 ("commands", None), ("commands", "bad"), ("commands", [None]),
                 ("commands", [{"side": None, "status": "passed"}]),
                 ("commands", [{"side": [], "status": "passed"}]),
                 ("commands", [{"side": "head", "status": []}]),
                 ("requested_by", None), ("request_ids", [None])]
        for key, value in cases:
            with self.subTest(key=key, value=value):
                rows = copy.deepcopy(original)
                rows[0][key] = value
                write_json(self.root, name, rows)
                report = self.report()
                self.assertTrue(report["input_unavailable"])
                self.assertNotEqual(report["status"], "coherent")
                self.assertIn("successful_sensor_left_planned", {x["code"] for x in report["issues"]})
                result = subprocess.run([sys.executable, str(HERE / "reconcile-task-projections.py"),
                                         str(self.root)], capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 2)
                self.assertNotIn(b"Traceback", result.stderr)
                self.assertTrue(json.loads(result.stdout)["input_unavailable"])
        write_json(self.root, name, original)

    def test_malformed_nested_collections_emit_bounded_json_and_replace_stale_report(self):
        self.change("work_queue_terminal.json",
                    lambda row: row["tasks"][1].update(status="planned"))
        self.change("review/receipt_routes.json",
                    lambda row: row["routes"][0].update(lease_ids=None))

        command = [sys.executable, str(HERE / "reconcile-task-projections.py"),
                   str(self.root)]
        result = subprocess.run(command, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        self.assertNotIn(b"Traceback", result.stderr)
        report = json.loads(result.stdout)
        codes = {row["code"] for row in report["issues"]}
        self.assertTrue(report["input_unavailable"])
        self.assertIn("invalid_projection_rows", codes)
        self.assertIn("successful_sensor_left_planned", codes)

        stale = {"schema": subject.SCHEMA, "status": "coherent", "stale": True}
        write_json(self.root, subject.REPORT_PATH, stale)
        written = subprocess.run([*command, "--write-report"],
                                 capture_output=True, timeout=10)
        self.assertEqual(written.returncode, 2)
        replacement = read_json(self.root, subject.REPORT_PATH)
        self.assertNotEqual(replacement, stale)
        self.assertTrue(replacement["input_unavailable"])
        self.assertIn("successful_sensor_left_planned",
                      {row["code"] for row in replacement["issues"]})

    def test_nested_collection_helpers_fail_closed_without_raising(self):
        packet = subject.Packet(self.root)
        self.assertEqual(packet.rows({"consumers": None}, "snapshot", "consumers"), [])
        self.assertEqual(packet.rows({"reservations": "bad"}, "snapshot", "reservations"), [])
        self.assertEqual(packet.strings({"lease_ids": None}, "routes", "lease_ids"), [])
        self.assertEqual(packet.mapping({"run": []}, "metrics", "run"), {})
        self.assertTrue(packet.input_unavailable)
        self.assertEqual(
            {row[0] for row in packet.issues},
            {"invalid_projection_rows", "invalid_projection_object"},
        )

    def test_only_latest_completed_event_can_bind_current_finalization(self):
        payload = {"base": "HEAD~1", "head": "HEAD", "profile": "gh-runner", "dry_run": False,
                   "run_pass": "opened"}
        start = {"kind": "run_started", "payload": payload}
        finish = {"kind": "run_finished", "payload": {}}
        older = {"kind": "run_started", "payload": {"dry_run": True, "run_pass": "manual"}}

        def verify(rows):
            (self.root / "events.ndjson").write_bytes(b"".join(map(subject.canonical, rows)))
            return subject.verify_completed_run(subject.Packet(self.root), dict(payload, profile_name="gh-runner"))

        terminal = {"kind": "terminal_state", "payload": {"status": "artifact-only",
                    "review_payload_status": "skipped_pass_policy"}}
        self.assertEqual(verify([older, finish, start, terminal, {"kind": "task_recorded"}, finish]), terminal["payload"])
        self.assertIsNone(verify([older, terminal, start, finish]))
        for rows in [[terminal, start, finish], [start, terminal, terminal, finish],
                     [start, finish, terminal], [start, dict(terminal, payload=[]), finish]]:
            with self.subTest(rows=rows), self.assertRaisesRegex(subject.FinalizationError, "run_event_mismatch"):
                verify(rows)
        for rows in [[], [finish], [start], [start, finish, start], [start, finish, finish],
                     [start, finish, older, finish], [start, finish, {"kind": "run_started"}, finish],
                     [dict(start, payload=dict(payload, dry_run=0)), finish],
                     [dict(start, payload=dict(payload, head="other")), finish],
                     [dict(start, payload=dict(payload, base="older")), finish],
                     [dict(start, payload=dict(payload, profile="different")), finish],
                     [dict(start, payload=dict(payload, run_pass="manual")), finish],
                     [dict(start, payload=dict(payload, dry_run=True)), finish]]:
            with self.subTest(rows=rows), self.assertRaisesRegex(subject.FinalizationError, "run_event_mismatch"):
                verify(rows)

    def test_run_pass_agrees_across_plan_selectors_and_review(self):
        for expected in ["opened", "reopened", "ready_for_review", "synchronize", "pull_request_other", "manual"]:
            plan = {"run_pass": expected, "selectors": {"run_pass": expected}}
            metrics = {"run_pass": expected}
            self.assertEqual(subject.verify_run_pass(plan, metrics), expected)
            self.assertEqual(subject.expected_run_pass(expected, "push", "ignored"), expected)
            changed = "opened" if expected != "opened" else "manual"
            for selection in [None, [], {}, {"run_pass": changed}]:
                with self.assertRaisesRegex(subject.FinalizationError, "run_pass_mismatch"):
                    subject.verify_run_pass(dict(plan, selectors=selection), metrics)
            with self.assertRaisesRegex(subject.FinalizationError, "run_pass_mismatch"):
                subject.verify_run_pass(plan, {"run_pass": changed})
        for value in ["", "auto", None, "ready-for-review", "pull-request-other", " manual ", "plan-default", []]:
            with self.assertRaisesRegex(subject.FinalizationError, "run_pass_mismatch"):
                subject.verify_run_pass(dict(run_pass=value, selectors=dict(run_pass=value)), dict(run_pass=value))

    def test_only_caller_accepts_automatic_pass_or_input_alias(self):
        for event in ["pull_request", "pull_request_target"]:
            for action in ["opened", "reopened", "ready_for_review", "synchronize"]:
                self.assertEqual(subject.expected_run_pass("auto", event, action), action)
            for other in ["edited", "labeled", "ready-for-review", ""]:
                self.assertEqual(subject.expected_run_pass("auto", event, other), "pull_request_other")
        for event in ["merge_group", "workflow_dispatch", "push"]:
            self.assertEqual(subject.expected_run_pass("auto", event, "opened"), "manual")
        for name in ["ready-for-review", "pull-request-other"]:
            self.assertEqual(subject.expected_run_pass(name, "", ""), name.replace("-", "_"))
        for value in ["auto", "", "plan-default", "pull-request_other"]:
            with self.assertRaisesRegex(subject.FinalizationError, "wrong_action_pass"):
                subject.expected_run_pass(value, "", "")

    def test_posting_permission_checks_the_actual_payload_outcome(self):
        config = {"gate": {"post_review_on": ["opened", "pull_request_other"]}}
        for mode, label, allowed in [("review", "opened", True), ("review", "synchronize", False),
                                     ("review", "pull_request_other", False), ("review", "manual", True),
                                     ("artifact-only", "synchronize", True)]:
            for conclusion in ("pass", "inconclusive", "fail"):
                gate = dict(conclusion=conclusion)
                for status in ["prepared", "skipped_pass_policy", "skipped_empty_smoke", "skipped_artifact_only_body",
                               "skipped_gate_failure_artifact_only", "future"]:
                    metrics = dict(posting=mode, run_pass=label, review_payload_status=status,
                                   terminal_state="needs-reviewer-attention" if status == "prepared" else "artifact-only",
                                   model_mode="auto" if status == "prepared" else "off")
                    skip = dict(metrics, status="skipped", schema_version=1, github_review_json=None)
                    valid = ({"prepared", "skipped_artifact_only_body", "skipped_empty_smoke" if conclusion == "pass"
                              else "skipped_gate_failure_artifact_only"} if allowed else {"skipped_pass_policy"})
                    prepared = status == "prepared"
                    args = (config, gate, metrics, prepared)
                    with self.subTest(label=label, mode=mode, status=status, conclusion=conclusion):
                        if status in valid:
                            subject.verify_posting_policy(*args, {} if prepared else skip)
                            if prepared:
                                with self.assertRaisesRegex(subject.FinalizationError, "posting_policy_mismatch"):
                                    subject.verify_posting_policy(config, gate, dict(metrics, model_mode="off"), True, {})
                            else:
                                for key, value in [("model_mode", "auto"), ("terminal_state", "published"),
                                                   ("status", "posted"), ("review_payload_status", "prepared"),
                                                   ("schema_version", True), ("github_review_json", "stale")]:
                                    with self.assertRaisesRegex(subject.FinalizationError, "skip_receipt_mismatch"):
                                        subject.verify_posting_policy(*args, dict(skip, **{key: value}))
                        else:
                            with self.assertRaisesRegex(subject.FinalizationError, "posting_policy_mismatch"):
                                subject.verify_posting_policy(*args, skip)
                        with self.assertRaisesRegex(subject.FinalizationError, "posting_policy_mismatch"):
                            subject.verify_posting_policy(config, gate, metrics, not prepared, skip)

    def test_payload_metrics_are_utf8_bytes_and_physical_comments(self):
        for payload, size, count, body in [
            (None, 0, 0, False),
            ({"body": "é", "comments": []}, 2, 0, True),
            ({"body": "", "comments": [{"line": 1}]}, 0, 1, False),
        ]:
            metrics = dict(github_review_body_bytes=size, prepared_review_body=body,
                           prepared_inline_comments=count, github_review_comments=count)
            subject.verify_prepared_metrics(metrics, payload is not None, payload or {})
            for k, value in metrics.items():
                for invalid in [None, int(not value), not value]:
                    with self.subTest(payload=payload, field=k, invalid=invalid):
                        with self.assertRaisesRegex(subject.FinalizationError, "prepared_metrics_mismatch"):
                            subject.verify_prepared_metrics(dict(metrics, **{k: invalid}), payload is not None, payload or {})
        for invalid in [{}, {"body": " ", "comments": []}, {"body": "a", "comments": False}]:
            with self.assertRaisesRegex(subject.FinalizationError, "invalid_prepared_surface"):
                subject.verify_prepared_metrics({}, True, invalid)

    def test_selected_comments_replay_filter_rank_and_limits_before_delivery(self):
        base = {"lane": "correctness", "body": "[correctness] Restore the contract. Please run cargo test.",
                "line": 2, "path": "b/é.rs", "side": "RIGHT", "evidence": "executed a focused test",
                "severity": "high", "confidence": "high", "suggestion": "    41  \n"}
        clean = dict(base, body="[correctness] Restore the contract.")
        rows = [dict(base, line=1, body="[correctness] Duplicate inline."),
                dict(base, path="a.rs", severity="blocker", evidence="source"),
                dict(base, line=1, confidence="medium"), dict(base, line=1, severity="low"),
                dict(base, line=3), base]
        self.assertEqual(subject.selected_inline_comments(rows, 0), [])
        self.assertEqual(subject.selected_inline_comments(rows, 2), [clean, dict(clean, line=3)])
        self.assertEqual(len(subject.selected_inline_comments(rows, 9)), 5)
        self.assertEqual(subject.public_inline_body("Proof skipped; Fix X. Cargo test not executed."), "Fix X.")
        self.assertEqual(subject.public_inline_body("Confirm by running pytest."), "")
        self.assertEqual(subject.public_inline_body("  Keep   this.\nUse X. "), "Keep   this.\nUse X.")
        for value in (-1, True, 2.0, "2"):
            with self.assertRaises(subject.FinalizationError):
                subject.selected_inline_comments(rows, value)
        for change in ({"line": True}, {"body": 3}, {"suggestion": []}, {"path": None}):
            with self.assertRaises(subject.FinalizationError):
                subject.selected_inline_comments([dict(base, **change)], 1)

    def test_selected_suggestions_require_the_admitted_anchor_and_exact_edit(self):
        comment = {"body": "[correctness] Restore the contract.", "line": 2, "path": "b/é.rs", "side": "RIGHT"}
        selected = [dict(comment, suggestion="    41  \n")]
        patch = ('diff --git a/b/é.rs b/b/é.rs\n+++ "b/b/\\303\\251.rs"\t\n'
                 '@@ -1,2 +1,2 @@\n x\n-    41\n+    42\r\n\\ No newline at end of file\n'
                 'diff --git a/b/f.rs b/b/f.rs\n+++ b/b/f.rs\n@@ -1 +2 @@\n+    41\n')
        for size in (1, 7, 64, len(patch)):
            reader = subject.InlineAnchors(selected)
            for start in range(0, len(patch), size):
                reader.feed(patch[start:start + size])
            self.assertEqual(reader.found, {("b/é.rs", 2): "    42"})
            self.assertEqual(reader.projected(selected), [dict(comment, suggestion="    41")])
            for invalid in (None, "41", "    42", "    " + chr(96) * 3, " "):
                self.assertEqual(reader.projected([dict(comment, suggestion=invalid)]), [comment])
            for invalid in (dict(comment, line=3), dict(comment, path="é.rs")):
                with self.assertRaisesRegex(subject.FinalizationError, "unreviewed_inline_anchor"):
                    reader.projected([invalid])
        for malformed in ('/dev/null', '"b/\\400"', '"b/\\375"', '"b/\\000', '"b/\\q"', '"b/ x "'):
            self.assertEqual(subject.patch_new_path(malformed), "")

    def test_compiler_output_joins_utf8_head_body_and_retained_topics(self):
        text = "## Findings\n- Café\n- Café\n"
        raw = text.encode()
        digest = hashlib.sha256(raw).hexdigest()
        topics = [f"topic-{hashlib.sha256(f'Café:{i}'.encode()).hexdigest()[:16]}-{i}" for i in (0, 1)]
        self.assertEqual(subject.full_body_topics(text), topics)
        metrics = {"head": "reviewed", "github_review_body_sha256": digest}
        old = {"head": "reviewed"}
        output = {"schema": "ub-review.output_degradation.v1", "exact_head_sha": "reviewed",
                  "original_bytes": len(raw), "final_bytes": len(raw), "selected_mode": "full",
                  "original_item_count": 2, "final_item_count": 2, "retained_topic_ids": topics,
                  "dropped_topics": [], "max_bytes": 6000, "max_bullets": 12}
        subject.verify_compiled_body(output, metrics, text)
        subject.verify_compiled_body(output, old, text)
        other = text.replace("Café", "Rare!")
        self.assertEqual(len(other.encode()), len(raw))
        with self.assertRaises(subject.FinalizationError):
            subject.verify_compiled_body(output, old, other)
        for change in ({"exact_head_sha": "different"}, {"max_bytes": 6001}, {"max_bullets": 13},
                       {"retained_topic_ids": topics[::-1]}, {"selected_mode": "artifact_only"}):
            with self.assertRaises(subject.FinalizationError):
                subject.verify_compiled_body(dict(output, **change), metrics, text)
        for bad in (None, "", digest.upper(), True):
            with self.assertRaises(subject.FinalizationError):
                subject.verify_compiled_body(output, dict(metrics, github_review_body_sha256=bad), text)
        suppressed = dict(output, selected_mode="artifact_only", final_bytes=0, final_item_count=0,
                          retained_topic_ids=[], dropped_topics=[{"topic_id": x, "reason": "public_body_policy_suppressed"}
                                                                for x in topics])
        subject.verify_compiled_body(suppressed, old, "")
        for invalid in (suppressed, dict(suppressed, final_bytes=len(raw))):
            with self.assertRaises(subject.FinalizationError):
                subject.verify_compiled_body(invalid, old, text)

    def test_reduced_topic_ids_require_budget_and_original_occurrence(self):
        body = "## Confirmed findings\n\n- Fix X.\n"
        key = subject.topic_id("Fix X.", 1)
        other = subject.topic_id("Fix X.", 0)
        output = {"schema": "ub-review.output_degradation.v1", "exact_head_sha": "h",
                  "original_bytes": 6001, "final_bytes": len(body), "selected_mode": "concise_summary",
                  "original_item_count": 2, "final_item_count": 1, "retained_topic_ids": [key],
                  "dropped_topics": [{"topic_id": other, "reason": "duplicate_evidence_folded_into_stronger_topic"}],
                  "max_bytes": 6000, "max_bullets": 12}
        metrics = {"head": "h"}
        subject.verify_compiled_body(output, metrics, body)
        with self.assertRaises(subject.FinalizationError):
            subject.verify_compiled_body(output, metrics, body.replace("X", "Y"))
        for bad in ("", " ", "topic-0000000000000000-1", "topic-0123456789abcdef-01",
                    "topic-0123456789abcdef-2", "topic-0123456789abcdef-+1"):
            with self.assertRaises(subject.FinalizationError):
                subject.verify_compiled_body(dict(output, retained_topic_ids=[bad]), metrics, body)
        small = dict(output, original_bytes=6000, selected_mode="recompressed", dropped_topics=[],
                     retained_topic_ids=[other], original_item_count=1)
        self.assertFalse(subject.reduced_body_matches(small, body))
        small["original_bytes"] += 1
        subject.verify_compiled_body(small, metrics, body)
        duplicate = body + "- Fix X.\n"
        repeated = dict(small, original_item_count=2, retained_topic_ids=sorted([key, other]),
                        final_bytes=len(duplicate), final_item_count=2)
        with self.assertRaises(subject.FinalizationError):
            subject.verify_compiled_body(repeated, metrics, duplicate)
        drops = [{"topic_id": name, "reason": "public_body_policy_suppressed"} for name in sorted([key, other])]
        suppressed = dict(output, original_bytes=301, final_bytes=0, final_item_count=0,
                          retained_topic_ids=[], dropped_topics=drops, selected_mode="artifact_only")
        subject.verify_compiled_body(suppressed, metrics, "")
        for change in ({"selected_mode": "inline_only"}, {"original_bytes": 0}, {"dropped_topics": drops[::-1]},
                       {"dropped_topics": [dict(drops[0], reason="lower_evidence_value_or_body_budget"), drops[1]]}):
            with self.assertRaises(subject.FinalizationError):
                subject.verify_compiled_body(dict(suppressed, **change), metrics, "")
        expensive = dict(suppressed, original_bytes=6001, selected_mode="inline_only",
                         dropped_topics=[dict(x, reason="lower_evidence_value_or_body_budget") for x in drops])
        subject.verify_compiled_body(expensive, metrics, "")

    def test_suppressed_blank_context_without_a_phantom_anchor_at_eof(self):
        rows = [{"path": "x.rs", "line": i} for i in range(1, 6)]
        for blank in (" ", ""):
            for end in ("", "\n", "\r\n"):
                patch = f"+++ b/x.rs\n@@ -1,4 +1,4 @@\n context\n{blank}\n---legacy\n+--mode=fast\n --verbose{end}"
                for size in (1, 3, len(patch)):
                    anchors = subject.InlineAnchors(rows)
                    for pos in range(0, len(patch), size):
                        anchors.feed(patch[pos:pos + size])
                    anchors.finish()
                    self.assertEqual(anchors.found, {("x.rs", i): text for i, text in
                                     enumerate(("context", "", "--mode=fast", "--verbose"), 1)})

    def test_hunk_signs_are_patch_data_and_edits_use_only_first_line_indent(self):
        item = {"path": "src/lib.rs", "side": "RIGHT", "body": "[correctness] Restore the option."}
        patch = ("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -2,4 +2,4 @@\n"
                 "---legacy\n+--mode=fast\n --verbose\n-flag\n+++ b/not-a-header\n"
                 "\\ No newline at end of file\n     42")
        selected = [dict(item, line=i) for i in range(2, 6)]
        anchors = subject.InlineAnchors(selected)
        for fragment in [patch[:15], patch[15:41], patch[41:], "\n"]:
            anchors.feed(fragment)
        self.assertEqual(anchors.found, {("src/lib.rs", i): text for i, text in
                         enumerate(("--mode=fast", "--verbose", "++ b/not-a-header", "    42"), 2)})
        for line, edit, retained in [(3, "--verbose", False), (2, "--legacy", True),
                                     (2, "\n--legacy", True), (5, "    \n    41", True),
                                     (5, "\n    41", False), (5, "    \n41", True)]:
            comment = dict(item, line=line)
            changed = dict(comment, suggestion=edit)
            self.assertEqual(anchors.projected([changed]), [changed if retained else comment])

    def test_withheld_body_requires_a_real_inline_comment(self):
        comment = {"body": "[correctness] This returns 42 instead of 41.", "line": 2, "path": "x.rs", "side": "RIGHT"}
        payload = {"event": "COMMENT", "body": "", "comments": [comment]}
        path = Path("review/github-review.json")
        verifier.require_prepared_review(payload, path, 1, False)
        verifier.require_prepared_review(dict(payload, body="## Findings\né", comments=[]), path, 1, False)
        invalid = [dict(payload, body=body) for body in (" ", "Check the caller.", None)]
        invalid += [dict(payload, comments=items) for items in ([], [None], [comment] * 2)]
        invalid += [dict(payload, comments=[dict(comment, **change)]) for change in (
            {"line": True}, {"line": 0}, {"line": -1}, {"side": "LEFT"}, {"body": "No prefix."})]
        with contextlib.redirect_stderr(io.StringIO()):
            for value in invalid:
                with self.subTest(value=value), self.assertRaises(SystemExit):
                    verifier.require_prepared_review(value, path, 1, False)

    def test_run_policy_requires_exact_tokens_and_effective_preset(self):
        for preset, mode, forward in [(None, "intelligent-ci", True), ("gate", "intelligent-ci", False),
                                      ("strict", "intelligent-ci", True), ("advisory", "review-byok", False)]:
            metrics = dict(mode=mode, model_mode="off", posting="artifact-only")
            config = {"gate": {"review_forward": forward}}
            selected = dict(metrics, schema="ub-review.run_policy.v1", review_forward=forward, review_mode=preset)
            self.assertEqual(subject.verify_run_policy({"run_policy": selected}, metrics, config), selected)
            for policy in [None, [], {**selected, "schema": "future"}, dict(selected, mode="review-direct"),
                           dict(selected, review_mode="future"), dict(selected, review_forward=int(forward)),
                           dict(selected, posting="review"), dict(selected, model_mode="auto"),
                           dict(selected, extra=True), {k: v for k, v in selected.items() if k != "review_mode"}]:
                with self.subTest(policy=policy), self.assertRaisesRegex(subject.FinalizationError, "run_policy_mismatch"):
                    subject.verify_run_policy({"run_policy": policy}, metrics, config)
            if preset:
                with self.assertRaisesRegex(subject.FinalizationError, "run_policy_mismatch"):
                    subject.verify_run_policy({"run_policy": dict(selected, review_forward=not forward)}, metrics,
                                              {"gate": {"review_forward": not forward}})

    def test_fill_is_keyed_by_role_and_optional_investment_excludes_required_sensors(self):
        name = "review/fill-ledger.json"
        optional = {"schema": "ub-review.fill_ledger.v1", "catalog_scope": "executed_work_queue_v1",
                    "investment_scope": "optional_investment_v1"}
        sensor = {"kind": "sensor", "check_id": "fmt"}
        skip = {"kind": "proof-skip", "check_id": "fmt"}

        def observe(entries, *, required=True, scope=optional, planned=True):
            write_json(self.root, name, dict(scope, entries=entries))
            packet = subject.Packet(self.root)
            role = ("Required", "GateCritical") if required else ("Optional", "Telemetry")
            ledger = {"sensor-fmt": {"source": "Sensor", "timing": {"process_started_at": 0},
                                      "consumers": [{"id": "compiler", "requirement": role[0], "value": role[1]}]}}
            queue = {"sensor-fmt": {"plan_task": {"gate_policy": "gate-required" if planned else "review-context"}}}
            subject.compatibility(packet, queue, {}, ledger)
            self.assertFalse(packet.issues)
            return {code for code, path, _ in packet.observations if path == name}

        self.assertEqual(observe([sensor, skip], required=False, planned=False), set())
        self.assertEqual(observe([skip]), set())
        self.assertEqual(observe([sensor, sensor]), {"compatibility_identity_mismatch"})
        self.assertEqual(observe([skip, skip]), {"compatibility_identity_mismatch"})
        self.assertEqual(observe([{"check_id": "fmt"}]), {"compatibility_identity_mismatch"})
        for flags in [{"scope": {}}, {"required": False}, {"planned": False},
                      {"scope": dict(optional, catalog_scope="unknown")},
                      {"scope": dict(optional, investment_scope="unknown")}]:
            with self.subTest(flags=flags):
                self.assertEqual(observe([skip], **flags), {"executed_sensor_missing_from_fill"})


    def test_historical_incident_corpus_preserves_every_expected_violation(self):
        self.assertEqual([row["id"] for row in incident_evidence()], ["915", "916", "921"])


def check_integration(condition: bool, reason: str) -> None:
    if not condition:
        raise ValueError(reason)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def incident_evidence() -> list[dict]:
    """Use the retained #961 bytes and expected codes. Never grant them current credit."""
    corpus = subject.Packet(HERE.parent / "fixtures/authority-incidents")
    manifest = subject.strict_json(corpus.read("manifest.json", required=True))
    check_integration(manifest["schema"] == "ub-review.authority_incident_corpus.v1"
                      and [case["id"] for case in manifest["cases"]] == ["915", "916", "921"],
                      "incident inventory")
    results, total = [], 0
    for case in manifest["cases"]:
        for source in case["files"]:
            data = corpus.read(source["path"], required=True)
            check_integration(source["path"].startswith(case["id"] + "/") and data is not None
                              and len(data) == source["bytes"] and sha(data) == source["sha256"],
                              "incident source mismatch")
            total += len(data)
        report = subject.reconcile(corpus.root / case["id"], legacy=True)
        codes = {x["code"] for x in report["issues"] + report["observations"]}
        expected = {x["code"] for x in case["expected_violations"]}
        check_integration(report["status"] != "coherent" and report["counts"]["ledger_tasks"] is None
                          and "finalized_outcome" not in report and expected and expected <= codes,
                          f"incident {case['id']} no longer detected")
        results.append({"id": case["id"], "status": report["status"], "expected": sorted(expected),
                        "observed": sorted(codes), "sources": case["files"]})
    check_integration(total <= manifest["max_total_bytes"] <= 65536, "incident byte budget")
    return results


def snapshot_inputs(source: Path, dest: Path) -> dict[str, dict]:
    """Freeze the entire small pilot, including files needed only by the full verifier."""
    check_integration(not source.is_symlink(), "symlink packet")
    packet = subject.Packet(source)
    pending, count = [packet.root], 0
    while pending:
        current = pending.pop()
        for file in current.iterdir():
            count += 1
            check_integration(count <= 2 * subject.MAX_INPUT_FILES and not file.is_symlink(),
                              "unexpected packet entry")
            if file.is_dir():
                pending.append(file)
                continue
            name = file.relative_to(packet.root).as_posix()
            raw = packet.read(name, required=True)
            check_integration(raw is not None, "missing integration source")
            target = dest / name
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as out:
                out.write(raw)
    return packet.sources


def negative_proofs(root: Path, report: dict, foreign: dict) -> list[dict]:
    """One change at a time, after proving a byte-identical ledger round trip."""
    ledger = "task_ledger_events.ndjson"
    snapshot = "review/task_ledger_snapshot.json"
    proofs = "review/proof_receipts.json"
    gate = "review/gate_outcome.json"
    outcome = "review/finalized_outcome.json"
    manifest = "review/finalization_sources.json"
    originals = {name: (root / name).read_bytes() for name in
                 (ledger, snapshot, proofs, gate, outcome, manifest, "events.ndjson", "resolved-plan.json",
                  "review/review.json", "review/metrics.json")}
    binding = report["revision"]
    events = [(row["task_id"], row["event"]) for row in map(subject.strict_json, originals[ledger].splitlines())]
    sensor = "sensor-cargo-fmt"
    results = []

    def reject(label: str, token: str, changes: dict[str, bytes]) -> None:
        check_integration(all(raw != originals[name] for name, raw in changes.items()), "unchanged control")
        try:
            for name, raw in changes.items():
                (root / name).write_bytes(raw)
            altered = subject.reconcile(root, require_finalized=True)
        finally:
            for name in changes:
                (root / name).write_bytes(originals[name])
        observed = sorted({x["code"] for x in altered["issues"]})
        check_integration(altered["status"] == "contradictory" and token in observed
                          and "finalized_outcome" not in altered, f"{label}: expected {token}, found {observed}")
        results.append({"case": label, "expected": token, "observed": observed,
                        "changes": {path: sha(raw) for path, raw in changes.items()}})

    def reseal(rows: list, revision: dict) -> dict:
        stream, terminal = verifier._task_ledger_self_test_artifacts(rows, revision)
        return {ledger: stream, snapshot: terminal}

    check_integration(all(data == originals[key] for key, data in reseal(events, binding).items()),
                      "ledger replay differed")
    reject("foreign_revision", "stale_revision", {ledger: verifier._task_ledger_self_test_records(events, foreign)})
    reject("missing_task", "queue_sensor_without_ledger", reseal([e for e in events if e[0] != sensor], binding))
    rows = subject.strict_json(originals[proofs])
    rows.append(dict(rows[0], id="orphan-proof"))
    reject("orphan_receipt", "receipt_without_task", {proofs: subject.canonical(rows)})
    for label, event, token, copies in [
            ("duplicate_terminal", "ProcessFinished", "invalid_transition", 2),
            ("missing_release", "ResourcesReleased", "unreleased_resources", 0)]:
        positions = [i for i, (key, payload) in enumerate(events) if key == sensor and event in payload]
        check_integration(len(positions) == 1, "missing lifecycle witness")
        i = positions[0]
        changed = events[:i] + [events[i]] * copies + events[i + 1:]
        reject(label, token, {ledger: verifier._task_ledger_self_test_records(changed, binding)})
    reject("false_confirmation", "delivery_projection_mismatch",
           {gate: subject.canonical(dict(subject.strict_json(originals[gate]), delivery_result="confirmed"))})
    for key, value, token in [("delivery_result", "confirmed", "finalized_outcome_mismatch"),
                              ("ci_evidence_result", "pass", "post_join_ci_mismatch")]:
        data = subject.canonical(dict(subject.strict_json(originals[outcome]), **{key: value}))
        version = dict(subject.strict_json(originals[manifest]), outcome_sha256=sha(data))
        reject(key, token, {outcome: data, manifest: subject.canonical(version)})
    stream = list(map(subject.strict_json, originals["events.ndjson"].splitlines()))
    decision = next(i for i in reversed(range(len(stream))) if stream[i]["kind"] == "terminal_state")
    for label, replacement in [("missing_terminal_event", []), ("wrong_terminal_event",
                                [dict(stream[decision], payload=dict(stream[decision]["payload"],
                                 review_payload_status="prepared"))])]:
        rows = stream[:decision] + replacement + stream[decision + 1:]
        reject(label, "run_event_mismatch", {"events.ndjson": b"".join(map(subject.canonical, rows))})
    latest = next(row["payload"] for row in reversed(stream) if row["kind"] == "run_started")
    latest["dry_run"] = not latest["dry_run"]
    reject("wrong_execution_mode", "run_event_mismatch",
           {"events.ndjson": b"".join(map(subject.canonical, stream))})
    latest["dry_run"] = not latest["dry_run"]
    for target in ("selector", "plan_and_event"):
        name = "resolved-plan.json"
        plan = subject.strict_json(originals[name])
        changed = {}
        if target == "selector":
            plan["selectors"]["run_pass"] = "synchronize"
        else:
            plan["run_pass"] = latest["run_pass"] = "synchronize"
            changed["events.ndjson"] = b"".join(map(subject.canonical, stream))
            latest["run_pass"] = "opened"
        changed[name] = subject.canonical(plan)
        updated = subject.strict_json(originals[manifest])
        updated["run_sources"][name] = sha(changed[name])
        changed[manifest] = subject.canonical(updated)
        reject("wrong_pass_" + target, "run_pass_mismatch", changed)
    latest["run_policy_sha256"] = "f" * 64
    reject("wrong_admission_digest", "run_policy_mismatch",
           {"events.ndjson": b"".join(map(subject.canonical, stream))})
    # A model-off packet has identical CI and review facts after this
    # edit. Reseal both copies to test the admission boundary directly.
    altered = subject.strict_json(originals[manifest])
    changes = {}
    for name in ("review/review.json", "review/metrics.json"):
        item = subject.strict_json(originals[name])
        check_integration(item["mode"] == "intelligent-ci", "unexpected review mode")
        changes[name] = subject.canonical(dict(item, mode="review-byok"))
        altered["run_sources"][name] = sha(changes[name])
    changes[manifest] = subject.canonical(altered)
    reject("resealed_terminal_mode", "run_policy_mismatch", changes)
    check_integration(subject.reconcile(root, require_finalized=True) == report, "replay changed after controls")
    return results


def frozen_json(root: Path, name: str):
    return subject.strict_json((root / name).read_bytes())


def lifecycles(root: Path, report: dict) -> list[dict]:
    """Summarize all logical tasks, naming the unique command or sensor receipt of each process."""
    rows = frozen_json(root, "review/task_ledger_snapshot.json")["tasks"]
    accounting = frozen_json(root, "review/execution_accounting.json")
    index = {row["task_id"]: row for row in accounting["tasks"]}
    check_integration(len(rows) == len(index) == len(accounting["tasks"]) == report["counts"]["ledger_tasks"]
                      and {row["id"] for row in rows} == set(index), "execution inventory mismatch")
    result, references, phases = [], set(), set()
    for offset, row in enumerate(rows):
        task, times = row["id"], row["timing"]
        event = index[task]
        admitted = times.get("admitted_at") is not None
        started = times.get("process_started_at") is not None
        run, skip = row.get("execution_disposition"), row.get("non_execution_disposition")
        ref = ((row.get("receipt") or {}).get("Created") or {}).get("reference")
        check_integration(row["revision_digest"] == event["revision_digest"] == report["revision"]["digest"]
                          and (run is None) != (skip is None) and started == (run is not None)
                          and event["process_started"] is started and event.get("receipt_reference") == ref
                          and row["resources_released"] is admitted
                          and (times.get("resources_released_at") is not None) == admitted
                          and event["state"] == row["state"], "terminal task mismatch")
        if started:
            check_integration(admitted and ref and ref not in references
                              and all(times.get(name) is not None for name in
                                      ("process_finished_at", "cleanup_finished_at", "receipt_recorded_at")),
                              "non-unique or incomplete physical receipt")
            references.add(ref)
            if row["source"] == "Sensor":
                check_integration(ref == f"sensors/{task.removeprefix('sensor-')}/ub-review-sensor-status.json",
                                  "sensor receipt path")
                sensor = frozen_json(root, ref)
                check_integration(sensor["status"] == "ok" and run == "Succeeded", "missing sensor result")
                phases.add(sensor["phase"])
        result.append({"id": task, "source": row["source"], "state": row["state"],
                       "authority": event["authority"], "started": started, "disposition": run or skip,
                       "admitted": admitted, "released": row["resources_released"], "receipt": ref,
                       "process_ms": times.get("process_ms"),
                       "terminal_record": f"review/task_ledger_snapshot.json#/tasks/{offset}"})
    counts = report["counts"]
    check_integration(len(references) == accounting["physical_executions"]
                      == counts["executed_sensor_tasks"] + counts["executed_proof_command_tasks"]
                      and {"fast", "late"} <= phases, "missing physical sensor or proof")
    dispositions = {(item["source"], item["disposition"]) for item in result}
    check_integration({("Impact", "Succeeded"), ("Required", "TimedOut"), ("Required", "Unsupported"),
                       ("Required", "Succeeded"), ("Required", "DeterministicFailure")} <= dispositions,
                      "integration coverage missing")
    return result


def current_run(root: Path, expected: tuple, inventory: dict) -> tuple[dict, dict]:
    stream = io.StringIO()
    with contextlib.redirect_stdout(stream):
        code = verifier.main(["verify-bun-review-artifacts.py", "--expected-repo-kind", "rust",
                              "--require-finalized-outcome", str(root)])
    check_integration(code == 0, "full artifact verification failed")
    report = subject.reconcile(root, require_finalized=True)
    check_integration(report["status"] == "coherent" and report["authority"] == "shadow-only"
                      and report["coverage"]["task_ledger"] == "replay_verified"
                      and not any(report[key] for key in ("input_unavailable", "issues", "issues_truncated",
                                                          "observations_truncated")),
                      "incomplete or contradictory integration packet")
    outcome = report["finalized_outcome"]
    canonical = frozen_json(root, "input/revision-admission.json")["identity_canonical"]
    semantics, base, head, reviewed = expected
    check_integration(verifier._canonical_revision_sides(canonical) == (semantics, head, reviewed)
                      and outcome["base_commit"] == base and outcome["pr_head_commit"] == head
                      and outcome["revision"] == report["revision"] and outcome["current_post"] is False,
                      "packet does not match declared revision")
    action = dict(base=base, reviewed=reviewed, pr_head=head, posting="artifact-only",
                  post_outcome="skipped", model_mode="off", mode="intelligent-ci", review_mode="",
                  run_pass="opened", execution="executed")
    tokens = subject.action_outputs(report, **action)
    # Preserve the two commit roles even when candidate_head aliases both.
    errors = {}
    for key, wrong, token in (("pr_head", reviewed if head != reviewed else base, "stale_action_revision"),
                              ("reviewed", head if head != reviewed else base, "stale_action_revision"),
                              ("run_pass", "synchronize", "wrong_action_pass"),
                              ("execution", "objects_only", "wrong_action_execution"),
                              ("mode", "review-byok", "wrong_action_mode"),
                              ("review_mode", "strict", "wrong_action_mode")):
        try:
            subject.action_outputs(report, **dict(action, **{key: wrong}))
        except subject.FinalizationError as error:
            check_integration(str(error) == token, "unexpected Action rejection")
            errors["wrong_" + key] = str(error)
        else:
            raise ValueError(f"wrong Action {key} accepted")
    projection = {"tokens": dict(line.split("=", 1) for line in tokens.decode("ascii").splitlines()),
                  "sha256": sha(tokens), **errors}
    gate = frozen_json(root, "review/gate_outcome.json")
    delivery = gate["prepared_delivery"]
    check_integration(outcome["posting"] == "artifact-only" and outcome["model_mode"] == "off"
                      and outcome["review_availability"] == "disabled" and outcome["review_result"] == "not_proven"
                      and outcome["delivery_result"] == delivery["kind"] == "not_needed"
                      and delivery["sha256"] == inventory["review/github-review-skip.json"]["sha256"]
                      and outcome["ci_evidence_result"] == "not_proven"
                      and outcome["run_result"] == "evidence_unavailable", "unexpected final disposition")
    obligations = {v["id"]: v["result"] for v in outcome["obligations"]}
    required = {
        "proof-policy:bounded": {"unavailable": "timed_out"},
        "proof-policy:multiples": "satisfied",
        "proof-policy:optional-tree": {"unavailable": "unsupported"},
        "sensor:cargo-check": "satisfied", "sensor:cargo-fmt": "satisfied",
    }
    for name, expected_result in required.items():
        check_integration(obligations.get(name) == expected_result,
                          f"{name} lacks the expected disposition, inspect review/finalized_outcome.json")
    check_integration(len(obligations) == len(outcome["obligations"]) == len(required),
                      "unexpected required checks")
    proofs = frozen_json(root, "review/proof_receipts.json")
    check_integration(any(p["result"] == "discriminating" and "proof-policy:multiples" in p["requested_by"]
                          and [c["exit_code"] for c in p["commands"]] == [0, 101] for p in proofs),
                      "no discriminating repair")
    tasks = lifecycles(root, report)
    leases = frozen_json(root, "review/resource_leases.json")
    metrics = frozen_json(root, "review/metrics.json")
    check_integration(len(leases) == len(proofs) == metrics["resource_leases"] == metrics["proof_receipts"]
                      and all(item["status"] == "granted" and item["revision"] == report["revision"]
                              for item in leases)
                      and sorted(item["consumer"] for item in leases) == sorted(p["id"] for p in proofs),
                      "proof lease accounting mismatch")
    counts = dict(report["counts"], admitted_tasks=sum(t["admitted"] for t in tasks),
                  released_tasks=sum(t["released"] for t in tasks), proof_leases=len(leases),
                  worker_tasks=sum(t["source"] == "Worker" for t in tasks))
    check_integration(counts["worker_tasks"] == 0, "unexpected standalone worker")
    check_integration(all(inventory[v["path"]] == v for v in report["source_artifacts"]),
                      "reader and frozen sources differ")
    return report, {"verification": {"full_artifact": "verified", "task_replay": report["status"]},
                    "identity_canonical": canonical, "revision": report["revision"], "counts": counts,
                    "tasks": tasks, "observations": report["observations"],
                    "action_projection": projection, "prepared_delivery": delivery, "finalized_outcome": outcome,
                    "sources": [inventory[key] for key in sorted(inventory)]}


def authority_integration(source: Path, *, candidate_base: str, merge_base: str, pr_head: str,
                          merge_result: str) -> dict:
    """Verify two frozen runs. Expected revisions come from the caller, never from the packets."""
    check_integration(source.is_dir() and not source.is_symlink(), "invalid authority integration root")
    check_integration(len({candidate_base, merge_base, pr_head, merge_result}) == 4,
                      "integration requires four distinct commits")
    expected = {"candidate": ("candidate_head", candidate_base, pr_head, pr_head),
                "merge": ("merge_result", merge_base, pr_head, merge_result)}
    results, reports, sources = {}, {}, {}
    with tempfile.TemporaryDirectory(prefix="ub-review-authority-") as temporary:
        scratch = Path(temporary)
        for name, revisions in expected.items():
            root = scratch / name
            root.mkdir()
            sources[name] = snapshot_inputs(source / name, root)
            reports[name], results[name] = current_run(root, revisions, sources[name])
        # The base change is independent of the reviewed diff in this pilot.
        # Both runs must use the same exact head tree, diff, config and profile.
        def head_line(name: str) -> str:
            return results[name]["identity_canonical"].splitlines()[3]

        check_integration(head_line("candidate") == head_line("merge")
                          and reports["candidate"]["revision"] != reports["merge"]["revision"]
                          and all(sources["candidate"][key] == sources["merge"][key] for key in
                                  ("effective-config.json", "resolved-profile.json",
                                   "input/diff.patch", "input/changed-files.txt")), "unrelated integration runs")
        for name, other in (("candidate", "merge"), ("merge", "candidate")):
            results[name]["negative_controls"] = negative_proofs(scratch / name, reports[name],
                                                                  reports[other]["revision"])
    return {"schema": "ub-review.authority_integration_receipt.v1", "authority": "shadow-only",
            "verifiers": {path.name: sha(path.read_bytes()) for path in
                          (Path(__file__), Path(subject.__file__), Path(verifier.__file__),
                           HERE / "reconcile-publication-boundaries.py", HERE / "reconcile-publication-boundaries-core.py")},
            "expected": {"candidate_base": candidate_base, "merge_base": merge_base,
                         "pr_head": pr_head, "merge_result": merge_result},
            "runs": results, "incidents": incident_evidence(),
            "incident_manifest_sha256": sha((HERE.parent / "fixtures/authority-incidents/manifest.json").read_bytes())}


def integration_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Replay the frozen #962 candidate and merge pair offline.")
    parser.add_argument("--authority-integration", type=Path, required=True, metavar="PAIR")
    for option in ("candidate-base", "merge-base", "pr-head", "merge-result"):
        parser.add_argument("--" + option, required=True)
    options = vars(parser.parse_args(argv))
    try:
        result = authority_integration(options.pop("authority_integration"), **options)
    except (KeyError, ValueError, TypeError, IndexError, OSError, RecursionError) as error:
        print(f"authority-integration: {error}", file=sys.stderr)
        return 1
    sys.stdout.buffer.write(subject.canonical(result))
    return 0


if __name__ == "__main__":
    if any(arg.partition("=")[0] == "--authority-integration" for arg in sys.argv[1:]):
        raise SystemExit(integration_main(sys.argv[1:]))
    unittest.main()
