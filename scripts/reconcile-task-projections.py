#!/usr/bin/env python3
"""Read-only, bounded cross-projection verification for TaskLedger shadow packets.

The existing artifact verifier owns revision and event replay. This command
compares its verified ledger with the existing output planes; it neither
executes work nor changes a CI, review, publication, or scheduling decision.
"""
from __future__ import annotations

import argparse
import codecs
import contextlib
import datetime
import functools
import hashlib
import importlib.util
import io
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import sys
import tempfile
from typing import Any

SCHEMA = "ub-review.task_projection_reconciliation.v1"
MAX_FILE_BYTES = 4 * 1024 * 1024
MAX_INPUT_BYTES = 32 * 1024 * 1024
MAX_INPUT_FILES = 256
MAX_ROWS = 16384
MAX_ISSUES = 256
MAX_REPORT_BYTES = 512 * 1024
REPORT_PATH = "review/task_projection_reconciliation.json"


def canonical(value: Any) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":"),
                       ensure_ascii=False, allow_nan=False) + "\n").encode("utf-8")


def unique_object(pairs: list[tuple[str, Any]]) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def strict_json(data: bytes) -> Any:
    def reject_constant(value: str) -> None:
        raise ValueError("non-finite JSON number")
    def finite_float(value: str) -> float:
        parsed = float(value)
        if not math.isfinite(parsed):
            raise ValueError("non-finite JSON number")
        return parsed

    return json.loads(data, object_pairs_hook=unique_object, parse_float=finite_float,
                      parse_constant=reject_constant)


@functools.lru_cache(maxsize=2)
def verifier_module(*, publication: bool = False) -> Any:
    name = "reconcile-publication-boundaries.py" if publication else "verify-bun-review-artifacts.py"
    path = Path(__file__).with_name(name)
    spec = importlib.util.spec_from_file_location(path.stem, path)
    if spec is None or spec.loader is None:
        raise RuntimeError("canonical packet verifier unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def label(value: Any) -> str:
    """Bound identifiers; never copy command output, prompts, or free-form reasons."""
    if not isinstance(value, str):
        return "invalid-identity"
    safe = "".join(c if c.isprintable() else "?" for c in value)
    if len(safe) <= 120:
        return safe
    return safe[:96] + "~" + hashlib.sha256(value.encode()).hexdigest()[:16]


def integer(value: Any, bits: int = 64) -> bool:
    return type(value) is int and 0 <= value <= (1 << bits) - 1


def proof_result_consistent(proof: dict, kind: str) -> bool:
    """Check aggregate claims against the command sides that produced them."""
    commands = proof.get("commands")
    if not isinstance(commands, list) or not commands or any(not isinstance(c, dict) for c in commands):
        return False
    sides = {c.get("side"): c.get("status") for c in commands if isinstance(c.get("side"), str)}
    if len(sides) != len(commands) or "head" not in sides:
        return False
    head, result = sides["head"], proof.get("result")
    if (not isinstance(result, str) or not isinstance(proof.get("kind"), str)
            or any(not isinstance(status, str) or status not in {"passed", "failed", "timed_out", "skipped"}
                   for status in sides.values())):
        return False
    if kind == "worker":
        if (proof.get("test_patch_mode") != "head-only"
                or set(sides) != {"head", "nightly-preflight"}):
            return False
        if result == "skipped_unresolved":
            return head == "skipped"
        expected = ("sanitizer_ub_detected"
                    if head == "failed" and proof.get("kind") == "sanitizer-witness"
                    else head)
        return result == expected
    if proof.get("kind") not in {"focused-head", "focused-build", "focused-red-green"}:
        return False
    if result in {"terminated_without_exit_code", "test_execution_unproven"}:
        if (list(sides) not in (["head"], ["head", "base-plus-tests"])
                or (len(sides) == 2 and (head != "passed" or proof.get("kind") != "focused-red-green"
                                         or proof.get("test_patch_mode") != "base-plus-tests"))):
            return False
        if result == "terminated_without_exit_code":
            return commands[-1]["status"] == "failed" and commands[-1].get("exit_code") is None
        return (proof["kind"] != "focused-build" and all(
            isinstance(c.get("command"), str) and isinstance(c.get("env"), dict)
            and verifier_module().cargo_test_argv(c)[:2] == ["cargo", "test"]
            and c["env"] == commands[0]["env"] and c["command"] == commands[0]["command"]
            and c["status"] in {"passed", "failed"}
            and type(c.get("exit_code")) is int and c.get("timed_out") is False for c in commands))
    if head != "passed":
        expected = {"failed": {"head_failed"}, "timed_out": {"timed_out"},
                    "skipped": {"skipped_profile", "skipped_budget"}}.get(head, set())
        return set(sides) == {"head"} and result in expected
    if proof.get("kind") in {"focused-head", "focused-build"}:
        return proof.get("test_patch_mode") == "head-only" and set(sides) == {"head"} and result == "head_passed"
    if proof.get("test_patch_mode") != "base-plus-tests" or set(sides) != {"head", "base-plus-tests"}:
        return False
    expected = {"failed": {"discriminating"}, "passed": {"non_discriminating"},
                "timed_out": {"timed_out"}, "skipped": {"skipped_profile", "base_patch_failed"}}
    return result in expected.get(sides["base-plus-tests"], set())


class PacketError(ValueError):
    pass


class Packet:
    def __init__(self, root: Path):
        self.root = root.resolve(strict=True)
        if not self.root.is_dir():
            raise PacketError("packet root is not a directory")
        self.sources: dict[str, dict] = {}
        self.raw: dict[str, bytes | None] = {}
        self.total = 0
        self.issues: set[tuple[str, str, str]] = set()
        self.overflow = False
        self.observations_overflow = False
        self.input_unavailable = False
        self.coverage: dict[str, str] = {}
        self.observations: set[tuple[str, str, str]] = set()

    def issue(self, code: str, path: str, identity: str = "") -> None:
        row = (code, label(path), label(identity))
        if row in self.issues:
            return
        if len(self.issues) < MAX_ISSUES:
            self.issues.add(row)
        else:
            self.overflow = True

    def observe(self, code: str, path: str, identity: str = "") -> None:
        row = (code, label(path), label(identity))
        if row in self.observations:
            return
        if len(self.observations) < MAX_ISSUES:
            self.observations.add(row)
        else:
            self.observations_overflow = True

    def path(self, name: str) -> Path:
        rel = PurePosixPath(name)
        if (not name or rel.is_absolute() or ".." in rel.parts or "\\" in name
                or str(rel) != name or "\x00" in name):
            raise PacketError("unsafe packet path")
        target = self.root
        for part in rel.parts:
            target = target / part
            if target.is_symlink():
                raise PacketError("symlink packet input")
        return target

    def read(self, name: str, required: bool = False) -> bytes | None:
        if name in self.raw:
            data = self.raw[name]
            if data is None and required:
                self.issue("missing_projection", name)
            return data
        if len(self.raw) >= MAX_INPUT_FILES:
            raise PacketError("input file budget exceeded")
        self.raw[name] = None
        path = self.path(name)
        if not path.exists():
            self.raw[name] = None
            self.coverage[name] = "unavailable"
            if required:
                self.issue("missing_projection", name)
            return None
        if not path.is_file():
            raise PacketError("packet input is not a regular file")
        remaining = MAX_INPUT_BYTES - self.total
        if remaining <= 0:
            raise PacketError("input byte budget exceeded")
        with path.open("rb") as stream:
            data = stream.read(min(MAX_FILE_BYTES, remaining) + 1)
        self.total += len(data)
        if len(data) > MAX_FILE_BYTES or self.total > MAX_INPUT_BYTES:
            raise PacketError("input byte budget exceeded")
        self.raw[name] = data
        self.sources[name] = {"path": name, "bytes": len(data),
                              "sha256": hashlib.sha256(data).hexdigest()}
        self.coverage[name] = "read"
        return data

    def load(self, name: str, shape: type, schema: str | None = None,
             required: bool = False) -> Any:
        try:
            data = self.read(name, required)
            if data is None:
                return None
            value = strict_json(data)
            if not isinstance(value, shape):
                raise PacketError("wrong JSON shape")
            if schema is not None and value.get("schema") != schema:
                raise PacketError("unsupported schema")
            return value
        except (OSError, ValueError, RecursionError):
            self.coverage[name] = "invalid"
            self.input_unavailable = True
            self.issue("invalid_projection", name)
            return None

    def rows(self, document: Any, path: str, key: str | None = None) -> list[dict]:
        if document is None:
            return []
        if key is not None and not isinstance(document, dict):
            self.input_unavailable = True
            self.issue("invalid_projection_rows", path, key)
            return []
        value = document.get(key) if key is not None else document
        if (not isinstance(value, list) or len(value) > MAX_ROWS
                or any(not isinstance(row, dict) for row in value)):
            self.input_unavailable = True
            self.issue("invalid_projection_rows", path, key or "rows")
            return []
        return value

    def strings(self, document: Any, path: str, key: str) -> list[str]:
        if not isinstance(document, dict):
            self.input_unavailable = True
            self.issue("invalid_projection_rows", path, key)
            return []
        value = document.get(key)
        if (not isinstance(value, list) or len(value) > MAX_ROWS
                or any(not isinstance(row, str) for row in value)):
            self.input_unavailable = True
            self.issue("invalid_projection_rows", path, key)
            return []
        return value

    def mapping(self, document: Any, path: str, key: str,
                identity: str = "") -> dict:
        if not isinstance(document, dict):
            self.input_unavailable = True
            self.issue("invalid_projection_object", path, identity or key)
            return {}
        value = document.get(key)
        if value is None:
            return {}
        if not isinstance(value, dict):
            self.input_unavailable = True
            self.issue("invalid_projection_object", path, identity or key)
            return {}
        return value

    def lease_quantities(self, lease: dict, path: str,
                         identity: str = "") -> dict[str, int] | None:
        quantities = {}
        for key in ("cpu", "memory_mb", "disk_mb", "timeout_sec"):
            value = lease.get(key)
            # ResourceLease and ProofTaskLease use u32 CPU and u64 quantities.
            if not integer(value) or (key == "cpu" and value > (1 << 32) - 1):
                self.input_unavailable = True
                self.issue("invalid_lease_quantity", path, f"{label(identity)}:{key}")
            else:
                quantities[key] = value
        return quantities if len(quantities) == 4 else None

    def index(self, rows: list[dict], path: str, key: str = "id") -> dict[str, dict]:
        result = {}
        for row in rows:
            identity = row.get(key)
            if not isinstance(identity, str) or not identity.strip():
                self.issue("invalid_identity", path)
            elif identity in result:
                self.issue("duplicate_identity", path, identity)
            else:
                result[identity] = row
        return result


def observe_capacity_deferrals(packet: Packet, gate: dict, path: str, request_ids: set[str]) -> None:
    """Point to the gate's reported reason without rerunning planner admission."""
    accounting = gate.get("planner_required_proofs")
    tasks = accounting.get("unproven_tasks") if isinstance(accounting, dict) else None
    if not request_ids or not isinstance(tasks, list) or len(tasks) > MAX_ROWS:
        return
    for index, task in enumerate(tasks):
        if (not isinstance(task, dict) or not isinstance(task.get("task_id"), str)
                or not task["task_id"].strip() or task.get("status") != "deferred_by_safe_wind_down"
                or task.get("reason") != "proof task capacity is exhausted"):
            continue
        linked = task.get("request_ids")
        if not isinstance(linked, list) or len(linked) > MAX_ROWS:
            continue
        for identity in linked:
            if isinstance(identity, str) and identity in request_ids:
                packet.observe("required_request_reported_capacity_deferral",
                               f"{path}#/planner_required_proofs/unproven_tasks/{index}", identity)


def capture_validation(packet: Packet, path: str, operation: Any,
                       fallback: str = "ledger_integrity") -> Any:
    # Existing fail() uses SystemExit. Keep its untrusted diagnostic prose out
    # of the public receipt; retain only a bounded, stable diagnostic code.
    output = io.StringIO()
    try:
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            return operation()
    except (SystemExit, ValueError, OSError, KeyError, TypeError, AttributeError, RecursionError):
        found = re.search(r"\[([a-z_]+)\]", output.getvalue())
        packet.issue(found.group(1) if found else fallback, path)
        return None


def worker_revision_binding(packet: Packet, verifier: Any,
                            proof: Any, lease: Any) -> dict | None:
    """Join worker output to its published revision evidence without inventing admission."""
    if not isinstance(proof, dict) or not isinstance(lease, dict):
        return None
    proof_revision = proof.get("revision")
    lease_revision = lease.get("revision")
    proof_valid = capture_validation(
        packet,
        "proof_receipt.json",
        lambda: (verifier._require_revision_ref(proof_revision, "worker proof"), True)[1],
    )
    lease_valid = capture_validation(
        packet,
        "resource_lease.json",
        lambda: (verifier._require_revision_ref(lease_revision, "worker lease"), True)[1],
    )
    if proof_valid is None or lease_valid is None:
        return None
    if proof_revision != lease_revision:
        packet.issue("worker_revision_mismatch", "resource_lease.json")
        return None
    reviewed_commit = proof_revision.get("reviewed_commit")
    if (not isinstance(reviewed_commit, str)
            or re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", reviewed_commit) is None
            or proof.get("head") != reviewed_commit):
        packet.issue("worker_revision_head_mismatch", "proof_receipt.json",
                     proof.get("id", ""))
        return None
    proof_id = proof.get("id")
    if not isinstance(proof_id, str) or not proof_id.strip() or lease.get("consumer") != proof_id:
        packet.issue("worker_revision_lease_identity_mismatch", "resource_lease.json",
                     proof_id or "")
        return None
    packet.coverage["worker_revision_binding"] = "proof_receipt_resource_lease_join"
    packet.coverage["input/revision-admission.json"] = "not_published_by_worker"
    # The canonical ledger serializer preserves RevisionRef field order.
    return {
        "digest": proof_revision["digest"],
        "semantics": proof_revision["semantics"],
        "reviewed_commit": proof_revision["reviewed_commit"],
    }


# Current #957 packets retain the planner copies for migration diagnostics.
# They do not own the terminal disposition of a task.
QUEUE_PLAN = "work_queue_plan.json"
QUEUE = "work_queue_terminal.json"
QUEUE_EVENTS = "work_events_terminal.ndjson"
PORTFOLIO_PLAN = "review/proof_portfolio_plan.json"
PORTFOLIO = "review/proof_portfolio_terminal.json"
ACCOUNTING = "review/execution_accounting.json"
PROOFS = "review/proof_receipts.json"


def same(left: Any, right: Any) -> bool:
    """JSON equality must distinguish false, 0, and 0.0."""
    return canonical(left) == canonical(right)


def lines(packet: Packet, path: str, required: bool = True) -> list[dict]:
    try:
        data = packet.read(path, required)
        if data is None:
            return []
        rows = []
        for line in io.BytesIO(data):
            if not line.strip():
                continue
            if len(rows) >= MAX_ROWS:
                raise PacketError("line budget exceeded")
            row = strict_json(line)
            if not isinstance(row, dict):
                raise PacketError("non-object row")
            rows.append(row)
        return rows
    except (OSError, ValueError, RecursionError):
        packet.input_unavailable = True
        packet.issue("invalid_projection", path)
        return []


def stamp(packet: Packet, document: dict, path: str, key: str, source: str) -> None:
    if (document.get(key) != source or source not in packet.sources
            or document.get(key + "_sha256") != packet.sources[source]["sha256"]):
        packet.issue("projection_source_mismatch", path, source)


def terminal_queue(packet: Packet, plan: dict, document: dict, queue: dict,
                   proofs: dict, sensors: dict) -> dict[str, list[str]]:
    """Rebuild task/request joins. Never resolve a path supplied by a receipt."""
    stamp(packet, document, QUEUE, "source_plan", QUEUE_PLAN)
    planned = packet.index(packet.rows(plan, QUEUE_PLAN, "tasks"), QUEUE_PLAN)
    plan_events = [{"schema": "ub-review.work_event.v1", "kind": "task_planned", "task_id": identity,
                    "task_kind": task.get("kind"), **{k: task.get(k) for k in
                     ("source", "packet_policy", "deadline_sec", "consumers", "gate_policy", "status",
                      "initial_packet_status", "receipt_path")}} for identity, task in planned.items()]
    compare_rows(packet, "work_events_plan.ndjson", plan_events)
    proof_tasks = {k for k, v in planned.items() if v.get("kind") != "sensor"}
    catalog = "proof_tasks.ndjson"
    catalog_rows = packet.index(lines(packet, catalog, bool(proof_tasks)), catalog)
    requests = {}
    for identity, row in catalog_rows.items():
        ids = packet.strings(row, catalog, "request_ids")
        if row.get("schema") != "ub-review.proof_task.v1" or any(not r.strip() for r in ids):
            packet.issue("invalid_planner_task", catalog, identity)
        task = planned.get(identity, {})
        for key in ("id", "kind", "source", "priority", "packet_policy", "deadline_sec", "consumers",
                    "gate_policy", "lease", "status"):
            if key not in row or not same(row[key], task.get(key)):
                packet.issue("planner_task_mismatch", catalog, f"{identity}:{key}")
        requests[identity] = sorted(set(ids))
    if set(requests) != proof_tasks:
        packet.issue("planner_task_inventory", catalog)

    source_paths = {PROOFS} if proofs else set()
    links: dict[str, set[str]] = {}
    for pid, proof in proofs.items():
        for request in proof.get("request_ids", []):
            if not request.strip():
                packet.issue("invalid_proof_attribution", PROOFS, pid)
            links.setdefault(request, set()).add(pid)
    expected = {}
    owners = set()
    sensor_paths = set()
    for identity, task in planned.items():
        kind, status = task.get("kind"), task.get("status")
        sensor = kind == "sensor"
        if (task.get("schema") != "ub-review.work_queue_task.v1"
                or kind not in ("sensor", "focused-test", "focused-build")
                or task.get("source") != ("tool-registry" if sensor else "proof-planner")
                or status not in (("planned", "skipped") if sensor else ("planned", "deferred_by_budget"))):
            packet.issue("invalid_plan_task", QUEUE_PLAN, identity)
        row = {k: task[k] for k in ("id", "kind", "source", "receipt_path", "task_path")
               if isinstance(task.get(k), str)}
        row.update(plan_status=status, plan_task=task, request_ids=[], receipt_ids=[])
        if sensor:
            name = identity.removeprefix("sensor-")
            path = f"sensors/{name}/ub-review-sensor-status.json"
            sensor_paths.add(path)
            receipt = sensors.get(path)
            if (not name or not identity.startswith("sensor-") or row.get("receipt_path") != path
                    or not receipt or receipt.get("sensor") != name):
                packet.issue("sensor_plan_receipt_mismatch", QUEUE_PLAN, identity)
            if status == "skipped":
                row.update(status="skipped", reason="sensor was not selected by the immutable plan")
                if receipt and receipt.get("status") != "skipped":
                    packet.issue("unplanned_sensor_execution", path, identity)
            elif receipt:
                source_paths.add(path)
                row.update(status=receipt.get("status"), reason=receipt.get("reason"))
            else:
                row.update(status="missing_receipt", reason="planned sensor produced no terminal status receipt")
        else:
            task_requests = requests.get(identity, [])
            row["request_ids"] = task_requests
            matches = {}
            if identity in proofs:
                matches[identity] = "task_identity"
            for request in task_requests:
                for pid in links.get(request, ()):
                    matches[pid] = "request_and_task_identity" if pid == identity else "request_identity"
            ids = sorted(matches)
            if owners.intersection(ids):
                packet.issue("ambiguous_queue_receipt", QUEUE, identity)
            owners.update(ids)
            if not matches:
                if status == "planned":
                    row.update(status="not_executed",
                               reason="planned proof task has no terminal receipt joined by request or task identity")
                else:
                    row.update(status=status, reason="proof task retained its terminal planner disposition")
            else:
                outcomes = [proofs[k].get("result") for k in ids]
                disposition = (outcomes[0] if all(v == outcomes[0] for v in outcomes)
                               else "multiple_terminal_receipts")
                reason = "; ".join(f"{k}={proofs[k].get('result')} join={matches[k]}" for k in ids)
                row.update(receipt_ids=ids, status=disposition, reason=reason)
        expected[identity] = row

    for path in sorted(set(sensors) - sensor_paths):
        packet.issue("orphan_sensor_receipt", path)
    for pid in sorted(set(proofs) - owners):
        proof = proofs[pid]
        if pid in expected:
            packet.issue("ambiguous_queue_receipt", QUEUE, pid)
        expected[pid] = {"id": pid, "kind": proof.get("kind"), "source": "proof-receipt",
                         "status": proof.get("result"), "reason": proof.get("reason"),
                         "request_ids": sorted(set(proof.get("request_ids", []))), "receipt_ids": [pid],
                         "receipt_path": f"{PROOFS}#{pid}"}

    if list(queue) != sorted(expected) or document.get("source_receipts") != sorted(source_paths):
        packet.issue("terminal_queue_inventory", QUEUE)
    for identity, row in expected.items():
        if not same(queue.get(identity), row):
            packet.issue("terminal_queue_task_mismatch", QUEUE, identity)
    events = lines(packet, QUEUE_EVENTS)
    packet.index(events, QUEUE_EVENTS, "task_id")
    projected = [{"schema": "ub-review.work_event_terminal.v1", "kind": "task_terminal_projected",
                  "task_id": identity, "task_kind": row.get("kind"),
                  **{key: row.get(key) for key in ("source", "status", "reason", "request_ids", "receipt_ids")}}
                 for identity, row in sorted(expected.items())]
    if not same(events, projected):
        packet.issue("terminal_queue_event_mismatch", QUEUE_EVENTS)
    return requests


def terminal_portfolio(packet: Packet, binding: dict | None, document: dict,
                       receipts: list[dict], planner: dict) -> tuple[dict, dict]:
    """Fold every broker round. Only a producing round owns execution authority."""
    plan = packet.load(PORTFOLIO_PLAN, dict, "ub-review.proof_portfolio_plan.v1", True) or {}
    stamp(packet, document, PORTFOLIO, "source_plan", PORTFOLIO_PLAN)
    stamp(packet, document, PORTFOLIO, "source_receipts", PROOFS)
    for path, doc in [(PORTFOLIO, document), (PORTFOLIO_PLAN, plan)]:
        if binding is None or doc.get("revision") != binding:
            packet.issue("portfolio_revision_mismatch", path)
    if not same(plan.get("planner_request_ids"), planner):
        packet.issue("portfolio_planner_requests_mismatch", PORTFOLIO_PLAN)
    folded: dict[str, dict] = {}
    producers: dict[str, int] = {}
    candidate_versions: dict[tuple[str, int], dict] = {}
    decisions: dict[str, dict] = {}
    claimed: set[str] = set()
    for index, history in enumerate(packet.rows(plan, PORTFOLIO_PLAN, "rounds")):
        if history.get("phase") not in ("seeded-required", "initial-impact", "seeded-request",
                                        "model-request", "follow-up"):
            packet.issue("invalid_broker_phase", PORTFOLIO_PLAN, str(index))
        current = packet.index(packet.rows(history, PORTFOLIO_PLAN, "candidates"), PORTFOLIO_PLAN)
        choices = packet.index(packet.rows(history, PORTFOLIO_PLAN, "decisions"), PORTFOLIO_PLAN, "task_id")
        if set(current) != set(choices):
            packet.issue("portfolio_decision_inventory", PORTFOLIO_PLAN, str(index))
        for identity, task in current.items():
            candidate_versions[identity, index] = task
            kind = task.get("kind")
            row = folded.setdefault(identity, {"id": identity, "kind": kind, "rounds": [],
                                              "request_ids": set(), "shared_evidence_ids": set(),
                                              "receipt_state": "no_receipt"})
            ids = packet.strings(task, PORTFOLIO_PLAN, "request_ids")
            if (kind not in ("focused-build", "focused-head", "focused-red-green")
                    or kind != row["kind"] or type(task.get("required")) is not bool
                    or any(not v.strip() for v in ids)):
                packet.issue("invalid_portfolio_candidate", PORTFOLIO_PLAN, identity)
            row["rounds"].append(index)
            row["request_ids"].update(ids)
            choice = choices.get(identity, {})
            decisions[identity] = choice
            if any(not same(choice.get(key), task.get(key))
                   for key in ("kind", "required", "request_ids", "estimated_cost_sec")):
                packet.issue("portfolio_decision_mismatch", PORTFOLIO_PLAN, identity)
            links = packet.strings(choice, PORTFOLIO_PLAN, "receipt_ids")
            status = choice.get("status")
            if status == "answered_by_existing_receipt":
                if links != [identity]:
                    packet.issue("ambiguous_portfolio_receipt", PORTFOLIO_PLAN, identity)
                claimed.add(identity)
            elif status == "satisfied_by_existing_evidence":
                if (not links or identity in links or any(not link.strip() for link in links)
                        or len(links) != len(set(links))):
                    packet.issue("invalid_shared_evidence", PORTFOLIO_PLAN, identity)
                row["shared_evidence_ids"].update(links)
                claimed.update(links)
            elif (links or status not in ("selected", "declined_for_box_capacity",
                                          "deferred_by_safe_wind_down", "declined_for_higher_value_proof")):
                packet.issue("invalid_portfolio_disposition", PORTFOLIO_PLAN, identity)
        for identity in packet.strings(history, PORTFOLIO_PLAN, "produced_receipt_ids"):
            if not identity.strip() or identity in producers:
                packet.issue("duplicate_portfolio_producer", PORTFOLIO_PLAN, identity)
            producers[identity] = index
            claimed.add(identity)

    linked = []
    for source_index, receipt in enumerate(receipts):
        identity = receipt["id"]
        producer = producers.get(identity)
        aggregate = folded.get(identity)
        link = {key: receipt.get(key) for key in ("id", "kind", "result", "request_ids")}
        link["source_index"] = source_index
        if producer is not None:
            link["round"] = producer
        if aggregate is not None:
            if (aggregate["kind"] != receipt.get("kind")
                    or (producer is not None and producer not in aggregate["rounds"])):
                packet.issue("receipt_producer_mismatch", PORTFOLIO, identity)
            link["candidate_id"] = identity
            aggregate["receipt_state"] = "receipt_recorded"
        if (producer is None or aggregate is None) and any(
                cmd.get("status") in ("passed", "failed", "timed_out")
                for cmd in packet.rows(receipt, PROOFS, "commands")):
            packet.issue("executed_proof_missing_from_portfolio", PORTFOLIO, identity)
        linked.append(link)
        claimed.discard(identity)
    candidates = {}
    for identity, aggregate in sorted(folded.items()):
        aggregate["request_ids"] = sorted(aggregate["request_ids"].union(planner.get(identity, ())))
        aggregate["shared_evidence_ids"] = sorted(aggregate["shared_evidence_ids"])
        if identity in claimed:
            aggregate["receipt_state"] = "missing_receipt"
        producer = producers.get(identity, aggregate["rounds"][-1])
        candidates[identity] = candidate_versions.get((identity, producer), {})
    rows = packet.rows(document, PORTFOLIO, "candidates")
    packet.index(rows, PORTFOLIO)
    if not same(rows, [folded[k] for k in sorted(folded)]):
        packet.issue("terminal_candidate_projection_mismatch", PORTFOLIO)
    if not same(document.get("receipts"), linked):
        packet.issue("terminal_receipt_projection_mismatch", PORTFOLIO)
    if claimed or document.get("missing_receipt_ids") != sorted(claimed):
        packet.issue("terminal_portfolio_missing_receipts", PORTFOLIO)
    return candidates, decisions


def authority(packet: Packet, task: dict) -> str | None:
    roles = {("Required", "GateCritical"): "Required", ("Optional", "ClaimDirected"): "Detective",
             ("Optional", "Advisory"): "Advisory", ("Optional", "Telemetry"): "Diagnostic"}
    consumers = packet.rows(task, "review/task_ledger_snapshot.json", "consumers")
    pairs = [(c.get("requirement"), c.get("value")) for c in consumers]
    if pairs and all(isinstance(v, str) for v in pairs[0]) and all(pair == pairs[0] for pair in pairs):
        if pairs[0] in roles:
            return roles[pairs[0]]
    packet.issue("inconsistent_task_authority", ACCOUNTING, task.get("id", ""))
    return None


def proof_evidence(packet: Packet, verifier: Any, binding: dict | None,
                   admission: dict | None, proof: dict) -> bool:
    """Use the ordinary verifier's case oracle on bounded, canonical inputs."""
    identity = proof["id"]
    ok = True
    # Symbolic display labels never replace the immutable revision reference.
    head = proof.get("head")
    if (isinstance(head, str) and re.fullmatch(r"[0-9a-fA-F]{40}|[0-9a-fA-F]{64}", head)
            and head != (binding or {}).get("reviewed_commit")):
        packet.issue("proof_head_mismatch", PROOFS, identity)
        ok = False
    base = proof.get("base")
    canonical_identity = (admission or {}).get("identity_canonical")
    if (isinstance(base, str) and re.fullmatch(r"[0-9a-fA-F]{40}|[0-9a-fA-F]{64}", base)
            and (not isinstance(canonical_identity, str) or f"\nbase={base} " not in canonical_identity)):
        packet.issue("proof_base_mismatch", PROOFS, identity)
        ok = False
    commands = packet.rows(proof, PROOFS, "commands")
    if not commands or any(token in identity for token in ("/", "\\", "\0", ":")) or identity in (".", ".."):
        packet.issue("invalid_proof_execution_evidence", PROOFS, identity)
        return False
    ready = True
    for command in commands:
        side = command.get("side")
        if side not in ("head", "base-plus-tests"):
            ready = False
            continue
        for stream in ("stdout", "stderr"):
            relative = f"proof/{identity}/{side}/{stream}.txt"
            supplied = command.get(stream)
            if not isinstance(supplied, str) or supplied.replace("\\", "/") != relative:
                ready = False
                continue
            try:
                if packet.read(relative, True) is None:
                    ready = False
            except (OSError, ValueError):
                packet.input_unavailable = True
                ready = False
    if not ready:
        packet.issue("invalid_proof_execution_evidence", PROOFS, identity)
        return False
    def verify() -> bool:
        # The verifier requires every bound file. An ordinary comparison
        # with unchanged tests also checks that no patch was supplied.
        verifier.require_proof_receipt_schema(packet.root, proof, read_extra=packet.read)
        return True

    valid = capture_validation(packet, PROOFS, verify, "invalid_proof_execution_evidence")
    return ok and valid is True


def accounting(packet: Packet, binding: dict | None, verifier: Any, ledger: dict,
               commands: dict, sensors: dict, planned: dict) -> None:
    """Recompute entries from the replayed ledger and actual source rows."""
    marker = packet.load(ACCOUNTING, dict, "ub-review.execution_accounting.v1", True) or {}
    if (binding is None or marker.get("revision") != binding or marker.get("authority") != "shadow-only"
            or marker.get("scope") != "sensor_attempts_and_proof_commands_v1"):
        packet.issue("accounting_contract_mismatch", ACCOUNTING)
    raw_tasks = packet.rows(marker, ACCOUNTING, "tasks")
    entries = packet.index(raw_tasks, ACCOUNTING, "task_id")
    if list(entries) != list(ledger):
        packet.issue("accounting_task_inventory", ACCOUNTING)
    sources = {PORTFOLIO_PLAN, PORTFOLIO, PROOFS, "task_ledger_events.ndjson",
               "review/task_ledger_snapshot.json", *sensors}
    digests = {name: packet.sources[name]["sha256"] for name in sources if name in packet.sources}
    if set(digests) != sources or marker.get("source_sha256") != digests:
        packet.issue("accounting_source_mismatch", ACCOUNTING)

    source_plan = packet.load("plan.json", dict, required=True)
    names = packet.index(packet.rows(source_plan, "plan.json", "sensors"), "plan.json")
    if {"sensor-" + name for name in names} != {k for k, row in planned.items() if row.get("kind") == "sensor"}:
        packet.issue("sensor_plan_inventory", "plan.json")
    rows = {}

    def observation(identity: str, path: str, raw: dict) -> dict:
        if identity in rows:
            packet.issue("duplicate_execution_identity", path, identity)
        observed = {"path": path, **{k: raw.get(k) for k in
                    ("status", "reason", "duration_ms", "timed_out", "exit_code")}}
        if (not integer(observed["duration_ms"], 128) or type(observed["timed_out"]) is not bool
                or not isinstance(observed["reason"], str) or not observed["reason"].strip()
                or (observed["exit_code"] is not None and type(observed["exit_code"]) is not int)):
            packet.issue("invalid_observation", path, identity)
        rows[identity] = observed
        return observed

    for path, sensor in sensors.items():
        name = sensor.get("sensor")
        if not isinstance(name, str) or path != f"sensors/{name}/ub-review-sensor-status.json":
            packet.issue("receipt_task_identity_mismatch", path)
            continue
        identity = "sensor-" + name
        owner = names.get(name, {})
        row = planned.get(identity, {})
        if (type(owner.get("run")) is not bool or owner["run"] != (row.get("status") == "planned")
                or type(sensor.get("required")) is not bool or owner.get("required") is not sensor.get("required")):
            packet.issue("sensor_plan_mismatch", path, identity)
        timeout, disk = owner.get("timeout_sec"), owner.get("artifact_budget_mb")
        selected = owner.get("run") is True
        deadline = timeout if selected else 0
        expected_lease = {"cpu": int(selected), "memory_mb": 0, "disk_mb": disk,
                          "timeout_sec": deadline, "network": False}
        if (not integer(timeout) or not integer(disk) or not same(sensor.get("timeout_sec"), timeout)
                or not same(row.get("deadline_sec"), deadline) or not same(row.get("lease"), expected_lease)):
            packet.issue("sensor_limit_mismatch", path, identity)
        # SensorPlan and work_queue.rs use a per-command timeout. The ledger
        # accounts for the adapter's maximum subprocess count, even on skips.
        task = ledger.get(identity)
        if task is not None:
            multiplier = {"tokmd": 6, "ripr": 2}.get(name, 1)
            if not integer(timeout) or not same(task.get("limits"), {"timeout_ceiling_ms": timeout * 1000 * multiplier}):
                packet.issue("sensor_ledger_limit_mismatch", path, identity)
            required, gated = owner.get("required") is True, owner.get("gate") is not None
            policy = ("gate-required" if required else "trust-affecting" if gated else
                      "review-context" if selected else "artifact-only")
            value = "GateCritical" if required else "ClaimDirected" if gated else "Telemetry"
            consumers = [{"id": c, "requirement": "Required" if required else "Optional", "value": value}
                         for c in packet.strings(row, QUEUE_PLAN, "consumers")]
            if row.get("gate_policy") != policy or not same(task.get("consumers"), consumers):
                packet.issue("sensor_consumer_mismatch", path, identity)
        observation(identity, path, sensor)
    for path, (proof, command) in commands.items():
        identity = ("proof-command-" + verifier.sanitize_artifact_name(proof["id"])
                    + "-" + verifier.sanitize_artifact_name(command["side"]))
        row = observation(identity, path, command)
        row["proof"] = {"receipt_id": proof["id"], "kind": proof.get("kind"),
                        "result": proof.get("result"), "side": command["side"]}

    starts = 0
    for identity, task in ledger.items():
        timing = packet.mapping(task, ACCOUNTING, "timing", identity)
        started = timing.get("process_started_at") is not None
        starts += int(started)
        receipt = packet.mapping(task, ACCOUNTING, "receipt", identity)
        reference = packet.mapping(receipt, ACCOUNTING, "Created", identity).get("reference")
        state = packet.mapping(task, ACCOUNTING, "state", identity)
        row = rows.pop(identity, None)
        role = authority(packet, task)
        sensor = task.get("source") == "Sensor"
        if sensor and (names.get(identity.removeprefix("sensor-"), {}).get("required") is not (role == "Required")):
            packet.issue("sensor_authority_mismatch", ACCOUNTING, identity)
        if row and sensor == ("proof" in row):
            packet.issue("observation_kind_mismatch", ACCOUNTING, identity)
        if "ResourcesReleased" in state:
            disposition = state["ResourcesReleased"]
            allowed = {"Succeeded": ("ok" if sensor else "passed",), "DeterministicFailure": ("failed",),
                       "SetupFailed": ("missing", "failed") if sensor else ("skipped",),
                       "TimedOut": ("timed_out",), "Cancelled": () if sensor else ("skipped",)}
            if (not task.get("resources_released") or task.get("execution_disposition") != disposition
                    or (disposition in ("Succeeded", "DeterministicFailure") and not started)
                    or (disposition == "SetupFailed" and started)):
                packet.issue("inconsistent_execution_release", ACCOUNTING, identity)
            if (not row or row["path"] != reference or row["status"] not in allowed.get(disposition, ())
                    or row["timed_out"] is not (disposition == "TimedOut")):
                packet.issue("accounting_receipt_mismatch", ACCOUNTING, identity)
        elif "TerminallyDeclined" in state:
            if (started or receipt or not task.get("terminal_reason")
                    or bool(row) != (sensor or identity.startswith("proof-command-"))):
                packet.issue("declined_task_has_execution", ACCOUNTING, identity)
            if row:
                reason = row.get("reason")
                if not sensor and isinstance(reason, str):
                    reason = reason.strip()
                    if not reason or re.search(r"[\x00-\x1f\x7f-\x9f]", reason):
                        reason = "proof work was not executed"
                if (row["status"] != "skipped" or row["exit_code"] is not None or row["timed_out"]
                        or row["duration_ms"] != 0 or reason != task.get("terminal_reason")):
                    packet.issue("invalid_declined_observation", ACCOUNTING, identity)
        else:
            packet.issue("nonterminal_accounting_task", ACCOUNTING, identity)
        expected = {"task_id": identity, "authority": role, "state": state, "process_started": started,
                    "process_ms": timing.get("process_ms"), "receipt_reference": reference, "observation": row,
                    **{k: task.get(k) for k in ("revision_digest", "source", "terminal_reason", "existing_receipt")}}
        if not same(entries.get(identity), expected):
            packet.issue("accounting_task_mismatch", ACCOUNTING, identity)
    for identity in sorted(rows):
        packet.issue("orphan_execution_observation", ACCOUNTING, identity)
    if not same(marker.get("physical_executions"), starts):
        packet.issue("physical_execution_count_mismatch", ACCOUNTING)


def sensor_coverage(packet: Packet, gate: dict, review: dict, metrics: dict,
                    planned: dict, sensors: dict) -> None:
    """Join the reported coverage buckets to the status inventory."""
    path = "review/review.json"
    issues = packet.index(packet.rows(review, path, "missing_or_failed_sensor_evidence"), path, "sensor")
    counters = {"required_total": 0, "required_completed": 0, "optional_total": 0,
                "optional_completed": 0, "failed": 0, "timed_out": 0, "skipped": 0}
    status_counts: dict[str, int] = {}
    runs = 0
    for receipt, record in sensors.items():
        name = record.get("sensor")
        status = record.get("status")
        if not isinstance(name, str) or not isinstance(status, str):
            packet.issue("invalid_sensor_status", receipt)
            continue
        selected = planned.get("sensor-" + name, {}).get("status") == "planned"
        runs += int(selected)
        status_counts[status] = status_counts.get(status, 0) + 1
        issue = issues.pop(name, None)
        if issue is None and not selected:
            continue
        prefix = "required" if record.get("required") else "optional"
        counters[prefix + "_total"] += 1
        if issue is None:
            if status != "ok":
                packet.issue("sensor_loss_without_explanation", receipt, name)
            counters[prefix + "_completed"] += 1
        else:
            missing = issue.get("status")
            if status != "ok" and (status != missing or record.get("timed_out") is not issue.get("timed_out")):
                packet.issue("sensor_issue_mismatch", receipt, name)
            counters[missing if missing in ("failed", "timed_out") else "skipped"] += 1
    if issues or not same(gate.get("sensor_coverage"), counters):
        packet.issue("sensor_coverage_mismatch", "review/gate_outcome.json")
    expected = {"total": len(sensors), "planned": runs, "skipped_by_plan": len(sensors) - runs,
                "status_counts": status_counts}
    if (not same(metrics.get("sensors"), expected)
            or not same(metrics.get("missing_or_failed_sensor_evidence"),
                        counters["skipped"] + counters["failed"] + counters["timed_out"])):
        packet.issue("sensor_metric_mismatch", "review/metrics.json")


def planner_requirements(packet: Packet, gate: dict, decisions: dict,
                         successful_pairs: set[str], configured: int) -> None:
    """An answered head alone is insufficient for a required planner comparison."""
    path = "review/gate_outcome.json"
    projected = packet.mapping(gate, path, "planner_required_proofs")
    required = {k: row for k, row in decisions.items() if row.get("required") is True}
    if not isinstance(projected.get("denominator"), str) or not projected["denominator"].strip():
        packet.issue("planner_denominator_unavailable", path)
    expected = {}
    for task_id, decision in required.items():
        ids = packet.strings(decision, PORTFOLIO_PLAN, "request_ids")
        if successful_pairs.isdisjoint(ids):
            expected[task_id] = {k: decision.get(k) for k in
                                 ("task_id", "kind", "status", "reason", "request_ids", "receipt_ids")}
            expected[task_id]["receipts_present"] = False
    actual = packet.index(packet.rows(projected, path, "unproven_tasks"), path, "task_id")
    counts = {"gate_required_requests": configured, "total": len(required),
              "proven": len(required) - len(expected), "unproven": len(expected)}
    if not same(expected, actual) or not same({k: projected.get(k) for k in counts}, counts):
        packet.issue("planner_required_evidence_mismatch", path)
    for identity in expected:
        packet.observe("planner_required_unsatisfied", path, identity)
    reasons = packet.strings(gate, path, "not_proven_reasons")
    if expected and (gate.get("gate_result") == "pass" or not any(
            v.startswith("required-planner-proof:") for v in reasons)):
        packet.issue("planner_gap_without_explanation", path)


def compare_rows(packet: Packet, path: str, rows: list) -> None:
    if not same(lines(packet, path), rows):
        packet.issue("row_stream_mismatch", path)


def review_mirrors(packet: Packet, verifier: Any, admission: dict | None, binding: dict | None,
                   review: dict, terminal: dict, gate: dict, metrics: dict) -> None:
    """The packet shown to a reviewer must describe the same work as the ledger."""
    review_path = "review/review.json"
    for field in ("proof_receipts", "proof_requests", "resource_leases"):
        rows = packet.load(f"review/{field}.json", list)
        if not isinstance(review.get(field), list) or not same(review[field], rows):
            packet.issue("embedded_review_mismatch", review_path, field)
    if not admission or admission.get("worktree_dirty") is not False:
        packet.issue("unverified_worktree", "input/revision-admission.json")
    plan = packet.load("plan.json", dict) or {}
    canonical_id = (admission or {}).get("identity_canonical")
    for key in ("head", "base"):
        label_value = plan.get(key)
        if (not isinstance(label_value, str) or not label_value.strip() or metrics.get(key) != label_value
                or (re.fullmatch(r"[0-9a-fA-F]{40}|[0-9a-fA-F]{64}", label_value)
                    and (not isinstance(canonical_id, str)
                         or (key == "head" and label_value != (binding or {}).get("reviewed_commit"))
                         or (key == "base" and f"\nbase={label_value} " not in canonical_id)))):
            packet.issue("revision_label_mismatch", "plan.json", key)
    if metrics.get("review_payload_status") != terminal.get("review_payload_status"):
        packet.issue("terminal_state_mismatch", "review/metrics.json")
    if terminal.get("model_mode") == "off":
        models = packet.mapping(metrics, "review/metrics.json", "models")
        followups = packet.mapping(metrics, "review/metrics.json", "follow_up_results")
        if (not same(models.get("provider_preflight_calls_attempted"), 0)
                or not same(models.get("model_lane_calls_attempted"), 0)
                or not same(followups.get("calls_attempted"), 0)
                or any(not same(lane.get("attempt_count"), 0) or lane.get("status") != "skipped"
                       or lane.get("thread_id") != "" for lane in packet.rows(review, review_path, "model_lanes"))):
            packet.issue("disabled_model_execution", review_path)

    # Check the same reason, coverage and terminal contract as the canonical
    # verifier. Preflight all its filenames, including reason pointers, before
    # its path-based reader runs on this immutable directory.
    gate_path = "review/gate_outcome.json"
    tool_path = "tool-gate-outcomes.json"
    tools = packet.load(tool_path, dict, "ub-review.tool_gate_outcomes.v1", True)
    copy = packet.load("review/" + tool_path, dict, "ub-review.tool_gate_outcomes.v1", True)
    entries = packet.rows(tools, tool_path, "outcomes")
    packet.index(entries, tool_path, "tool")
    counts = {"evaluated": sum(e.get("evaluated") is True for e in entries),
              "failed": sum(e.get("outcome") == "failed" for e in entries),
              "passed": sum(e.get("outcome") == "passed" for e in entries)}
    if not same(copy, tools) or not same(gate.get("tool_gates"), counts):
        packet.issue("tool_gate_projection_mismatch", gate_path)
    ready = bool(binding) and all(packet.coverage.get(path) in ("read", "unavailable") for path in
                                  (tool_path, gate_path, "review/terminal_state.json",
                                   "review/github-review-skip.json", "input/revision-admission.json"))
    for reason in packet.rows(gate, gate_path, "reasons"):
        ref = reason.get("receipt")
        try:
            if not isinstance(ref, str) or packet.read(ref.partition("#")[0], True) is None:
                ready = False
        except (ValueError, OSError):
            packet.input_unavailable = True
            ready = False
    if ready:
        capture_validation(packet, gate_path, lambda: verifier.require_gate_outcome(packet.root),
                           "gate_result_contradiction")
    else:
        packet.issue("gate_inputs_unavailable", gate_path)


def delivery(packet: Packet, verifier: Any, binding: dict | None, admission: dict | None,
             gate: dict, metrics: dict, proof_count: int, planned: dict, sensors: dict) -> dict:
    """Compare declared delivery with independently retained publication evidence."""
    state_path, review_path = "review/terminal_state.json", "review/review.json"
    terminal = packet.load(state_path, dict, "ub-review.terminal_state.v1", True) or {}
    review = packet.load(review_path, dict, required=True) or {}
    if (not same(review.get("terminal_state"), terminal) or gate.get("terminal_status") != terminal.get("status")
            or metrics.get("terminal_state") != terminal.get("status")):
        packet.issue("terminal_state_mismatch", state_path)
    if (not same(terminal.get("proof_receipts"), proof_count)
            or not same(metrics.get("proof_receipts"), proof_count)):
        packet.issue("terminal_proof_count_mismatch", state_path)
    if (review.get("posting") not in ("artifact-only", "review")
            or review.get("posting") != metrics.get("posting")
            or metrics.get("post_status") != "not_attempted_by_run"
            or not review.get("run_pass") or review.get("run_pass") != metrics.get("run_pass")):
        packet.issue("run_publication_mismatch", review_path)
    sensor_coverage(packet, gate, review, metrics, planned, sensors)
    model = packet.mapping(gate, "review/gate_outcome.json", "model_coverage")
    if (gate.get("conclusion") not in ("pass", "fail", "inconclusive")
            or not isinstance(model.get("disposition"), str)):
        packet.issue("missing_gate_disposition", "review/gate_outcome.json")
    capture_validation(packet, "review/metrics.json",
                       lambda: verifier.require_model_coverage_sources(model, review, metrics),
                       "model_coverage_contradiction")
    skip_path, payload_path = "review/github-review-skip.json", "review/github-review.json"
    prepared = terminal.get("review_payload_status") == "prepared"
    skip = packet.load(skip_path, dict, required=not prepared)
    packet.load(payload_path, dict, required=prepared)
    post = packet.load("review/post-result.json", dict)
    failure = packet.load("review/post-error.json", dict)
    review_mirrors(packet, verifier, admission, binding, review, terminal, gate, metrics)
    if skip is not None and (not same(skip.get("schema_version"), 1)
            or any(not same(skip.get(k), metrics.get(k)) for k in
                   ("missing_or_failed_sensor_evidence", "missing_or_failed_model_evidence"))
            or skip.get("run_pass") != review.get("run_pass")
            or any(not same(skip.get(k), terminal.get(k)) for k in
                   ("model_mode", "inline_comments", "summary_only_findings"))):
        packet.issue("skip_receipt_mismatch", skip_path)
    publication = gate.get("publication_result")
    marker = packet.load("review/post-current.json", dict)
    paths = {"delivery-transaction": dict, "delivery-reconciliation": dict, "delivery-receipts": list,
             "delivery-reply-receipts": list, "delivery-retry-decisions": list, "delivery-attempt": dict,
             "delivery-revision-binding": dict, "github-review-post-payload": dict}
    records = {k: packet.load(f"review/{k}.json", shape) for k, shape in paths.items()}
    # Recompute the production publication comparison. Never read a saved
    # verdict as evidence. Join the exact bytes read by both bounded readers.
    check = verifier_module(publication=True)
    boundary = capture_validation(packet, review_path, lambda: check.reconcile(packet.root),
                                  "publication_input_invalid")
    reported_delivery = "unverifiable"
    if boundary:
        for source in boundary["source_artifacts"]:
            # Include raw transport streams as well as structured projections.
            # A second bounded read also detects differing input snapshots.
            if source["path"] not in packet.raw:
                try:
                    packet.read(source["path"], required=True)
                except (OSError, ValueError):
                    packet.input_unavailable = True
                    packet.issue("publication_input_invalid", source["path"])
            if source != packet.sources.get(source["path"]):
                packet.issue("publication_source_mismatch", source["path"])
        if boundary["input_unavailable"]:
            packet.input_unavailable = True
        if boundary["status"] != "coherent":
            packet.issue("publication_boundary_unresolved", review_path)
        else:
            reported_delivery = boundary["delivery_state"]
        for diagnostic in boundary["issues"]:
            packet.issue(diagnostic["code"], diagnostic["artifact"])
        for diagnostic in boundary["observations"]:
            packet.observe(diagnostic["code"], diagnostic["artifact"])
    else:
        packet.input_unavailable = True
    packet.coverage["publication_boundary"] = reported_delivery
    has_delivery = any(v is not None for v in records.values())
    if has_delivery:
        # Include exact-set, inline and reply reconciliation as a second
        # independent check on any purported terminal transaction.
        packet.load("review/claim_graph.json", dict, required=True)
        if all(packet.coverage.get(f"review/{k}.json") in ("read", "unavailable")
               for k in (*paths, "claim_graph")):
            capture_validation(packet, "review/delivery-transaction.json",
                               lambda: verifier.require_delivery_transaction_artifacts(packet.root),
                               "delivery_integrity")
    if publication == "posted":
        response = (post or {}).get("response")
        # Only a coherent current comparison can discharge a reply-only
        # transaction. It may have a comment ID or no new write at all.
        legacy_id = (isinstance(response, dict) and response.get("id")
                     and str(response["id"]) == (records["delivery-reconciliation"] or {}).get("review_id"))
        # The run's posting mode describes preparation. A later explicit
        # post requires a fully replayed current transaction to supersede
        # artifact-only intent. A legacy ID alone cannot discharge that gap.
        artifact_only = review.get("posting") == "artifact-only"
        if (reported_delivery != "confirmed" or (marker is None and (artifact_only or not legacy_id))):
            packet.issue("posted_without_confirmed_delivery", "review/post-result.json")
        elif artifact_only:
            packet.observe("explicit_post_after_artifact_only_run", "review/post-current.json")
        if (binding or {}).get("semantics") == "merge_result":
            link = records["delivery-revision-binding"] or {}
            if (link.get("schema") != "ub-review.delivery_revision_binding.v1"
                    or link.get("publication_head") != (admission or {}).get("pr_head_commit")
                    or not same(link.get("admission"), admission)):
                packet.issue("delivery_revision_mismatch", "review/delivery-revision-binding.json")
    elif ((has_delivery and reported_delivery == "not_needed")
          or (marker is None and failure is not None and publication != "failed")
          or (post is not None and skip is None and publication == "not_needed")):
        packet.issue("unexpected_delivery_evidence", review_path)
    if publication == "not_needed" and terminal.get("status") == "failed-to-review":
        packet.issue("review_failure_hidden_by_publication", state_path)
    allowed = {"analysis_result": ("clean", "findings", "limited", "not_proven"),
               "gate_result": ("pass", "finding", "not_proven"),
               "publication_result": ("not_needed", "not_proven", "posted", "failed"),
               "model_disposition": ("available", "partial", "unscheduled", "unavailable", "disabled")}
    return {k: v if v in allowed[k] else None for k, v in (
        ("analysis_result", gate.get("analysis_result")), ("gate_result", gate.get("gate_result")),
        ("publication_result", publication), ("model_disposition", model.get("disposition")))}


def compare_fill(packet: Packet, path: str, document: dict, queue: dict, ledger: dict) -> None:
    # An optional sensor and a proof planner skip can share a tool name.
    # Only an entry for the same kind can account for a sensor.
    present = {(row["kind"], row["check_id"]) for row in document["entries"] if isinstance(row, dict)
               and all(isinstance(row.get(key), str) and row[key] for key in ("kind", "check_id"))}
    if len(present) != len(document["entries"]):
        packet.observe("compatibility_identity_mismatch", path)
    optional = (document.get("schema") == "ub-review.fill_ledger.v1"
                and document.get("catalog_scope") == "executed_work_queue_v1"
                and document.get("investment_scope") == "optional_investment_v1")
    for name, task in ledger.items():
        if task.get("source") != "Sensor" or task["timing"].get("process_started_at") is None:
            continue
        # build_fill_ledger omits Required work. Both the immutable plan and
        # replayed consumers must agree before applying that scope.
        plan = queue.get(name, {}).get("plan_task")
        consumers = task.get("consumers")
        if (optional and isinstance(plan, dict) and plan.get("gate_policy") == "gate-required"
                and isinstance(consumers, list) and consumers
                and all(isinstance(item, dict) and item.get("requirement") == "Required"
                        and item.get("value") == "GateCritical" for item in consumers)):
            continue
        if ("sensor", name.removeprefix("sensor-")) not in present:
            packet.observe("executed_sensor_missing_from_fill", path, name)


def compatibility(packet: Packet, queue: dict, candidates: dict, ledger: dict) -> None:
    """Preserve the older reader's important comparisons without conferring authority."""
    for path, key, identity in [("work_queue.json", "tasks", "id"),
                                ("review/proof_portfolio.json", "candidate_tasks", "id"),
                                ("review/fill-ledger.json", "entries", "check_id")]:
        try:
            data = packet.read(path)
            if data is None:
                packet.observe("compatibility_unavailable", path)
                continue
            doc = strict_json(data)
            if not isinstance(doc, dict) or not isinstance(doc.get(key), list) or len(doc[key]) > MAX_ROWS:
                raise PacketError("invalid compatibility rows")
            if key == "entries":
                compare_fill(packet, path, doc, queue, ledger)
                continue
            rows = {row[identity]: row for row in doc[key] if isinstance(row, dict)
                    and isinstance(row.get(identity), str)}
            if len(rows) != len(doc[key]):
                packet.observe("compatibility_identity_mismatch", path)
            if key == "tasks":
                for name, task in queue.items():
                    if name not in rows:
                        packet.observe("compatibility_task_absent", path, name)
                    elif rows[name].get("status") != task.get("status"):
                        packet.observe("compatibility_planner_disposition", path, name)
            elif key == "candidate_tasks":
                if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", str(doc.get("head", ""))):
                    packet.observe("portfolio_revision_unavailable", path)
                for name in sorted(set(candidates) - set(rows)):
                    packet.observe("compatibility_candidate_absent", path, name)
        except (OSError, ValueError, RecursionError):
            packet.observe("compatibility_unavailable", path)


def request_status(identity: str, matches: list[dict]) -> str:
    """Match proof/planner.rs terminalization after checking receipt revision."""
    if not matches:
        return "deferred"
    if any(ids and ids[0] != identity for ids in (row["request_ids"] for row in matches)):
        return "deduplicated"
    result = matches[0]["result"]
    if result in ("discriminating", "head_passed", "sanitizer_clean"):
        return "satisfied"
    if result in ("skipped_budget", "skipped_profile", "skipped_nightly", "skipped_unresolved"):
        return "deferred"
    if result in ("head_failed", "base_patch_failed", "sanitizer_ub_detected", "timed_out", "failed"):
        return "failed"
    return "executed"


def source_requests(packet: Packet, verifier: Any, requests: list[dict], proofs: list[dict],
                    ledger: dict, binding: dict | None) -> None:
    """Source proposals never receive execution credit, even when deduplicated."""
    path = "review/proof_requests.json"
    prefix = "proof-request-"
    expected = set()
    receipts: dict[str, list[dict]] = {}
    for proof in proofs:
        for identity in proof.get("request_ids", []):
            receipts.setdefault(identity, []).append(proof)
    for request in requests:
        identity = request.get("id")
        if not isinstance(identity, str) or not identity.strip():
            continue  # packet.index already diagnosed the identity
        task_id = prefix + verifier.sanitize_artifact_name(identity)
        if task_id in expected:
            packet.issue("duplicate_request_task", path, identity)
        expected.add(task_id)
        ok = capture_validation(packet, path,
                                lambda: (verifier.require_proof_request_schema(request), True)[1],
                                "invalid_source_request")
        if not ok or not integer(request.get("timeout_sec")):
            packet.input_unavailable = True
            packet.issue("invalid_source_request_fields", path, identity)
            continue
        matching = receipts.get(identity, [])
        current = [row for row in matching if binding and row.get("revision") == binding]
        status = request["status"]
        if status in ("unsupported", "invalid"):
            disposition = "Unsupported" if status == "unsupported" else "Refused"
            if matching:
                packet.issue("declined_request_has_receipt", path, identity)
        else:
            if status != request_status(identity, current):
                packet.issue("request_terminal_mismatch", path, identity)
            disposition = "Superseded" if matching else "BudgetDeferred"
        task = ledger.get(task_id)
        if task is None:
            continue  # missing ledger or source_request_missing_from_ledger
        required = request["required"]
        consumers = set([request["lane"], *request["requested_by"]])
        configured = any(c == "intelligent-ci-policy" or c.startswith("proof-policy:") for c in consumers)
        source = "Required" if required else "Configured" if configured else {"ReviewerTurn": {"model_on": True}}
        attached = [{"id": c, "requirement": "Required" if required else "Optional",
                     "value": "GateCritical" if required else "ClaimDirected"} for c in sorted(consumers)]
        if not same(task.get("source"), source) or not same(task.get("consumers"), attached):
            packet.issue("request_consumer_mismatch", path, identity)
        if not same(task.get("limits"), {"timeout_ceiling_ms": 1000 * request["timeout_sec"]}):
            packet.issue("request_limits_mismatch", path, identity)
        if (task.get("state") != {"TerminallyDeclined": disposition}
                or task.get("non_execution_disposition") != disposition
                or task.get("existing_receipt") is not None):
            packet.issue("request_disposition_mismatch", path, identity)
    if packet.coverage.get("task_ledger") == "replay_verified":
        actual = {t for t in ledger if t.startswith(prefix)}
        if actual != expected:
            packet.issue("source_request_inventory_mismatch", path)


def run_clocks(packet: Packet, verifier: Any, metrics: dict, scheduler: dict | None) -> None:
    """Compare duplicated clocks. Phase spans cannot reconstruct command time."""
    path = "review/scheduler.json"
    source = "review/metrics.json"
    valid = capture_validation(packet, source, lambda: (verifier.require_run_loop_metrics(metrics), True)[1],
                               "invalid_run_timing")
    run = packet.mapping(metrics, source, "run")
    if valid:
        # RunLoopMetrics v0 copies these values from the same accumulators.
        # Coordination instead takes a union, so do not sum its contributors.
        loops, roles, streams = run["loops"], run["scheduler_roles"], run["streams"]
        if (not same(loops["compiler"]["wall_ms"], run["compiler_wall_ms"])
                or any(not same(loops[key], roles[key]) for key in ("model", "proof", "evidence"))
                or not same(streams["investigation"], loops["model"])
                or not same(streams["proof"], loops["proof"])
                or not same(run["model_proof_overlap_ms"], run["proof_overlap_ms"])
                or not same(run["investigation_proof_overlap_ms"], run["proof_overlap_ms"])):
            packet.issue("inconsistent_run_clocks", source)
    if scheduler is None:
        return
    for key in ("concurrency_model", "scheduler_profile", "local_proof_wall_excludes_model_wait",
                "elapsed_wall_ms", "scheduler_roles", "streams", "loops", "phases"):
        if key not in scheduler or not same(scheduler[key], run.get(key)):
            packet.issue("scheduler_metric_mismatch", path, key)
    overlap = {key: run.get(key) for key in (
        "investigation_proof_overlap_ms", "model_proof_overlap_ms", "proof_overlap_ms")}
    if not same(scheduler.get("overlaps"), overlap):
        packet.issue("scheduler_metric_mismatch", path, "overlaps")
    phases = packet.rows(scheduler, path, "phases")
    for loop, stage in (("evidence", "sensors-and-packet"), ("proof", "initial-diff-broker"), ("compiler", "final")):
        if not any(p.get("loop_id") == loop and p.get("stage") == stage for p in phases):
            packet.issue("scheduler_missing_phase", path, stage)



# #960. This is an independent reader. Neither the emitted policy and facts
# nor the claimed outcome is consulted until the projection has been rebuilt.
OUTCOME = "review/finalized_outcome.json"
FINAL_SOURCES = "review/finalization_sources.json"
OUTCOME_SCHEMA = "ub-review.finalized_outcome.v1"
GATE_SOURCE = "review/gate_outcome.json"


class FinalizationError(ValueError):
    pass


def require_fact(condition: bool, code: str) -> None:
    if not condition:
        raise FinalizationError(code)


def json_digest(value: Any) -> str:
    return hashlib.sha256(canonical(value)[:-1]).hexdigest()


def component(value: str) -> str:
    require_fact(isinstance(value, str) and value not in ("", ".", "..")
                 and not any(c in value for c in "/\\:\0"), "invalid_finalization_path")
    return value


RISK_TOKENS = ("unsafe", "extern", "from_raw_parts", "as_ptr", "as_mut_ptr", "maybeuninit",
                   "nonnull", "arraybuffer", "typedarray", "detach", "resize", "transfer",
                   "protect", "worker", "ffi", "jsc", "stringorbuffer", "sharedarraybuffer")


def diff_scope(files: list[str], native_token: bool) -> tuple[dict, str, dict]:
    """Recompute policy triggers and language selectors from the admitted diff."""
    table = {"rust": (".rs",), "typescript": (".ts", ".tsx"),
             "javascript": (".js", ".jsx", ".mjs", ".cjs"),
             "c-cpp": (".c", ".cc", ".cpp", ".cxx", ".h", ".hpp"),
             "zig": (".zig",), "go": (".go",), "python": (".py",), "shell": (".sh",),
             "yaml": (".yml", ".yaml"), "toml": (".toml",), "json": (".json",), "markdown": (".md",)}
    risk_paths = ("ffi", "jsc", "arraybuffer", "typedarray", "worker", "crypto", "zstd",
                  "src/runtime/", "src/bun.js/bindings/")
    lower = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")
    paths = [name.translate(lower) for name in files]
    counts = {}
    for name in paths:
        for language, suffixes in table.items():
            if name.endswith(suffixes):
                counts[language] = counts.get(language, 0) + 1
                break
    mix = {"languages": sorted(counts), "primary_language": min(counts, key=lambda k: (-counts[k], k),
                                                             default=None), "mixed_language": len(counts) > 1}
    native = any(token in path for path in paths for token in risk_paths)
    if {"rust", "c-cpp", "zig"}.intersection(counts):
        native |= native_token
    manifests = {"cargo.lock", "cargo.toml", "package.json", "bun.lock", "bun.lockb",
                 "pnpm-lock.yaml", "yarn.lock", "package-lock.json"}
    flags = {
        "source_changed": any(path.endswith((".rs", ".zig", ".cpp", ".cc", ".c", ".h", ".hpp",
                                              ".ts", ".tsx", ".js", ".jsx", ".go", ".py")) for path in paths),
        "rust_changed": "rust" in counts,
        "rust_tests_changed": any("test" in path and path.endswith(".rs") for path in paths),
        "workflow_changed": any(p.startswith(".github/workflows/") or p.endswith(("action.yml", "action.yaml"))
                                for p in paths),
        "dependency_changed": any(p in manifests or p.endswith(("/cargo.toml", "/cargo.lock")) for p in paths),
        "shell_changed": any(p.endswith(".sh") or p.startswith("scripts/") for p in paths),
        "cpp_changed": "c-cpp" in counts,
        "docs_only": bool(paths) and all(p.startswith("docs/") or p.endswith(".md") for p in paths),
        "unsafe_or_native_risk": native,
    }
    tooling = all(p.startswith((".github/workflows/", ".github/actions/", "scripts/", "configs/"))
                  or p.endswith(("action.yml", "action.yaml"))
                  or p in ("justfile", "makefile", "dockerfile", ".github/dependabot.yml", ".github/dependabot.yaml")
                  for p in paths)
    tests = all(any(f"/{kind}/" in "/" + p for kind in ("test", "tests", "fixtures"))
                or p.endswith((".snap", ".test.ts", ".test.js", "_test.rs")) for p in paths)
    category = ("artifact-only-smoke" if not paths else "docs-only" if flags["docs_only"] else
                "workflow/tooling" if tooling else "tests-only" if tests else "source-ub" if native
                else "source-general")
    return flags, category, mix


def applies(tool: dict, flags: dict) -> bool:
    triggers = {"always": True, "diff": True, "manual": False, "never": False,
                "unsafe-or-native-risk-changed": flags["unsafe_or_native_risk"],
                "rust-behavior-or-tests-changed": flags["rust_changed"] or flags["rust_tests_changed"],
                "source-exception-changed": any(flags[key + "_changed"]
                                                for key in ("source", "workflow", "shell", "dependency"))}
    triggers.update({key.replace("_", "-"): flags[key] for key in
                     ("source_changed", "workflow_changed", "dependency_changed", "shell_changed", "cpp_changed")})
    require_fact(type(tool["required"]) is bool and type(tool["enabled"]) is bool
                 and tool["default"] in triggers, "invalid_tool_policy")
    return tool["required"] and triggers[tool["default"]]


def selected_proofs(required: list[dict], category: str, mix: dict) -> list[dict]:
    def selected(candidates: list[str], allowed: set[str]) -> bool:
        return not candidates or any(s.strip().lower().replace("_", "-") in allowed | {"all", "*", "any"}
                                     for s in candidates)
    languages = set(mix["languages"]) | ({"mixed"} if mix["mixed_language"] else set())
    return [p for p in required if p["enabled"] is True and selected(p["languages"], languages)
            and selected(p["diff_classes"], {category})]


def proof_cost(supplied: str | None, command: str) -> str:
    value = (supplied or "").strip().lower()
    if value in ("focused-test", "focused-build", "manual"):
        return value
    line = command.lower()
    if "test" in value or " test " in line or line.startswith(("bun test", "cargo test", "npm test")):
        return "focused-test"
    if "build" in value or " build" in line or line.startswith(("cargo build", "bun build", "ninja", "cmake")):
        return "focused-build"
    return "manual"


def threshold_count(raw: dict) -> tuple[int, bool] | None:
    if integer(raw.get("new_unsuppressed")) and not set(raw).intersection(
            ("schema_version", "counts", "preview_skipped")):
        return raw["new_unsuppressed"], True
    counts = raw.get("counts")
    version = raw.get("schema_version")
    skipped = raw.get("preview_skipped", [] if version == "0.5" else None)
    if ("new_unsuppressed" not in raw and version in ("0.5", "0.6") and isinstance(counts, dict)
            and integer(counts.get("unsuppressed_exposure_gaps")) and isinstance(skipped, list)
            and all(isinstance(v, str) for v in skipped)):
        return counts["unsuppressed_exposure_gaps"], not skipped
    return None


def sensor_executor(sensor: str, program: str, command: str) -> bool:
    fixed = {"cargo-fmt": "cargo fmt --all --check", "cargo-check": "cargo check --workspace --all-targets --locked",
             "cargo-test": "cargo test --workspace --all-targets --locked",
             "cargo-clippy": "cargo clippy --workspace --all-targets --locked -- -D warnings",
             "cargo-doc": "cargo doc --workspace --no-deps --locked",
             "artifact-verifier": "python scripts/verify-bun-review-artifacts.py --self-test"}
    prefixes = {"tokmd": "tokmd bundle analyze cockpit context --base ", "ast-grep": "ast-grep scan --config ",
                "actionlint": "actionlint -format ", "unsafe-review": "unsafe-review first-pr --root ",
                "cargo-allow": "cargo-allow check "}
    if command.split()[:1] != [program] or command.endswith(" --version"):
        return False
    if sensor == "ripr":
        return " check --root " in command and " --diff " in command and command.endswith(" --mode ready --format badge-json")
    return command == fixed.get(sensor) or (sensor in prefixes and command.startswith(prefixes[sensor]))


def cargo_built(stderr: bytes) -> bool:
    try:
        lines = [s.lstrip() for s in stderr.decode().split("\n")]
    except UnicodeDecodeError:
        return False
    return (any(s.startswith("Finished ") and " target(s) in " in s for s in lines)
            and not any(s.startswith("warning: target filter ") and "no targets matched" in s for s in lines))


def violation_witness(tool: str, stdout: bytes, stderr: bytes, code: int) -> bool:
    if tool == "cargo-test":
        return True  # case-level evidence is required separately for either verdict
    if tool == "cargo-fmt":
        return any(s.startswith(b"Diff in ") for s in stdout.splitlines()) and any(
            s.startswith((b"+", b"-")) for s in stdout.splitlines())
    if tool not in ("cargo-check", "cargo-clippy", "cargo-doc") or code != 101:
        return False
    try:
        lines = stderr.decode().replace("\r\n", "\n").split("\n")
    except UnicodeDecodeError:
        return False
    return any(re.fullmatch(r"error(?:\[E[0-9]{4}\])?: .+", header)
               and re.fullmatch(r"\s*--> .+\.rs:[1-9][0-9]*:[1-9][0-9]*", location)
               and gutter.strip() == "|" for header, location, gutter in zip(lines, lines[1:], lines[2:]))


def expired_exception(stderr: bytes) -> bool:
    try:
        lines = stderr.decode().replace("\\", "/").splitlines()
    except UnicodeDecodeError:
        return False
    if not any(re.fullmatch(r"\s*Running `.*/xtask policy-check`", row) for row in lines):
        return False
    match = re.fullmatch(
        r"error: (?:.*/)?policy/allow\.toml exception `[A-Za-z0-9_.-]+` `expires` "
        r"\(([0-9]{4}-[0-9]{2}-[0-9]{2})\) is before the evaluation date", lines[-1])
    if match is None:
        return False
    try:
        datetime.date.fromisoformat(match[1])
    except ValueError:
        return False
    return True


def focused_display(argv: list[str], test: bool) -> str | None:
    """Independently reconstruct the strict broker argv and its quoted receipt."""
    if not test and argv in (["cargo", "xtask", "policy-check"],
                             ["cargo", "run", "--locked", "-p", "xtask", "--", "check-pr"]):
        return " ".join(argv)
    if (len(argv) < 3 or argv[0] != "cargo" or "--locked" not in argv[2:]
            or argv[1] not in ({"test"} if test else {"build", "check", "doc"})):
        return None
    switches = {"--locked", "--workspace", "--all-targets", "--all-features", "--no-default-features",
                "--tests", "--lib", "--bins", "--examples", "--offline", "--frozen"}
    switches.update({"--doc"} if test else {"--benches", "--no-deps", "--release"})
    values = {"--package", "--features", "--target"}
    if test:
        values.update({"--test", "--bin", "--example"})
    focus = passthrough = False
    args = iter(argv[2:])
    for arg in args:
        if passthrough:
            if arg == "--test-threads":
                count = next(args, "")
                if not re.fullmatch(r"\+?[0-9]{1,5}", count) or int(count) > 65535:
                    return None
            elif arg not in ("--exact", "--nocapture", "--show-output", "--ignored", "--include-ignored"):
                return None
        elif test and arg == "--":
            passthrough = True
        elif arg not in switches:
            key, eq, value = arg.partition("=")
            if key in values or arg == "-p":
                if not re.fullmatch(r"[-a-zA-Z0-9_./:,+]+", value if eq else next(args, "")):
                    return None
                focus |= key == "--test"
            elif test and not arg.startswith("-") and re.fullmatch(r"[-a-zA-Z0-9_./:,+=]+", arg):
                focus = True
            else:
                return None
    if test and not focus:
        return None
    return " ".join(arg if re.fullmatch(r"[-a-zA-Z0-9_./:]+", arg) else f"'{arg}'" for arg in argv)


REVIEW_PRESETS = {"advisory": ("review-byok", False), "gate": ("intelligent-ci", False),
                  "strict": ("intelligent-ci", True)}


RESOLVED_PASSES = ("opened", "reopened", "ready_for_review", "synchronize", "pull_request_other", "manual")


def expected_run_pass(value: str, event_name: str, event_action: str) -> str:
    # Mirror CLI input aliases only at the caller boundary. Receipts always
    # carry the canonical resolved label, never an alias or the word auto.
    value = value.strip()
    if value == "auto":
        require_fact(bool(event_name), "wrong_action_pass")
        if event_name in ("pull_request", "pull_request_target"):
            return event_action if event_action in ("opened", "reopened", "ready_for_review", "synchronize") else "pull_request_other"
        return "manual"
    value = {"ready-for-review": "ready_for_review", "pull-request-other": "pull_request_other"}.get(value, value)
    require_fact(value in RESOLVED_PASSES, "wrong_action_pass")
    return value


def verify_run_pass(resolved: dict, metrics: dict) -> str:
    label = resolved.get("run_pass")
    selectors = resolved.get("selectors")
    require_fact(label in RESOLVED_PASSES and isinstance(selectors, dict) and selectors.get("run_pass") == label
                 and metrics.get("run_pass") == label, "run_pass_mismatch")
    return label


def verify_run_policy(resolved: dict, metrics: dict, config: dict) -> dict | None:
    # Only a historical, diagnostic read may lack both the plan declaration
    # and the corresponding start event digest. Never infer admission from
    # the review or the reducer's terminal facts.
    mode, model, posting = metrics["mode"], metrics["model_mode"], metrics["posting"]
    forward = config["gate"]["review_forward"]
    require_fact(mode in ("review-byok", "intelligent-ci") and model in ("auto", "off")
                 and posting in ("review", "artifact-only") and type(forward) is bool,
                 "run_policy_mismatch")
    if "run_policy" not in resolved:
        return None
    policy = resolved["run_policy"]
    require_fact(isinstance(policy, dict), "run_policy_mismatch")
    preset = policy.get("review_mode")
    require_fact((preset is None or isinstance(preset, str) and REVIEW_PRESETS.get(preset) == (mode, forward))
                 and same(policy, {"schema": "ub-review.run_policy.v1", "mode": mode, "model_mode": model,
                                   "posting": posting, "review_mode": preset, "review_forward": forward}),
                 "run_policy_mismatch")
    return policy


def verify_posting_policy(config: dict, gate: dict, metrics: dict, prepared: bool, intent: dict) -> None:
    allowed = config["gate"]["post_review_on"]
    require_fact(isinstance(allowed, list) and all(isinstance(action, str) and action for action in allowed),
                 "posting_policy_mismatch")
    label = metrics["run_pass"]
    # A manual invocation is explicit. A catch-all pull request has no
    # eligible action, even if the spelling appears in the configuration.
    permitted = (metrics["posting"] == "artifact-only" or label == "manual"
                 or label in ("opened", "reopened", "ready_for_review", "synchronize") and label in allowed)
    status = metrics["review_payload_status"]
    failed = gate["conclusion"] in ("fail", "inconclusive")
    if not permitted:
        valid = status == "skipped_pass_policy"
    elif prepared:
        valid = status == "prepared" and metrics.get("model_mode") == "auto"
    else:
        valid = status in ("skipped_artifact_only_body",
                           "skipped_gate_failure_artifact_only" if failed else "skipped_empty_smoke")
    require_fact(valid and prepared == (status == "prepared"), "posting_policy_mismatch")
    if not prepared:
        require_fact(intent["status"] == "skipped" and same(intent["schema_version"], 1)
                     and intent["github_review_json"] is None
                     and all(same(intent[k], metrics[k]) for k in
                             ("model_mode", "run_pass", "terminal_state", "review_payload_status")),
                     "skip_receipt_mismatch")


def public_inline_body(text: str) -> str:
    """Replay the compiler's filtering before ranking or charging the inline cap."""
    if verifier_module().is_internal_review_machinery_text(text):
        return ""
    requests = ("please run", "you should run", "maintainer should run", "maintainer must run",
                "run this locally", "run locally", "execute this", "execute the following",
                "add a test by running", "confirm by running")
    commands = ("cargo test", "cargo check", "cargo build", "cargo clippy", "npm test", "bun test", "pytest")
    terminal = ("skipped", "declined", "deferred", "unsupported", "no proof receipt", "not executed", "unexecuted")

    def contains(value, terms):
        return any(term in value for term in terms)

    lower = text.lower()
    if not (contains(lower, commands) or (contains(lower, requests) and contains(lower, ("check", "proof")))):
        return text.strip()
    clauses = [part.strip() for part in re.split(r"(?<=[;\n])|(?<=[.!?])(?=\s|$)", text) if part.strip()]
    kept = []
    for clause in clauses:
        lower = clause.lower()
        if contains(lower, requests) or (contains(lower, terminal) and contains(lower, (*commands, "proof"))):
            continue
        kept.append(clause)
    return text.strip() if len(clauses) == len(kept) else " ".join(kept)


def selected_inline_comments(comments: list, limit: int) -> list:
    require_fact(type(limit) is int and limit >= 0 and isinstance(comments, list), "invalid_inline_selection")

    def order(row):
        evidence = row["evidence"].lower()
        rank = (5 if any(t in evidence for t in ("executed", "receipt", "focused test", "red/green", "sensor"))
                else 3 if "source" in evidence or "diff" in evidence
                else 2 if "thread" in evidence or "existing" in evidence else 1)
        severity = {"blocker": 4, "high": 3, "medium": 2, "low": 1}.get(row["severity"], 0)
        confidence = {"high": 3, "medium-high": 2, "medium": 1}.get(row["confidence"], 0)
        return (-rank, -severity, -confidence, row["path"], row["line"], row["lane"], row["body"],
                row["side"], row["evidence"], row.get("suggestion") is not None, row.get("suggestion"),
                row["severity"], row["confidence"])

    eligible = []
    for row in comments:
        require_fact(all(isinstance(row[key], str) for key in
                         ("lane", "severity", "confidence", "evidence", "path", "side", "body"))
                     and (row.get("suggestion") is None or isinstance(row["suggestion"], str))
                     and type(row["line"]) is int and 0 <= row["line"] <= 0xffffffff,
                     "invalid_inline_selection")
        if body := public_inline_body(row["body"]):
            eligible.append(dict(row, body=body))
    return sorted(eligible, key=order)[:limit]


def patch_new_path(header: str) -> str:
    # Strip the Git transport prefix once. A real directory named b survives.
    path = header.partition("\t")[0]
    if path.startswith('"'):
        if not re.fullmatch(r'"(?:[^"\\]|\\(?:[abtnvfr\\"]|[0-3][0-7]{2}))*"', path):
            return ""
        try:
            path = codecs.escape_decode(path[1:-1].encode())[0].decode()
        except UnicodeDecodeError:
            return ""
        if path.strip() != path or "\\" in path:
            return ""
    return path[2:].strip().replace("\\", "/") if path.startswith("b/") else ""


class InlineAnchors:
    """Keep only selected right-side anchors during the single admitted patch read."""

    def __init__(self, selected: list):
        self.wanted = {self.key(row) for row in selected}
        self.found = {}
        self.path, self.number = "", None
        self.pending = []

    @staticmethod
    def key(row):
        return row["path"].strip().replace("\\", "/"), row["line"]

    def feed(self, text: str) -> None:
        if not self.wanted:
            return
        parts = text.split("\n")
        for part in parts[:-1]:
            self.pending.append(part)
            self.line("".join(self.pending).removesuffix("\r"))
            self.pending.clear()
        self.pending.append(parts[-1])

    def finish(self) -> None:
        # Empty lines inside a hunk count. A trailing LF adds no extra line.
        if remaining := "".join(self.pending):
            self.line(remaining)
        self.pending.clear()

    def line(self, line: str) -> None:
        if line.startswith("diff --git "):
            self.path, self.number = "", None
        elif self.number is None and line.startswith("+++ "):
            self.path = patch_new_path(line[4:])
        elif line.startswith("@@"):
            start = next((p.lstrip("+").split(",")[0] for p in line.split() if p.startswith("+")), "")
            self.number = int(start) if start.isascii() and start.isdecimal() and len(start) <= 10 else None
        elif self.path and self.number is not None:
            key = self.path, self.number
            # Inside a hunk, the first sign alone determines the side.
            if not line or line.startswith((" ", "+")):
                if key in self.wanted:
                    self.found[key] = line[1:]
                self.number = self.number + 1 if self.number < 0xffffffff else None

    def projected(self, selected: list) -> list:
        expected = []
        for index, row in enumerate(selected):
            anchor = self.found.get(self.key(row))
            require_fact(anchor is not None, "unreviewed_inline_anchor")
            comment = {k: row[k] for k in ("path", "line", "side", "body")}
            # A rejected edit leaves its finding intact. Preserve indentation.
            suggestion = (row.get("suggestion") or "").rstrip()
            first = suggestion.partition("\n")[0]
            if suggestion and suggestion.strip() != anchor.strip() and (
                    not anchor.strip() or first[:len(first) - len(first.lstrip())] ==
                    anchor[:len(anchor) - len(anchor.lstrip())]):
                try:
                    with contextlib.redirect_stderr(io.StringIO()):
                        verifier_module().require_github_suggestion(suggestion, index)
                    comment["suggestion"] = suggestion
                except SystemExit:
                    pass
            expected.append(comment)
        return expected


def body_topic_texts(body: str) -> list[str]:
    topics, section, fenced = [], "", False
    for line in body.split("\n"):
        text = line.strip()
        if text.startswith("```"):
            fenced = not fenced
        elif not fenced and line.startswith("## "):
            section = text
        elif not fenced and (line.lstrip().startswith("- ") or section == "## Reporter summary"):
            topic = line.lstrip().removeprefix("- ").strip()
            if topic:
                topics.append(topic)
    return topics


def topic_id(text: str, index: int) -> str:
    digest = hashlib.sha256(f"{text}:{index}".encode()).hexdigest()
    return f"topic-{digest[:16]}-{index}"


def full_body_topics(body: str) -> list[str]:
    topics, seen = [], {}
    for text in body_topic_texts(body):
        index = seen.get(text, 0)
        topics.append(topic_id(text, index))
        seen[text] = index + 1
    return topics


def reduced_body_matches(output: dict, body: str) -> bool:
    retained, dropped = output["retained_topic_ids"], output["dropped_topics"]
    dropped_ids = [row["topic_id"] for row in dropped]
    total, limit = output["original_item_count"], output["max_bullets"]
    reasons = [row["reason"] for row in dropped]
    suppressed = reasons.count("public_body_policy_suppressed")
    folded = (reasons.count("duplicate_evidence_folded_into_stronger_topic")
              + reasons.count("duplicate_evidence_folded_into_existing_topic"))
    bullets = reasons.count("lower_evidence_value_or_bullet_budget")
    byte_limit = reasons.count("lower_evidence_value_or_body_budget")
    if (len(dropped) != suppressed + folded + bullets + byte_limit or total > output["original_bytes"]
            or retained != sorted(retained) or dropped_ids != sorted(dropped_ids)):
        return False
    for key in retained + dropped_ids:
        match = re.fullmatch(r"topic-[0-9a-f]{16}-(0|[1-9][0-9]*)", key)
        if not match or int(match[1]) >= total:
            return False
    mode = output["selected_mode"]
    empty = not body and not retained
    if output["original_bytes"] <= output["max_bytes"] and total <= limit:
        return empty and output["original_bytes"] > 0 and suppressed == total and mode == "artifact_only"
    distinct = total - folded
    if (total and not distinct) or bullets != max(0, distinct - limit):
        return False
    if suppressed or not total:
        return empty and mode == "artifact_only"
    if empty:
        return mode == "inline_only"
    if mode != ("concise_summary" if dropped else "recompressed"):
        return False
    # The retained set is sorted by ID. A stronger copy of a duplicated
    # topic can keep its original (nonzero) occurrence after compression.
    texts = body_topic_texts(body)
    if not texts or len(texts) != len(retained) or len(set(texts)) != len(texts):
        return False
    for key in retained:
        ordinal = int(key.rsplit("-", 1)[1])
        for index, text in enumerate(texts):
            if topic_id(text, ordinal) == key:
                texts.pop(index)
                break
        else:
            return False
    return True


def verify_compiled_body(output: dict, metrics: dict, body: str) -> None:
    verifier = verifier_module()
    verifier.require_output_degradation(output)
    raw = body.encode()
    require_fact(set(output) == {"schema", "exact_head_sha", "original_bytes", "final_bytes",
                 "original_item_count", "final_item_count", "selected_mode", "retained_topic_ids",
                 "dropped_topics", "max_bytes", "max_bullets"}
                 and all(set(topic) == {"topic_id", "reason"} for topic in output["dropped_topics"])
                 and output["exact_head_sha"] == metrics["head"]
                 and output["max_bytes"] == verifier.MAX_PR_REVIEW_BODY_BYTES
                 and output["max_bullets"] == verifier.MAX_PR_REVIEW_BODY_BULLETS
                 and output["final_bytes"] == len(raw)
                 and ("github_review_body_sha256" not in metrics
                      or metrics["github_review_body_sha256"] == hashlib.sha256(raw).hexdigest()),
                 "invalid_compiler_output")
    mode, retained, dropped = output["selected_mode"], output["retained_topic_ids"], output["dropped_topics"]
    if mode == "full":
        valid = not dropped and output["original_bytes"] == len(raw) and retained == full_body_topics(body)
    else:
        valid = reduced_body_matches(output, body)
    require_fact(valid, "invalid_compiler_output_mode")


def verify_prepared_metrics(metrics: dict, prepared: bool, intent: dict) -> None:
    # Use the postable surface, not the initial findings or artifact text.
    # A private preparation has the same byte and comment accounting.
    body = intent.get("body") if prepared else ""
    comments = intent.get("comments") if prepared else []
    require_fact(isinstance(body, str) and isinstance(comments, list)
                 and (not prepared or bool(comments or body.strip())), "invalid_prepared_surface")
    expected = {"prepared_inline_comments": len(comments), "github_review_comments": len(comments),
                "prepared_review_body": bool(body.strip()), "github_review_body_bytes": len(body.encode("utf-8"))}
    require_fact(all(same(value, metrics.get(key)) for key, value in expected.items()),
                 "prepared_metrics_mismatch")


def verify_completed_run(packet: Packet, resolved: dict) -> dict | None:
    # The stream appends across retries. A newer start invalidates an older
    # completion. Only the last completed generation can support this plan.
    current = completed = terminal = None
    for row in lines(packet, "events.ndjson"):
        kind = row.get("kind")
        require_fact(isinstance(kind, str), "run_event_mismatch")
        if kind == "run_started":
            current, completed, terminal = row.get("payload"), None, None
            require_fact(isinstance(current, dict) and type(current.get("dry_run")) is bool
                         and isinstance(current.get("run_pass"), str), "run_event_mismatch")
        elif kind == "terminal_state":
            require_fact(current is not None and terminal is None and isinstance(row.get("payload"), dict),
                         "run_event_mismatch")
            terminal = row["payload"]
        elif kind == "run_finished":
            require_fact(current is not None, "run_event_mismatch")
            current, completed = None, current
    require_fact(completed is not None and completed["dry_run"] is resolved["dry_run"]
                 and completed["run_pass"] == resolved["run_pass"]
                 and all(isinstance(completed.get(field), str) and completed[field] == resolved.get(key)
                         for field, key in (("base", "base"), ("head", "head"), ("profile", "profile_name"))),
                 "run_event_mismatch")
    if "run_policy" in resolved:
        require_fact(completed.get("run_policy_sha256") == json_digest(resolved["run_policy"]), "run_policy_mismatch")
    else:
        require_fact("run_policy_sha256" not in completed, "run_policy_mismatch")
    return terminal


class Finalization:
    """Rebuild the shadow record from the same bounded snapshot as TaskLedger replay."""

    def raw(self, name: str, *, publication: bool = False) -> bytes:
        data = self.packet.read(name, True)
        require_fact(data is not None, "missing_finalization_input")
        (self.delivery_sources if publication else self.run_sources)[name] = hashlib.sha256(data).hexdigest()
        return data

    def data(self, name: str, *, publication: bool = False) -> Any:
        return strict_json(self.raw(name, publication=publication))

    def __init__(self, packet: Packet, binding: dict, verified_proofs: set[str]):
        self.packet, self.revision = packet, binding
        self.verified_proofs = verified_proofs
        self.run_sources, self.delivery_sources = {}, {}
        self.admission = self.data("input/revision-admission.json")
        self.gate = self.data(GATE_SOURCE, publication=True)
        self.plan = self.data("plan.json")
        self.resolved = self.data("resolved-plan.json")
        self.config = self.data("effective-config.json")
        self.metrics = self.data("review/metrics.json")
        terminal = verify_completed_run(packet, self.resolved)
        if "run_policy" in self.resolved:
            require_fact(same(terminal, {"status": self.metrics["terminal_state"],
                                         "review_payload_status": self.metrics["review_payload_status"]}),
                         "run_event_mismatch")
        self.compiler = self.data("review/final_compiler_input.json")
        self.limit = self.resolved["selectors"]["max_inline_comments"]
        self.selected = selected_inline_comments(self.compiler["inline_comments"], self.limit)
        self.anchors = InlineAnchors(self.selected if self.gate["prepared_delivery"]["kind"] == "prepared" else [])
        self.run_pass = verify_run_pass(self.resolved, self.metrics)
        self.run_policy = verify_run_policy(self.resolved, self.metrics, self.config)
        dry = self.resolved["dry_run"]
        dirty = self.admission["worktree_dirty"]
        require_fact(type(dry) is bool and type(dirty) is bool and same(
            self.data("review/execution_checkout.json"),
            {"schema": "ub-review.execution_checkout.v1", "revision": binding,
             "scope": "objects_only" if dry else "executed", "admission_dirty": dirty,
             "tracked_at_completion": "not_executed" if dry else "unverified" if dirty else "clean_visible_index"}),
            "unverified_execution_checkout")
        self.accounting = self.data(ACCOUNTING)
        self.proofs = self.data(PROOFS)
        self.requests = self.data("review/proof_requests.json")
        self.history = self.data(PORTFOLIO_PLAN)
        self.terminal = self.data(PORTFOLIO)
        self.gates = self.data("review/tool-gate-outcomes.json")
        self.tasks = {t["task_id"]: t for t in self.accounting["tasks"]}
        self.sensors = {}
        require_fact(self.resolved["shadow_outcome"] == OUTCOME_SCHEMA and binding
                     and all(same(doc["revision"], binding) for doc in
                             (self.accounting, self.gate, self.history, self.terminal)),
                     "stale_finalization_revision")
        pins = [PORTFOLIO, PORTFOLIO_PLAN, PROOFS]
        if self.tasks or packet.read("task_ledger_events.ndjson") is not None:
            pins.extend(["task_ledger_events.ndjson", "review/task_ledger_snapshot.json"])
        for sensor in self.plan["sensors"]:
            name = component(sensor["id"])
            path = f"sensors/{name}/ub-review-sensor-status.json"
            self.sensors[name] = self.data(path)
            pins.append(path)
        require_fact(len(pins) == len(set(pins)) and same(self.accounting["source_sha256"], {
            key: hashlib.sha256(self.raw(key)).hexdigest() for key in pins}), "stale_accounting_inputs")

    def resolved_policy(self) -> None:
        profile = self.data("resolved-profile.json")
        tools = self.data("resolved-tools.json")
        config, plan = self.config, self.resolved
        selected = config["profiles"].get(config["profile"], config["profiles"].get("gh-runner"))
        name = selected["name"]
        require_fact(profile["schema"] == "ub-review.resolved_profile.v1"
                     and profile["selected_profile"] == profile["selected_runtime_profile"] == name
                     and self.plan["profile_name"] == plan["profile_name"] == plan["runtime_profile"] == name
                     and self.metrics["runtime_profile"] == name
                     and profile["selected_review_profile"] == plan["review_profile"] == config["review_profile"]
                     and same(profile["profile"], selected)
                     and all(same(profile[k], config[k]) for k in ("repo", "review", "review_body", "gate", "proof", "tools"))
                     and all(same(selected[k], plan[k]) for k in ("guards", "limits", "budgets", "trusted_repo"))
                     and same(plan["posting"], config["review"]) and same(plan["review_body"], config["review_body"]),
                     "mismatched_resolved_profile")
        status = self.data("tool-status.json")
        require_fact(status["schema"] == "ub-review.tool_status.v1" and status["runtime_profile"] == name
                     and same(self.data("review/tool-status.json"), status)
                     and same(self.data("review/resolved-tools.json"), tools),
                     "mismatched_tool_mirrors")
        selected = capture_validation(self.packet, "tool-status.json", lambda:
            verifier_module().queue_inventory(status["tools"], plan), "invalid_queue_selection")
        require_fact(selected is not None and {t["id"] for t in status["tools"]} == set(config["tools"])
                     and {t["id"] for t in selected} == set(self.sensors), "invalid_queue_selection")
        for row in selected:
            current = self.sensors[row["id"]]
            require_fact(all(same(row.get(k), current.get(k)) for k in
                             ("required", "status", "reason", "exit_code", "timed_out")), "invalid_tool_observation")
        resolved = {entry["id"]: entry for entry in tools["tools"]}
        sensors = {s["id"]: s for s in self.plan["sensors"]}
        require_fact(tools["schema"] == "ub-review.resolved_tools.v1" and tools["runtime_profile"] == name
                     and len(resolved) == len(tools["tools"]) and set(resolved) == set(config["tools"]),
                     "mismatched_resolved_tools")
        for key, tool in config["tools"].items():
            entry, sensor = resolved[key], sensors.get(key, {})
            require_fact(all(same(entry.get(k), tool.get(k)) for k in (
                "command", "enabled", "class", "artifact_budget_mb", "requires_lease", "gate"))
                and entry["required_if"] == tool["default"] and entry["runtime_profile"] == name
                and entry["required"] is sensor.get("required", False)
                and entry["planned_run"] is sensor.get("run", False)
                and same(entry["timeout_sec"], sensor.get("timeout_sec", tool["timeout_sec"])),
                "mismatched_resolved_sensor")

    def diff_chunks(self, name: str):
        """Stream the two large diff files without expanding the general JSON reader."""
        packet = self.packet
        target = packet.path(name)
        require_fact(name in ("input/diff.patch", "input/diff-context.json") and target.is_file()
                     and name not in packet.raw and len(packet.raw) < MAX_INPUT_FILES, "invalid_diff_stream")
        packet.raw[name] = None  # A streamed source must not later be read as a decoded document.
        size, sha = 0, hashlib.sha256()
        with target.open("rb") as stream:
            while data := stream.read(min(65536, MAX_FILE_BYTES, MAX_INPUT_BYTES - packet.total + 1)):
                size += len(data)
                packet.total += len(data)
                require_fact(packet.total <= MAX_INPUT_BYTES, "diff_input_budget")
                sha.update(data)
                yield data
        self.run_sources[name] = sha.hexdigest()
        packet.sources[name] = {"path": name, "bytes": size, "sha256": sha.hexdigest()}
        packet.coverage[name] = "read"

    def diff_identity(self, files: list[str], expected: str, anchors: InlineAnchors | None = None) -> tuple[dict, str, dict]:
        # Verify the actual patch and reproduce the exact pretty-printed
        # DiffContext stream, including multi-byte characters across chunks.
        prefix = {"base": self.plan["base"], "head": self.plan["head"], "changed_files": files, "patch": ""}
        context = hashlib.sha256(json.dumps(prefix, indent=2, ensure_ascii=False).encode()[:-3])
        decoder = codecs.getincrementaldecoder("utf-8")()
        sha = hashlib.sha256(b"ub-review.revision-identity.diff.v1\0")
        overlap = max(map(len, RISK_TOKENS)) - 1
        tail, native = b"", False
        for data in self.diff_chunks("input/diff.patch"):
            sha.update(data)
            decoded = decoder.decode(data)
            if anchors is not None:
                anchors.feed(decoded)
            context.update(json.dumps(decoded, ensure_ascii=False)[1:-1].encode())
            if not native:
                text = tail + data.lower()
                native = any(token.encode() in text for token in RISK_TOKENS)
                tail = text[-overlap:]
        decoder.decode(b"", final=True)
        if anchors is not None:
            anchors.finish()
        require_fact(expected == sha.hexdigest(), "stale_diff_inputs")
        flags, category, mix = diff_scope(files, native)
        suffix = json.dumps({"flags": flags, "diff_class": category}, indent=2).encode()
        context.update(b'",' + suffix[1:])
        path = "input/diff-context.json"
        for _ in self.diff_chunks(path):
            pass
        require_fact(context.hexdigest() == self.run_sources[path], "stale_diff_context")
        return flags, category, mix

    def scope(self) -> tuple[dict, list]:
        self.resolved_policy()
        files = self.plan["changed_files"]
        listing = self.raw("input/changed-files.txt")
        fields = dict(line.split("=", 1) for line in self.admission["identity_canonical"].splitlines()[1:])
        changed = b"".join(path.encode() + b"\0" for path in sorted(set(files)))
        require_fact(listing == "\n".join(files).encode()
                     and fields["changed_paths"] == hashlib.sha256(
                         b"ub-review.revision-identity.changed-paths.v1\0" + changed).hexdigest(), "stale_diff_inputs")
        self.publication_head = fields["head"].split()[0]
        self.base = fields["base"].split()[0]
        flags, category, mix = self.diff_identity(files, fields["diff"], self.anchors)
        require_fact(same(self.metrics["diff_flags"], flags) and self.plan["diff_class"] == category
                     and all(same(self.plan[key], self.resolved[key]) for key in
                             ("base", "head", "sensors", "lanes", "diff_class", "language_mix"))
                     and all(same(self.plan["language_mix"][k], v) for k, v in mix.items())
                     and same(self.resolved["gate"], self.config["gate"]), "invalid_required_scope")
        required = self.config["proof"]["required"]
        matched = selected_proofs(required, category, mix)
        require_fact(same(self.resolved["proof_policy"], {
            "schema": "ub-review.proof_policy_resolution.v1", "required": required, "matched_required": matched
        }), "proof_policy_resolution_mismatch")
        return flags, matched

    def physical(self, task_id: str, path: str, status: dict, success: bool) -> bool:
        row = self.tasks[task_id]
        terminal = "Succeeded" if success else "DeterministicFailure"
        return (row["authority"] == "Required" and row["process_started"] is True
                and row["revision_digest"] == self.revision["digest"]
                and row["state"] == {"ResourcesReleased": terminal} and row["receipt_reference"] == path
                and row["observation"]["path"] == path and status["timed_out"] is False
                and integer(status["exit_code"]) and (status["exit_code"] == 0) == success
                and all(same(row["observation"][k], status[k]) for k in ("timed_out", "status", "exit_code")))

    def threshold(self, name: str, status: dict, limit: int) -> dict | None:
        path = f"sensors/{name}/gate-decision.json"
        entry, = [x for x in self.gates["outcomes"] if x["tool"] == name]
        require_fact(entry["sensor_status"] == "ok" and entry["required"] is True and entry["planned_run"] is True
                     and same(entry["policy"], status["gate"]), "invalid_threshold_policy")
        value = None
        if self.packet.read(path) is not None:
            if name == "ripr":
                require_fact(self.raw(path) == self.raw("sensors/ripr/stdout.txt"), "changed_ripr_badge")
            try:
                raw = self.data(path)
                value = threshold_count(raw) if isinstance(raw, dict) else None
            except ValueError:
                pass
        if value is None or (not value[1] and value[0] <= limit):
            require_fact(entry["evaluated"] is False, "incomplete_tool_threshold")
            return None
        count, complete = value
        require_fact(entry["evaluated"] is True and same(entry["metrics"]["new_unsuppressed"], count)
                     and entry["outcome"] == ("failed" if count > limit else "passed"), "invalid_tool_threshold")
        return {"count": count, "complete": complete}

    def sensor(self, name: str, tool: dict, plan: dict | None) -> tuple[str, str] | str:
        if plan is None:
            return "missing"
        status = self.sensors[name]
        path = f"sensors/{name}/ub-review-sensor-status.json"
        require_fact(status["required"] is True and same(status["timeout_sec"], plan["timeout_sec"])
                     and same(status.get("gate"), plan.get("gate")), "invalid_sensor_policy")
        if status["timed_out"] or status["status"] == "timed_out":
            return "timed_out"
        if not plan["run"] or status["status"] == "skipped":
            return "deferred"
        if status["status"] not in ("ok", "failed") or status["exit_code"] is None:
            return "analyzer_unavailable"
        success = status["status"] == "ok"
        if not self.physical(f"sensor-{name}", path, status, success):
            return "invalid_receipt"
        command = status["command"]
        if not tool["enabled"] or not sensor_executor(name, tool["command"], command):
            return "executor_mismatch"
        stdout = self.raw(f"sensors/{name}/stdout.txt")
        stderr = self.raw(f"sensors/{name}/stderr.txt")
        verdict, threshold = "satisfied", None
        if name == "cargo-test":
            marked = "cargo_harness_identity" in status
            if ((marked and status["cargo_harness_identity"] != "ub-review.cargo_workspace_harnesses.v1")
                    or not verifier_module().cargo_cases_in_streams(
                        stdout, stderr, command.split(), success, workspace_sensor=marked)):
                return "invalid_receipt" if success else "runner_unavailable"
        if success and name in ("cargo-check", "cargo-clippy", "cargo-doc") and not cargo_built(stderr):
            return "invalid_receipt"
        if not success:
            if not violation_witness(name, stdout, stderr, status["exit_code"]):
                return "runner_unavailable"
            verdict = "violation"
        elif tool.get("gate") is not None:
            limit = tool["gate"].get("max_new_unsuppressed")
            if not integer(limit):
                return "unsupported"
            threshold = self.threshold(name, status, limit)
            if threshold is None:
                return "analyzer_unavailable"
            if threshold["count"] > limit:
                verdict = "violation"
        return (json_digest({"sensor": name, "command": command, "exit_code": status["exit_code"],
                             "stdout": hashlib.sha256(stdout).hexdigest(), "stderr": hashlib.sha256(stderr).hexdigest(),
                             "threshold": threshold}), verdict)


    def proof(self, name: str, policy: dict) -> tuple[str, str] | str:
        lane = "intelligent-ci-policy"
        matched = [request for request in self.requests
                   if request["lane"] == lane and request["required"] is True and name in request["requested_by"]]
        if not matched:
            return "missing"
        request, = matched
        request_id = component(request["id"])
        task = self.tasks["proof-request-" + request_id]
        require_fact(task["authority"] == task["source"] == "Required" and lane in request["requested_by"]
                     and all(same(request[k], policy[k]) for k in ("command", "cost", "timeout_sec")),
                     "invalid_policy_consumer")
        linked = [(i, row) for i, row in enumerate(self.proofs) if request_id in row["request_ids"]]
        if not linked:
            if request["status"] in ("invalid", "unsupported"):
                return "unsupported"
            return "deferred" if request["status"] in ("deferred", "skipped_profile", "skipped_budget") else "missing"
        if len(linked) != 1:
            return "invalid_receipt"
        index, proof = linked[0]
        pid = component(proof["id"])
        require_fact(pid in self.verified_proofs and proof["revision"] == self.revision
                     and proof["base"] == self.plan["base"] and proof["head"] == self.plan["head"]
                     and {name, lane}.issubset(proof["requested_by"]), "invalid_proof_binding")
        if not (any(row["required"] is True and row["task_id"] == pid and row["kind"] == proof["kind"]
                    and request_id in row["request_ids"] for stage in self.history["rounds"] for row in stage["decisions"])
                and any(row["id"] == pid and row["kind"] == proof["kind"] and request_id in row["request_ids"]
                        and row["receipt_state"] == "receipt_recorded" for row in self.terminal["candidates"])):
            return "missing"
        result, commands = proof["result"], proof["commands"]
        streams = {}
        for row in commands:
            side = row["side"]
            require_fact(side in ("head", "base-plus-tests") and side not in streams, "invalid_proof_command_side")
            prefix = f"proof/{pid}/{side}/"
            streams[side] = {}
            for stream in ("stdout", "stderr"):
                path = prefix + stream + ".txt"
                require_fact(row[stream].replace("\\", "/") == path, "invalid_proof_stream")
                streams[side][stream] = self.raw(path)
            if "cargo_test_inputs_sha256" in row:
                require_fact(row["cargo_test_inputs_sha256"] == hashlib.sha256(
                    self.raw(prefix + "cargo-test-inputs.json")).hexdigest(), "invalid_cargo_witness")
            if side == "base-plus-tests":
                for filename in ("base-plus-tests.patch", "base-plus-tests-selection.json"):
                    if self.packet.read(prefix + filename) is not None:
                        self.raw(prefix + filename)
        if result == "timed_out":
            return "timed_out"
        if result in ("skipped_profile", "skipped_budget"):
            return "deferred"
        if result in ("test_execution_unproven", "non_discriminating", "base_patch_failed"):
            return "invalid_receipt"
        if result not in ("head_failed", "head_passed", "discriminating"):
            return "runner_unavailable"
        violation = result == "head_failed"
        if (request["status"] == "satisfied") == violation or task["state"] != {"TerminallyDeclined": "Superseded"}:
            return "invalid_receipt"
        command = policy["command"]
        argv = command.split()
        test = policy["cost"] == "focused-test" and proof["kind"] in ("focused-red-green", "focused-head")
        build = policy["cost"] == "focused-build" and proof["kind"] == "focused-build"
        display = focused_display(argv, test)
        if not (test or build) or display is None:
            return "unsupported"
        receipts = {}
        for offset, row in enumerate(commands):
            side = row["side"]
            passed = side == "head" and not violation
            if (row["command"] != display or row["env"] != {} or not integer(row["timeout_sec"])
                    or not 0 < row["timeout_sec"] <= policy["timeout_sec"]):
                return "executor_mismatch"
            path = f"{PROOFS}#/{index}/commands/{offset}"
            task_id = f"proof-command-{pid}-{side}"
            if (not self.physical(task_id, path, row, passed)
                    or row["status"] != ("passed" if passed else "failed")
                    or not same(self.tasks[task_id]["observation"]["proof"],
                                {"receipt_id": pid, "kind": proof["kind"], "side": side, "result": result})):
                return "invalid_receipt"
            stdout, stderr = streams[side]["stdout"], streams[side]["stderr"]
            if test and not verifier_module().cargo_cases_in_streams(stdout, stderr, argv, passed):
                return "invalid_receipt"
            if build and not violation and argv[1] in ("build", "check", "doc") and not cargo_built(stderr):
                return "invalid_receipt"
            if build and violation:
                expired = argv[1] == "xtask" and row["exit_code"] == 1 and expired_exception(stderr)
                compiler = argv[1] in ("build", "check", "doc") and violation_witness("cargo-check", stdout, stderr, row["exit_code"])
                if not (expired or compiler):
                    return "runner_unavailable"
            receipts[side] = {"command": command, "exit_code": row["exit_code"],
                              "stdout": hashlib.sha256(stdout).hexdigest(), "stderr": hashlib.sha256(stderr).hexdigest(),
                              "cargo_test_inputs_sha256": row.get("cargo_test_inputs_sha256")}
        return json_digest({"result": result, "commands": receipts}), "violation" if violation else "satisfied"

    def deterministic(self) -> tuple[dict, list, str, dict]:
        flags, matched = self.scope()
        inventory, executors, observations = {}, {}, {}
        tools = self.config["tools"]
        sensors = {s["id"]: s for s in self.plan["sensors"]}
        require_fact(set(sensors) <= set(tools), "unregistered_sensor")
        for key, tool in tools.items():
            applies_here = applies(tool, flags)
            sensor = sensors.get(key)
            require_fact(tool["id"] == key and (sensor is None or (
                sensor["required"] is applies_here and sensor["command"] == tool["command"]
                and same(sensor.get("gate"), tool.get("gate")))), "inconsistent_sensor_requirement")
            if applies_here:
                name = "sensor:" + key
                inventory[name] = {"command": tool["command"], "trigger": tool["default"], "enabled": tool["enabled"],
                                   "timeout_sec": tool["timeout_sec"], "gate": tool.get("gate")}
                executors[name] = name
                observations[name] = self.sensor(key, tool, sensor)
        for offset, rule in enumerate(matched):
            if not rule["required"]:
                continue
            name = "proof-policy:" + (rule["id"].strip() or f"required-{offset}")
            require_fact(name not in inventory and re.fullmatch(r"[-a-zA-Z0-9_./:@+~#]+", name) is not None,
                         "duplicate_or_invalid_obligation")
            command = rule["command"].strip().replace("\r", " ").replace("\n", " ")
            cost = proof_cost(rule.get("cost"), command)
            inventory[name] = {"command": command, "languages": rule["languages"], "diff_classes": rule["diff_classes"],
                               "cost": cost, "timeout_sec": max(1, min(900, rule["timeout_sec"]))}
            executors[name] = f"proof:{cost}"
            observations[name] = self.proof(name, inventory[name])
        if "policy_errors" in self.config:
            inventory["policy"], executors["policy"], observations["policy"] = {"invalid": True}, "policy", "policy_mismatch"
        if self.admission["worktree_dirty"] is not False:
            observations = {name: "stale_revision" for name in observations}
        sha = json_digest({"schema": "ub-review.deterministic_policy.v1", "checks": inventory})
        obligations = dict(sorted(executors.items()))
        policy = {"schema": "ub-review.required_policy.v1", "policy_sha256": sha,
                  "obligations": [{"id": key, "executor": executor} for key, executor in obligations.items()]}
        required, results, receipts, gaps = [], [], {}, set()
        for name, executor in obligations.items():
            item = observations[name]
            if isinstance(item, str):
                receipts[name] = {"state": "unavailable", "reason": item}
                result = {"unavailable": item}
                gaps.add(item)
            else:
                checksum, result = item
                receipts[name] = {"state": "receipt", "revision": self.revision, "policy_sha256": sha,
                                  "executor": executor, "receipt_sha256": checksum, "verdict": result}
            required.append({"id": name, "terminal": receipts[name]})
            results.append({"id": name, "result": result})
        health = ("runner_unavailable" if gaps & {"runner_unavailable", "timed_out"} else
                  "analyzer_unavailable" if gaps or not obligations else "complete")
        ci = ("fail" if any(r["result"] == "violation" for r in results) else
              "pass" if results and not gaps else "not_proven")
        # Rust serializes structs in declared order and sorted maps by key.
        # Never inherit key order from the input packet.
        inputs = {"revision": self.revision, "policy_sha256": sha, "obligations": obligations, "receipts": receipts}
        raw = json.dumps(inputs, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()
        checksum = hashlib.sha256(b"ub-review.ci-evidence-inputs.digest.v1\0" + raw).hexdigest()
        return policy, required, health, {"ci_inputs_sha256": checksum, "ci_evidence_result": ci, "obligations": results}


    def incomplete_reporter(self, findings: bool) -> bool:
        reasons = [row for row in self.gate["reasons"] if row["kind"] in ("reporter-verdict", "reporter-evidence")]
        if not self.config["gate"]["review_forward"]:
            require_fact(not reasons, "unexpected_reporter_reason")
            return False
        path = "review/reporter_resolution.json"
        resolution = self.data(path)
        require_fact(resolution["schema"] == "ub-review.reporter_resolution.v1"
                     and same(resolution["revision"], self.revision), "stale_reporter_resolution")
        selected = resolution["selected"]
        kind, receipt, missing = "reporter-evidence", selected.get("receipt", path), True
        if selected == {"state": "absent"}:
            reason = "reporter-absent"
        elif selected["state"] == "unusable":
            reason = selected["kind"]
            require_fact(reason in ("reporter-stale-head", "reporter-malformed")
                         and receipt.startswith("review/threads/reporter/"), "invalid_reporter_gap")
        else:
            thread = self.data("review/threads/reporter/thread.json")
            name = thread["latest_turn"]
            require_fact(selected["state"] == "selected" and re.fullmatch(r"turn-[0-9]{3,10}", name)
                         and name == f"turn-{int(name[5:]):03d}" and int(name[5:]) <= 0xffffffff
                         and receipt == f"review/threads/reporter/{name}.json", "invalid_selected_reporter_turn")
            turn = self.data(receipt)
            verdict = turn["verdict"]
            require_fact(thread["schema"] == "ub-review.lane_thread.v1" and thread["lane"] == "reporter"
                         and isinstance(thread["cohort_id"], str) and isinstance(thread["terminal_reason"], str)
                         and isinstance(thread["turns"], list) and all(isinstance(item, str) for item in thread["turns"])
                         and thread["latest_turn_ref"] == receipt and thread["turns"][-1] == name
                         and isinstance(turn["prompt_packet_path"], str)
                         and isinstance(turn["routed_evidence_refs"], list)
                         and all(isinstance(item, str) for item in turn["routed_evidence_refs"])
                         and isinstance(turn["response_summary"], str)
                         and turn["response_summary"] == thread["latest_conclusion"]
                         and turn["schema"] == "ub-review.reporter_thread.v1" and turn["stage"] == "reporter"
                         and same(turn["turn"], int(name[5:])) and turn["receipt_ref"] == receipt
                         and turn["head_sha"] == self.revision["reviewed_commit"]
                         and isinstance(turn["thread_id"], str) and turn["thread_id"]
                         and all(same(turn[key], thread[key]) for key in ("thread_id", "verdict", "head_sha"))
                         and verdict == selected["verdict"], "mismatched_reporter_authority")
            if verdict == "clear":
                require_fact(not reasons, "unexpected_reporter_reason")
                return False
            if verdict == "changes_requested":
                reason, kind, missing = "reporter-changes-requested", "reporter-verdict", not findings
            else:
                reason = {"uncertain": "reporter-uncertain", "none": "reporter-verdict-missing"}[verdict]
        require_fact(len(reasons) == 1 and reasons[0]["kind"] == kind and reasons[0]["id"] == reason
                     and reasons[0]["receipt"] == receipt, "invalid_reporter_reason")
        return missing

    def review(self) -> tuple[dict, str, Any, bool]:
        report = self.data("review/review.json")
        state = self.data("review/terminal_state.json")
        graph = self.data("review/claim_graph.json")
        stages = self.data("review/model_stages.json")
        self.raw("model_stages.ndjson")
        lanes = report["model_lanes"]
        require_fact(same(stages, lines(self.packet, "model_stages.ndjson"))
                     and len(lanes) <= len(stages)
                     and all(s["schema"] == "ub-review.model_stage.v1" and s["revision"] == self.revision
                             for s in stages), "stale_model_stages")
        statuses, primary, usable, inapplicable = {}, set(), 0, 0
        observed = set()
        for lane, stage in zip(lanes, stages):
            require_fact(all(same(lane.get(key), stage.get(key)) for key in
                             ("lane", "status", "reason", "provider", "model", "endpoint_kind", "duration_ms",
                              "http_status", "response_shape", "cache_usage")), "model_stage_mismatch")
            name = lane["lane"]
            metadata = {"proof-planner": ("proof-planner", "primary"), "refuter": ("refuter", "tertiary")}
            require_fact(isinstance(name, str) and name not in observed
                         and (stage["source"], stage["stage"]) == metadata.get(name, ("model-lane", "primary")),
                         "invalid_model_lane")
            observed.add(name)
            status = lane["status"]
            statuses[status] = statuses.get(status, 0) + 1
            if (name == "refuter" and status == "skipped" and same(lane["attempt_count"], 0)
                    and lane["reason"] == "no inline candidates passed guardrails before refuter"
                    and report["inline_comments"] == []):
                inapplicable += 1
            if status in ("ok", "degraded"):
                usable += 1
                if stage["source"] == "model-lane":
                    primary.add(name)
        models, metrics = self.metrics["models"], self.metrics
        issues, sensors = report["missing_or_failed_model_evidence"], report["missing_or_failed_sensor_evidence"]
        budget = sum(item["status"] == "skipped" and "budget" in item["reason"] for item in issues)
        disabled = report["model_mode"] == "off"
        disposition = ("disabled" if disabled else "unscheduled" if not lanes else "unavailable" if not usable else
                       "partial" if usable < len(lanes) else "available")
        require_fact(same(self.gate["model_coverage"], {
            "lanes_total": len(lanes), "lanes_usable": usable, "disposition": disposition,
            "budget_exhausted_lanes": budget, "budget_exhausted": budget > 0})
            and same(models["model_lane_status_counts"], statuses)
            and same(models["model_lanes"], len(lanes)) and same(state["model_lanes"], len(lanes))
            and same(state["usable_model_lanes"], usable), "invalid_review_coverage")
        # Metrics mirror the initial review. The terminal decision sees the
        # reconciled final compiler input, including any follow-up evidence.
        compiler_path = "review/final_compiler_input.json"
        compiler = self.compiler
        follow_up = self.data("review/follow_up_evidence.json")
        reconciliation = self.data("review/compiler_reconciliation.json")
        require_fact(follow_up["schema"] == "ub-review.follow_up_evidence.v1"
                     and all(same(compiler[k], report[k]) for k in ("model_lanes", "proof_receipts",
                         "missing_or_failed_sensor_evidence", "missing_or_failed_model_evidence")),
                     "invalid_compiler_sources")
        capture_validation(self.packet, compiler_path, lambda: verifier_module().require_final_compiler_input(
            self.packet.root, report, follow_up, graph,
            reader=lambda path: self.data(path.relative_to(self.packet.root).as_posix())),
            "invalid_compiler_reconciliation")
        inline = len(compiler["inline_comments"])
        summaries = compiler["summary_only_findings"]
        require_fact(len(reconciliation["retained_surfaces"]) == inline + len(summaries),
                     "invalid_compiler_counts")
        material = sum(verifier_module().substantive_summary_finding(row) for row in summaries)
        require_fact(same(state["substantive_summary_only_findings"], material) and same(state, report["terminal_state"])
                     and state["status"] == self.gate["terminal_status"] == metrics["terminal_state"]
                     and state["model_mode"] == report["model_mode"] and state["diff_class"] == self.plan["diff_class"]
                     and graph["schema"] == "ub-review.claim_graph.v1" and graph["revision"] == self.revision
                     and graph["head_sha"] == metrics["head"] == self.plan["head"] and metrics["base"] == self.plan["base"]
                     and all(report[k] == metrics[k] for k in ("mode", "posting", "model_mode", "run_pass", "shared_context_id"))
                     and same(report["proof_requests"], self.requests) and same(report["proof_receipts"], self.proofs)
                     and same(state["proof_receipts"], len(self.proofs))
                     and same(state["inline_comments"], len(self.selected))
                     and same(self.limit, metrics["max_inline_comments"]) and same(self.limit, report["max_inline_comments"])
                     and same(metrics["inline_comments"], len(report["inline_comments"]))
                     and same(state["summary_only_findings"], len(summaries))
                     and same(metrics["summary_only_findings"], len(report["summary_only_findings"]))
                     and same(state["evidence_gaps"], len(issues) + len(sensors))
                     and same(metrics["missing_or_failed_model_evidence"], len(issues))
                     and same(metrics["missing_or_failed_sensor_evidence"], len(sensors)), "invalid_review_projection")
        incomplete_reporter = self.incomplete_reporter(bool(inline or material))
        if disabled:
            require_fact(not usable and same(models["model_lane_calls_attempted"], 0), "disabled_review_has_activity")
            return {"state": "disabled"}, "not_proven", "disabled", False
        required = report["mode"] == "review-byok" or self.config["gate"]["review_forward"]
        policy = "required" if required else "advisory"
        planned = [lane["id"] for lane in self.plan["lanes"]]
        if not primary:
            malformed = any(row["lane"] in planned and integer(row.get("http_status"))
                            and 200 <= row["http_status"] < 300 for row in lanes)
            reason = ("no_applicable_lane" if not planned or not lanes else
                      "budget_exhausted" if budget or "skipped_budget" in statuses else
                      "malformed_response" if malformed else "provider_unavailable")
            return ({"state": "unavailable", "policy": policy, "reason": reason}, "not_proven",
                    {"unavailable": reason}, required)
        limited = (incomplete_reporter or reconciliation["status"] != "ok" or len(primary) != len(planned) or primary != set(planned)
                   or usable + inapplicable != len(lanes) or "degraded" in statuses
                   or issues or sensors or state["status"] == "failed-to-review")
        if (inline or material) and limited:
            return {"state": "partial_findings", "policy": policy}, "findings", "partial", required
        result = "findings" if inline or material else "limited" if limited else "clean"
        return {"state": "evaluated", "policy": policy, "result": result}, result, "evaluated", required and result == "limited"

    def delivery(self) -> tuple[dict, str]:
        # CurrentDelivery has independently replayed physical comment IDs,
        # replies, attempt reservations, prepared bytes and response semantics.
        state = self.packet.coverage["publication_boundary"]
        prepared = self.gate["prepared_delivery"]["kind"] == "prepared"
        path = "review/github-review.json" if prepared else "review/github-review-skip.json"
        intent = self.data(path)
        verify_posting_policy(self.config, self.gate, self.metrics, prepared, intent)
        verify_prepared_metrics(self.metrics, prepared, intent)
        if prepared:
            # Older v1 manifests predate the explicit prepared-body digest.
            # Both generations require the compiler receipt and charge its bytes.
            output_path = "review/output_degradation.json"
            if "github_review_body_sha256" in self.metrics:
                output = self.data(output_path)
            else:
                output = strict_json(self.packet.read(output_path, True))
            capture_validation(self.packet, output_path,
                               lambda: verify_compiled_body(output, self.metrics, intent["body"]),
                               "invalid_compiler_output")
            require_fact(set(intent) == {"event", "body", "comments"} and
                         same(intent["comments"], self.anchors.projected(self.selected)), "invalid_prepared_comments")
            capture_validation(self.packet, path, lambda: verifier_module().require_prepared_review(
                intent, self.packet.root / path, self.limit,
                self.config["review_body"]["summary_only_body"] != "suppress"),
                "invalid_prepared_surface")
        require_fact(state in ("unknown", "failed", "confirmed", "not_needed", "prepared")
                     and self.gate["delivery_result"] == state, "unresolved_current_delivery")
        require_fact(self.run_sources[path] == self.gate["prepared_delivery"]["sha256"], "changed_intent")
        current = "review/post-current.json"
        if self.packet.read(current) is not None:
            marker = self.data(current, publication=True)
            chosen = marker["receipt"]["file"]
            require_fact(chosen in ("post-result.json", "post-error.json")
                         and marker["publication_head"] == self.publication_head, "unbound_current_receipt")
            source = "review/" + chosen
            selected = self.data(source, publication=True)
            require_fact(self.delivery_sources[source] == marker["receipt"]["sha256"] and
                         json_digest(selected) == self.gate["delivery_receipt_sha256"], "changed_current_receipt")
            for file in ("delivery-attempt", "delivery-retry-decisions", "delivery-transaction",
                         "delivery-revision-binding", "delivery-receipts", "delivery-reconciliation",
                         "delivery-reply-receipts", "github-review-post-payload", "delivery-pending-review-payload",
                         "delivery-pending-review-comments", "delivery-submit-review-payload"):
                path = "review/" + file + ".json"
                if self.packet.read(path) is not None:
                    self.data(path, publication=True)
            if state == "confirmed":
                return {"state": "confirmed", "revision": self.revision, "pr_head_commit": self.publication_head,
                        "receipt_sha256": self.delivery_sources[source]}, state
        require_fact(state != "confirmed", "unbound_confirmation")
        if state == "unknown":
            state = "not_needed" if self.metrics["posting"] == "artifact-only" else "failed"
        return {"state": state}, state

    def verify(self) -> dict:
        policy, required, health, deterministic = self.deterministic()
        review, result, availability, incomplete = self.review()
        delivery, delivered = self.delivery()
        ci = deterministic["ci_evidence_result"]
        require_fact(not self.resolved["dry_run"] or ci == "not_proven", "dry_run_execution_claim")
        run = ("code_failure" if ci == "fail" else "delivery_failure" if delivered == "failed" else
               "evidence_unavailable" if ci == "not_proven" or health != "complete" or delivered == "prepared"
               or incomplete else "success")
        expected = {"schema": OUTCOME_SCHEMA, "revision": self.revision, **deterministic,
                    "review_result": result, "review_availability": availability,
                    "delivery_result": delivered, "run_result": run}
        gate = self.gate
        stable = {k: v for k, v in gate.items() if k not in {
            "publication_result", "gate_result", "delivery_result", "delivery_attempt", "delivery_reason",
            "delivery_receipt_sha256", "delivery_review_sha256"}}
        stable["not_proven_reasons"] = [s for s in stable["not_proven_reasons"] if not s.startswith("publication:")]
        facts = {"schema": "ub-review.terminal_facts.v1", "revision": self.revision,
                 "required": required, "review": review, "delivery": delivery, "health": health}
        compatibility = {"conclusion": gate["conclusion"], "gate_result": gate["gate_result"],
                         "conclusion_disagrees": gate["conclusion"] != ci,
                         "gate_result_disagrees": gate["gate_result"] != ci,
                         "delivery_result": gate["delivery_result"],
                         "delivery_result_disagrees": gate["delivery_result"] != delivered}
        # Neither claimed file has influenced the expected value above.
        raw = self.packet.read(OUTCOME, True)
        manifest = self.packet.read(FINAL_SOURCES, True)
        require_fact(raw is not None and manifest is not None, "missing_finalized_outcome")
        inputs = {"schema": "ub-review.finalization_sources.v1", "authority": "shadow-only",
                  "revision": self.revision, "run_sources": self.run_sources, "gate_source_sha256": json_digest(stable),
                  "delivery_sources": self.delivery_sources, "policy": policy, "facts": facts,
                  "ci_before_join": deterministic,
                  "compatibility": compatibility, "outcome_sha256": hashlib.sha256(raw).hexdigest()}
        supplied = strict_json(manifest)
        require_fact(same(supplied.get("ci_before_join"), deterministic), "invalid_frozen_ci")
        require_fact(same(supplied.get("policy"), policy)
                     and same(supplied.get("facts", {}).get("required"), required), "invalid_deterministic_inputs")
        require_fact(same(supplied, inputs), "finalization_sources_mismatch")
        actual = strict_json(raw)
        require_fact(all(same(actual.get(k), v) for k, v in deterministic.items()), "post_join_ci_mismatch")
        require_fact(same(actual, expected), "finalized_outcome_mismatch")
        return {**expected, "compatibility": compatibility, "base_commit": self.base,
                "run_policy": self.run_policy, "run_pass": self.run_pass,
                "execution_scope": "objects_only" if self.resolved["dry_run"] else "executed",
                "pr_head_commit": self.publication_head, "posting": self.metrics["posting"],
                "current_post": "review/post-current.json" in self.delivery_sources, "model_mode": self.metrics["model_mode"]}


def verify_finalization(packet: Packet, binding: dict | None, verified: set[str], required: bool) -> dict | None:
    try:
        declaration = packet.read("resolved-plan.json")
        plan = strict_json(declaration) if declaration is not None else {}
        if (not required and "shadow_outcome" not in plan and "run_policy" not in plan and packet.read(OUTCOME) is None
                and packet.read(FINAL_SOURCES) is None):
            return None
        require_fact(binding is not None and plan.get("shadow_outcome") == OUTCOME_SCHEMA,
                     "missing_finalization_contract")
        require_fact(not required or "run_policy" in plan, "missing_run_policy")
        outcome = Finalization(packet, binding, verified).verify()
        packet.coverage["finalized_outcome"] = ("recomputed" if outcome["run_policy"] is not None
                                                else "historical_replay_only")
        return outcome
    except FinalizationError as error:
        packet.issue(str(error), OUTCOME)
    except (ValueError, OSError, TypeError, KeyError, IndexError, AttributeError, RecursionError, OverflowError):
        packet.issue("invalid_finalization_input", OUTCOME)
        packet.input_unavailable = True
    packet.coverage["finalized_outcome"] = "unverified"
    return None



def reconcile(root: Path, *, legacy: bool = False, kind: str = "review",
              require_finalized: bool = False) -> dict:
    packet = Packet(root)
    verifier = verifier_module()
    binding = None
    worker_proof = None
    worker_lease = None
    if kind == "worker" and not legacy:
        packet.coverage["input/revision-admission.json"] = "not_published_by_worker"
        worker_proof = packet.load("proof_receipt.json", dict,
                                   "ub-review.proof_receipt.v1", required=True)
        worker_lease = packet.load("resource_lease.json", dict,
                                   "ub-review.resource_lease.v1", required=True)
        binding = worker_revision_binding(packet, verifier, worker_proof, worker_lease)
    else:
        admission = packet.load("input/revision-admission.json", dict,
                                "ub-review.revision_admission.v1", required=not legacy)
        if admission is not None:
            binding = capture_validation(packet, "input/revision-admission.json",
                                         lambda: verifier.load_revision_binding(packet.root))
            if binding is not None:
                valid = capture_validation(packet, "input/revision-admission.json",
                                           lambda: (verifier._require_revision_ref(binding, "admission"), True)[1])
                if valid is None:
                    binding = None
    snapshot_path = "review/task_ledger_snapshot.json"
    snapshot = packet.load(snapshot_path, dict, "ub-review.task_ledger_snapshot.v1",
                           required=not legacy)
    ledger = {}
    try:
        events = packet.read("task_ledger_events.ndjson", required=not legacy)
        if events is not None and snapshot is not None and binding is not None:
            valid = capture_validation(packet, snapshot_path, lambda: (
                verifier._verify_task_ledger_bytes(events, packet.raw[snapshot_path], binding), True)[1])
            if valid:
                ledger = packet.index(packet.rows(snapshot, snapshot_path, "tasks"), snapshot_path)
                packet.coverage["task_ledger"] = "replay_verified"
        if packet.coverage.get("task_ledger") != "replay_verified":
            packet.coverage["task_ledger"] = "legacy_unavailable" if legacy else "unverifiable"
            if (events is None) != (snapshot is None):
                packet.issue("incomplete_ledger_pair", snapshot_path)
    except (OSError, ValueError):
        packet.input_unavailable = True
        packet.issue("ledger_input_budget_or_path", snapshot_path)

    def joined(row: dict, path: str, required: bool = True) -> bool:
        if binding is None:
            return False
        actual = row.get("revision")
        if actual is None and not required:
            return False
        if actual != binding:
            packet.issue("revision_mismatch", path, row.get("id", ""))
            return False
        return True

    current = kind == "review" and not legacy
    queue_path = QUEUE if current else "work_queue.json"
    queue_doc = packet.load(queue_path, dict,
                            "ub-review.work_queue_terminal.v1" if current else "ub-review.work_queue.v1",
                            required=current)
    queue = packet.index(packet.rows(queue_doc, queue_path, "tasks"), queue_path)
    plan = packet.load(QUEUE_PLAN, dict, "ub-review.work_queue.v1", True) if current else queue_doc
    plan_path = QUEUE_PLAN if current else queue_path
    planned = packet.index(packet.rows(plan, plan_path, "tasks"), plan_path)
    queue_quantities = {}
    for identity, row in planned.items():
        if row.get("kind") == "sensor" or "lease" in row:
            lease = packet.mapping(row, plan_path, "lease", identity)
            queue_quantities[identity] = packet.lease_quantities(lease, plan_path, identity)
    portfolio_path = PORTFOLIO if current else "review/proof_portfolio.json"
    portfolio = packet.load(portfolio_path, dict, "ub-review.proof_portfolio_terminal.v1" if current
                            else "ub-review.proof_portfolio.v1", required=current)
    if not current:
        if portfolio is not None and binding is not None:
            portfolio_head = portfolio.get("head")
            if not isinstance(portfolio_head, str) or not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", portfolio_head):
                # The v1 producer can retain symbolic DiffContext labels such as
                # HEAD. Those labels cannot establish immutable packet identity.
                packet.input_unavailable = True
                packet.issue("portfolio_revision_unavailable", portfolio_path)
            elif portfolio_head != binding["reviewed_commit"]:
                packet.issue("portfolio_revision_mismatch", portfolio_path)
        candidates = packet.index(packet.rows(portfolio, portfolio_path, "candidate_tasks"), portfolio_path)
        decisions = packet.index(packet.rows(portfolio, portfolio_path, "decisions"), portfolio_path, "task_id")
        if portfolio is not None:
            if portfolio.get("candidate_count") != len(candidates) or type(portfolio.get("candidate_count")) is not int:
                packet.issue("portfolio_count_mismatch", portfolio_path)
            selected = portfolio.get("selected_task_ids")
            if not isinstance(selected, list) or any(not isinstance(x, str) for x in selected):
                packet.issue("invalid_selection", portfolio_path)
            elif len(set(selected)) != len(selected) or any(x not in candidates for x in selected):
                packet.issue("unexplained_selection", portfolio_path)
            if set(decisions) != set(candidates):
                packet.issue("portfolio_decision_inventory", portfolio_path)

    receipt_path = "proof_receipt.json" if kind == "worker" else "review/proof_receipts.json"
    proof_doc = (worker_proof if kind == "worker" and not legacy else
                 packet.load(receipt_path, dict if kind == "worker" else list,
                             required=not legacy))
    raw_proofs = packet.rows([proof_doc] if kind == "worker" and proof_doc is not None else proof_doc, receipt_path)
    proofs = []
    verified_proofs = set()
    commands: dict[str, tuple[dict, dict]] = {}
    for i, proof in enumerate(raw_proofs):
        identity = proof.get("id")
        if not isinstance(identity, str) or not identity.strip():
            packet.input_unavailable = True
            packet.issue("invalid_identity", receipt_path)
            continue
        if not isinstance(proof.get("result"), str):
            packet.input_unavailable = True
            packet.issue("invalid_proof_result", receipt_path, identity)
            continue
        if any(not isinstance(proof.get(key, []), list)
               or any(not isinstance(value, str) for value in proof.get(key, []))
               for key in ("request_ids", "requested_by")):
            packet.input_unavailable = True
            packet.issue("invalid_proof_attribution", receipt_path, identity)
            continue
        proofs.append(proof)
        if proof.get("schema") != "ub-review.proof_receipt.v1":
            packet.issue("unsupported_receipt_schema", receipt_path, proof.get("id", ""))
        joined(proof, receipt_path)
        if not proof_result_consistent(proof, kind):
            packet.issue("proof_result_command_mismatch", receipt_path, proof.get("id", ""))
        elif current and proof_evidence(packet, verifier, binding, admission, proof):
            verified_proofs.add(identity)
        sides = set()
        if not proof.get("commands"):
            packet.issue("empty_proof_receipt", receipt_path, proof.get("id", ""))
        for j, command in enumerate(packet.rows(proof, receipt_path, "commands")):
            if not integer(command.get("duration_ms"), 128):
                packet.input_unavailable = True
                packet.issue("invalid_command_duration", receipt_path, f"{identity}:{j}")
            side = command.get("side")
            if not isinstance(side, str) or not side:
                packet.input_unavailable = True
                packet.issue("invalid_identity", receipt_path, identity)
                continue
            if side in sides:
                packet.issue("duplicate_or_invalid_side", receipt_path, identity)
            sides.add(side)
            if not isinstance(command.get("status"), str):
                packet.input_unavailable = True
                packet.issue("invalid_command_status", receipt_path, identity)
                continue
            ref = f"{receipt_path}#/commands/{j}" if kind == "worker" else f"{receipt_path}#/{i}/commands/{j}"
            commands[ref] = (proof, command)
    receipt_index = packet.index(proofs, receipt_path)
    receipt_ms = None
    durations = [command.get("duration_ms") for _, command in commands.values()]
    if all(integer(duration, 128) for duration in durations):
        receipt_ms = sum(durations)
        if not integer(receipt_ms, 128):
            packet.input_unavailable = True
            packet.issue("command_duration_sum_overflow", receipt_path)
            receipt_ms = None

    sensor_rows = {}
    try:
        sensor_dir = packet.path("sensors")
        if sensor_dir.exists():
            with os.scandir(sensor_dir) as scan:
                names = []
                for entry in scan:
                    if len(names) >= MAX_INPUT_FILES:
                        raise PacketError("sensor inventory budget exceeded")
                    names.append(entry.name)
            for name in sorted(names):
                path = f"sensors/{name}/ub-review-sensor-status.json"
                row = packet.load(path, dict)
                if row is not None:
                    if not isinstance(row.get("status"), str):
                        packet.input_unavailable = True
                        packet.issue("invalid_sensor_status", path)
                        continue
                    sensor_rows[path] = row
    except (OSError, ValueError):
        packet.input_unavailable = True
        packet.issue("invalid_sensor_inventory", "sensors")

    proof_owners = {}
    if current:
        planner = terminal_queue(packet, plan, queue_doc or {}, queue, receipt_index, sensor_rows)
        candidates, decisions = terminal_portfolio(packet, binding, portfolio or {}, proofs, planner)
        accounting(packet, binding, verifier, ledger, commands, sensor_rows, planned)
        for task_id, task in queue.items():
            for pid in packet.strings(task, QUEUE, "receipt_ids"):
                if pid in proof_owners:
                    packet.issue("ambiguous_queue_receipt", QUEUE, pid)
                proof_owners[pid] = task_id
    credited = {}
    unsatisfied = {}
    executed_proofs = 0
    executed_sensors = 0
    proof_ms = 0
    for task_id, task in ledger.items():
        timing = packet.mapping(task, snapshot_path, "timing", task_id)
        executed = timing.get("process_started_at") is not None
        source = task.get("source")
        if executed:
            if source == "Sensor":
                executed_sensors += 1
            else:
                executed_proofs += 1
                proof_ms += timing.get("process_ms") or 0
        receipt = packet.mapping(task, snapshot_path, "receipt", task_id)
        created = packet.mapping(receipt, snapshot_path, "Created", task_id)
        reference = created.get("reference")
        if reference is not None:
            if reference in credited:
                packet.issue("duplicate_receipt_credit", snapshot_path, task_id)
            credited[reference] = task
            if reference in commands:
                proof, row = commands[reference]
                expected = "proof-command-" + verifier.sanitize_artifact_name(proof["id"]) + "-" + verifier.sanitize_artifact_name(row["side"])
                if task_id != expected:
                    packet.issue("receipt_task_identity_mismatch", reference, task_id)
                mapping = {"passed": "Succeeded", "failed": "DeterministicFailure",
                           "timed_out": "TimedOut", "skipped": "Cancelled"}
                expected_disposition = mapping.get(row.get("status"))
                if row.get("status") == "skipped" and not executed and task.get("execution_disposition") == "SetupFailed":
                    expected_disposition = "SetupFailed"
                if task.get("execution_disposition") is not None and expected_disposition != task["execution_disposition"]:
                    packet.issue("conflicting_terminal", reference, task_id)
                if row.get("duration_ms") != timing.get("process_ms") and executed:
                    packet.observe("receipt_ledger_duration_domains_differ", reference, task_id)
            elif reference in sensor_rows:
                row = sensor_rows[reference]
                if task_id != "sensor-" + str(row.get("sensor")):
                    packet.issue("receipt_task_identity_mismatch", reference, task_id)
                mapping = {"ok": "Succeeded", "failed": "DeterministicFailure", "timed_out": "TimedOut"}
                if executed and mapping.get(row.get("status")) != task.get("execution_disposition"):
                    packet.issue("conflicting_terminal", reference, task_id)
            else:
                packet.issue("receipt_missing_or_unrecognized", snapshot_path, task_id)
        if executed and not reference and "CreationFailed" not in receipt:
            packet.issue("task_without_terminal_receipt", snapshot_path, task_id)
        if executed and not task.get("resources_released"):
            packet.issue("unreleased_resources", snapshot_path, task_id)
        if source == "Sensor" and executed:
            if task_id not in queue and kind == "review":
                packet.issue("executed_sensor_missing_from_queue", queue_path, task_id)
            elif queue.get(task_id, {}).get("status") == "planned":
                packet.issue("successful_sensor_left_planned" if task.get("execution_disposition") == "Succeeded"
                             else "terminal_task_left_planned", queue_path, task_id)
        for consumer in packet.rows(task, snapshot_path, "consumers"):
            if consumer.get("requirement") == "Required" and (task.get("execution_disposition") != "Succeeded" or not reference):
                # Source proposals do not own execution credit. Required request
                # satisfaction is checked below through exact request_ids.
                if not task_id.startswith("proof-request-"):
                    unsatisfied[task_id] = reference

    for task_id, ref in unsatisfied.items():
        proof, row = commands.get(ref, ({}, {}))
        expected_red = (current and row.get("side") == "base-plus-tests" and row.get("status") == "failed"
                        and proof.get("result") == "discriminating" and proof.get("id") in verified_proofs
                        and binding and proof.get("revision") == binding and credited.get(ref) is ledger[task_id]
                        and ledger[task_id].get("execution_disposition") == "DeterministicFailure"
                        and all(key in credited for key, (owner, _) in commands.items() if owner is proof))
        packet.observe("discriminating_base_failure" if expected_red else "required_consumer_unsatisfied",
                       snapshot_path, task_id)

    for ref, (proof, command) in commands.items():
        ran = command.get("status") in {"passed", "failed", "timed_out"}
        if not ran:
            continue
        if ledger and ref not in credited:
            packet.issue("receipt_without_task", ref, proof.get("id", ""))
        if kind == "review":
            identity = proof.get("id")
            owners = proof_owners if current else queue
            if identity not in owners:
                packet.issue("executed_proof_missing_from_queue", queue_path, identity)
            if identity not in candidates:
                packet.issue("executed_proof_missing_from_portfolio", portfolio_path, identity)
            if identity not in owners and identity not in candidates and "impact-planner" in proof.get("requested_by", []):
                packet.issue("executed_impact_receipt_missing_from_queue_and_portfolio", receipt_path, identity)

    for task_id, task in ledger.items():
        existing = task.get("existing_receipt")
        if existing is not None:
            reference = existing.get("reference") if isinstance(existing, dict) else existing
            if reference not in commands and reference not in sensor_rows:
                packet.issue("existing_receipt_missing", snapshot_path, task_id)
            elif reference not in credited:
                packet.issue("existing_receipt_without_executed_owner", snapshot_path, task_id)

    if ledger:
        for identity, row in queue.items():
            if row.get("kind") == "sensor" and identity not in ledger:
                packet.issue("queue_sensor_without_ledger", queue_path, identity)
            if identity in candidates:
                decision = decisions.get(identity, {})
                if str(decision.get("status", "")).startswith(("deferred", "skipped", "refused")) and row.get("status") == "planned":
                    packet.issue("terminal_portfolio_task_left_planned", queue_path, identity)
        for identity, candidate in candidates.items():
            if identity not in queue:
                if not current:
                    packet.issue("candidate_missing_from_queue", portfolio_path, identity)
                elif identity not in proof_owners and identity not in receipt_index:
                    packet.observe("candidate_without_execution", portfolio_path, identity)
            command_tasks = [task for ref, task in credited.items() if ref in commands and commands[ref][0].get("id") == identity]
            for task in command_tasks:
                required = any(c.get("requirement") == "Required"
                               for c in packet.rows(task, snapshot_path, "consumers"))
                if type(candidate.get("required")) is not bool or candidate["required"] != required:
                    packet.issue("candidate_requiredness_mismatch", portfolio_path, identity)

    for path, row in sensor_rows.items():
        task_id = "sensor-" + str(row.get("sensor"))
        if row.get("status") in {"ok", "failed", "timed_out"}:
            if ledger and path not in credited:
                packet.issue("receipt_without_task", path, task_id)
            if row.get("status") == "ok" and queue.get(task_id, {}).get("status") == "planned":
                packet.issue("successful_sensor_left_planned", queue_path, task_id)

    lease_path = "resource_lease.json" if kind == "worker" else "review/resource_leases.json"
    lease_doc = (worker_lease if kind == "worker" and not legacy else
                 packet.load(lease_path, dict if kind == "worker" else list,
                             required=not legacy))
    leases = packet.rows([lease_doc] if kind == "worker" and lease_doc is not None else lease_doc, lease_path)
    lease_index = packet.index(leases, lease_path)
    lease_quantities = {}
    for lease in leases:
        lease_quantities[id(lease)] = packet.lease_quantities(lease, lease_path, lease.get("id", ""))
        joined(lease, lease_path)
        if lease.get("schema") != "ub-review.resource_lease.v1":
            packet.issue("unsupported_lease_schema", lease_path, lease.get("id", ""))
        if lease.get("status") == "granted":
            consumer = lease.get("consumer")
            if not isinstance(consumer, str) or not consumer.strip():
                packet.input_unavailable = True
                packet.issue("invalid_lease_consumer", lease_path, lease.get("id", ""))
            elif consumer not in receipt_index:
                packet.issue("granted_lease_without_receipt", lease_path, lease.get("id", ""))
    for proof in proofs:
        if any(owner is proof and c.get("side") == "head"
               and c.get("status") in {"passed", "failed", "timed_out"}
               for owner, c in commands.values()):
            if not legacy and not any(l.get("consumer") == proof.get("id") and l.get("status") == "granted" for l in leases):
                packet.issue("executed_proof_without_lease", lease_path, proof.get("id", ""))
        if kind == "worker":
            preflight_id = "proof-command-" + verifier.sanitize_artifact_name(proof["id"]) + "-nightly-preflight"
            preflight_task = ledger.get(preflight_id)
            preflight_commands = [(ref, command) for ref, (owner, command) in commands.items()
                                  if owner is proof and command.get("side") == "nightly-preflight"]
            valid_preflight = False
            if preflight_task is not None and len(preflight_commands) == 1:
                preflight_ref, preflight_command = preflight_commands[0]
                timing = packet.mapping(preflight_task, snapshot_path, "timing", preflight_id)
                started = timing.get("process_started_at") is not None
                # A runner failure may publish skipped after setup failure or
                # cancellation. It still requires the real receipted task.
                disposition = {"passed": "Succeeded", "failed": "DeterministicFailure",
                               "timed_out": "TimedOut",
                               "skipped": "Cancelled" if started else "SetupFailed"}.get(preflight_command.get("status"))
                valid_preflight = (
                    preflight_task.get("source") == "Worker"
                    and credited.get(preflight_ref) is preflight_task
                    and disposition is not None
                    and (started or disposition == "SetupFailed")
                    and preflight_task.get("state") == {"ResourcesReleased": disposition}
                    and preflight_task.get("execution_disposition") == disposition
                )
            if not valid_preflight:
                packet.issue("worker_preflight_task_mismatch", snapshot_path, preflight_id)
        if kind == "worker" and proof.get("result") == "skipped_unresolved":
            matching = [lease for lease in leases if lease.get("consumer") == proof.get("id")]
            valid_refusal = (len(matching) == 1
                             and matching[0].get("status") == "refused"
                             and all(matching[0].get(key) == 0
                                     for key in ("cpu", "memory_mb", "disk_mb"))
                             and matching[0].get("scratch") is False
                             and matching[0].get("network") is False)
            if not valid_refusal:
                packet.issue("worker_unresolved_lease_mismatch", lease_path,
                             proof.get("id", ""))
            proof_id = proof.get("id")
            head_task_id = ("proof-command-"
                            + verifier.sanitize_artifact_name(proof_id)
                            + "-head") if isinstance(proof_id, str) else ""
            head_task = ledger.get(head_task_id)
            if (head_task is None
                    or head_task.get("source") != "Worker"
                    or head_task.get("state") != {"TerminallyDeclined": "Refused"}
                    or head_task.get("non_execution_disposition") != "Refused"
                    or head_task.get("execution_disposition") is not None):
                packet.issue("worker_unresolved_head_task_mismatch", snapshot_path,
                             head_task_id or proof.get("id", ""))

    gate_path = "review/gate_outcome.json"
    gate = packet.load(gate_path, dict, "ub-review.gate_outcome.v1", required=kind == "review" and not legacy)
    if gate is not None:
        joined(gate, gate_path)
        required = packet.mapping(gate, gate_path, "required_proof")
        counts = [required.get(k) for k in ("matched", "passed", "failed", "skipped")]
        if not all(integer(n) for n in counts) or counts[0] != sum(counts[1:]):
            packet.issue("required_count_mismatch", gate_path)
        elif counts[0] > counts[1]:
            packet.observe("required_proof_unproven", gate_path)
            if gate.get("conclusion") == "pass":
                (packet.observe if current else packet.issue)("legacy_pass_with_required_proof_unproven", gate_path)
        if gate.get("conclusion") == "pass" and gate.get("gate_result") == "not_proven":
            (packet.observe if current else packet.issue)("legacy_pass_with_truthful_not_proven", gate_path)

    request_path = "review/proof_requests.json"
    requests = packet.rows(packet.load(request_path, list, required=kind == "review" and not legacy), request_path)
    packet.index(requests, request_path)
    if current:
        source_requests(packet, verifier, requests, proofs, ledger, binding)
    for request in requests:
        identity = request.get("id")
        if request.get("required") is True:
            satisfying = [(ref, proof) for ref, (proof, command) in commands.items()
                          if identity in proof.get("request_ids", []) and command.get("status") == "passed"
                          and (binding is None or proof.get("revision") == binding)
                          and (not ledger or ref in credited)]
            if not satisfying:
                packet.observe("required_request_without_satisfying_receipt", request_path, identity)
        if ledger and isinstance(identity, str):
            task_id = "proof-request-" + verifier.sanitize_artifact_name(identity)
            if task_id not in ledger:
                packet.issue("source_request_missing_from_ledger", request_path, identity)

    if portfolio is not None and not current:
        if portfolio.get("budget_seconds") == 0 and any(c.get("required") is True for c in candidates.values()) and not portfolio.get("selected_task_ids"):
            packet.issue("required_proof_starved_at_zero_remaining_budget", portfolio_path)
        runtime = packet.mapping(portfolio, portfolio_path, "runtime")
        if (portfolio.get("budget_seconds") == 0 and integer(runtime.get("deadline_remaining_seconds"))
                and runtime["deadline_remaining_seconds"] > 0
                and any(integer(c.get("duration_ms")) and integer(c.get("timeout_sec"))
                        and c["duration_ms"] < c["timeout_sec"] * 1000 for _, c in commands.values())):
            packet.issue("timeout_ceilings_exhausted_budget_before_actual_deadline", portfolio_path)
    if binding is None:
        for path, rows in [(portfolio_path, [portfolio] if portfolio else []), (receipt_path, proofs)]:
            if any(not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", str(row.get("head", ""))) for row in rows):
                packet.issue("symbolic_head_persisted_as_authority", path)

    # Compare existing reservation quantities without inventing a scheduler.
    for ref, task in credited.items():
        reservations = {}
        for reservation in packet.rows(task, snapshot_path, "reservations"):
            resource_class = reservation.get("class")
            units = reservation.get("units")
            if not isinstance(resource_class, str) or not integer(units) or units == 0:
                packet.input_unavailable = True
                packet.issue("invalid_reservation", snapshot_path, task.get("id", ""))
                continue
            if resource_class in reservations:
                packet.issue("duplicate_reservation", snapshot_path, task.get("id", ""))
                continue
            reservations[resource_class] = units
        if ref in commands:
            proof, command = commands[ref]
            matches = [l for l in leases if l.get("consumer") == proof.get("id") and l.get("status") == "granted"]
            if len(matches) > 1:
                packet.issue("ambiguous_command_lease", lease_path, proof.get("id", ""))
            if len(matches) == 1 and not (kind == "worker" and command.get("side") != "head"):
                lease = matches[0]
                quantities = lease_quantities[id(lease)]
                if quantities is None:
                    continue
                expected = {cls: quantities[key] for cls, key in
                            [("Cpu", "cpu"), ("Memory", "memory_mb"), ("Disk", "disk_mb")]}
                expected = {cls: value for cls, value in expected.items() if value > 0}
                expected["Build" if proof.get("kind") == "focused-build" else "Test"] = 1
                if command.get("side") == "base-plus-tests" and lease.get("worktree") is not None:
                    expected["Worktree"] = 1
                if lease.get("network") is True:
                    expected["Network"] = 1
                if reservations != expected:
                    packet.issue("lease_reservation_mismatch", ref, task["id"])
        elif ref in sensor_rows and task["id"] in queue:
            quantities = queue_quantities.get(task["id"])
            if quantities is None:
                continue
            expected = {"Cpu": quantities["cpu"]}
            if quantities["disk_mb"] > 0:
                expected["Disk"] = quantities["disk_mb"]
            timing = packet.mapping(task, snapshot_path, "timing", task["id"])
            if reservations != expected and timing.get("admitted_at") is not None:
                packet.issue("sensor_reservation_mismatch", queue_path, task["id"])

    # Required proof counts must trace to exact source requests and complete
    # receipt outcomes, not command-text similarity or one successful side.
    if gate is not None and not legacy and kind == "review":
        required_requests = [r for r in requests if r.get("required") is True
                             and r.get("lane") == "intelligent-ci-policy"]
        classified = {"matched": len(required_requests), "passed": 0, "failed": 0, "skipped": 0}
        required_projection = packet.mapping(gate, gate_path, "required_proof")
        if required_projection.get("matched") != len(required_requests):
            packet.issue("required_request_count_mismatch", gate_path)
        unreceipted = set()
        for request in required_requests:
            matching = [p for p in proofs if request.get("id") in p.get("request_ids", [])]
            if not matching and isinstance(request.get("id"), str) and request["id"].strip():
                unreceipted.add(request["id"])
            if len(matching) > 1:
                packet.issue("ambiguous_required_receipt", receipt_path, request.get("id", ""))
            receipt_result = matching[0].get("result") if matching else None
            bucket = ("passed" if receipt_result in {"head_passed", "discriminating"} else
                      "failed" if receipt_result in {"head_failed", "timed_out"} else "skipped")
            classified[bucket] += 1
            successful = [p for p in matching if p.get("revision") == binding
                          and p.get("result") in {"head_passed", "discriminating"}
                          and p.get("id") in verified_proofs
                          and p.get("commands")
                          and all(ref in credited for ref, (owner, _) in commands.items() if owner is p)]
            typed = gate.get("gate_result")
            missing = bucket == "skipped"
            reasons = gate.get("not_proven_reasons")
            explains_gap = isinstance(reasons, list) and any(
                isinstance(reason, str) and reason.startswith("required-proof:") for reason in reasons)
            if not successful and (typed == "pass" or bucket == "passed" or (missing and not explains_gap)):
                packet.issue("pass_without_required_receipt", gate_path, request.get("id", ""))

        if (binding is not None and gate.get("revision") == binding
                and isinstance(proof_doc, list) and len(proofs) == len(proof_doc)
                and all(p.get("schema") == "ub-review.proof_receipt.v1"
                        and isinstance(p.get("request_ids"), list) for p in proofs)):
            observe_capacity_deferrals(packet, gate, gate_path, unreceipted)
        pairs = {request for proof in proofs if proof.get("result") == "discriminating"
                 and proof.get("revision") == binding and proof.get("id") in verified_proofs
                 and all(ref in credited for ref, (owner, _) in commands.items() if owner is proof)
                 for request in proof.get("request_ids", [])}
        planner_requirements(packet, gate, decisions, pairs, len(required_requests))
        if not same(required_projection, classified):
            packet.issue("required_receipt_count_mismatch", gate_path)

    if kind == "worker":
        packet.coverage["worker_preflight_lease"] = "not_separately_published"

    fill_path = "review/fill-ledger.json"
    fill = None if current else packet.load(fill_path, dict, "ub-review.fill_ledger.v1")
    if fill is not None:
        entries = packet.rows(fill, fill_path, "entries")
        indexed = {}
        for entry in entries:
            key = (entry.get("kind"), entry.get("check_id"))
            if key in indexed:
                packet.issue("duplicate_fill_entry", fill_path, entry.get("check_id", ""))
            indexed[key] = entry
        for task_id, task in ledger.items():
            timing = packet.mapping(task, snapshot_path, "timing", task_id)
            if task.get("source") == "Sensor" and timing.get("process_started_at") is not None:
                entry = indexed.get(("sensor", task_id.removeprefix("sensor-")))
                if entry is None:
                    packet.issue("executed_sensor_missing_from_fill", fill_path, task_id)
                elif entry.get("selected") is not True:
                    packet.issue("fill_execution_selection_mismatch", fill_path, task_id)
        packet.coverage["fill_proof_identity"] = "not_equivalent_to_command_task_identity"

    scheduler_path = "review/scheduler.json"
    scheduler = packet.load(scheduler_path, dict, "ub-review.scheduler.v1", required=current)
    if scheduler is not None:
        packet.coverage["scheduler_task_counts"] = "not_exposed_by_v1"

    routes_path = "review/receipt_routes.json"
    routes_doc = packet.load(routes_path, dict, "ub-review.receipt_routes.v1",
                             required=kind == "review" and not legacy)
    if routes_doc is not None:
        joined(routes_doc, routes_path)
        if current and routes_doc.get("source_artifacts") != [PROOFS, "review/resource_leases.json"]:
            packet.issue("route_source_mismatch", routes_path)
        routes = packet.rows(routes_doc, routes_path, "routes")
        packet.index(routes, routes_path)
        routed_receipts = set()
        for route in routes:
            receipt_id = route.get("receipt_id")
            if not isinstance(receipt_id, str) or not receipt_id.strip():
                packet.input_unavailable = True
                packet.issue("invalid_identity", routes_path, route.get("id", ""))
                continue
            if receipt_id in routed_receipts:
                packet.issue("duplicate_receipt_route", routes_path, receipt_id)
            routed_receipts.add(receipt_id)
            proof = receipt_index.get(receipt_id)
            if proof is None or route.get("result") != proof.get("result"):
                packet.issue("route_receipt_mismatch", routes_path, route.get("id", ""))
            lease_ids = packet.strings(route, routes_path, "lease_ids")
            expected_ids = {identity for identity, lease in lease_index.items()
                            if lease.get("consumer") == receipt_id}
            if len(lease_ids) != len(set(lease_ids)) or set(lease_ids) != expected_ids:
                packet.issue("route_lease_inventory_mismatch", routes_path, receipt_id)
            for lease_id in lease_ids:
                lease = lease_index.get(lease_id)
                if lease is None or lease.get("consumer") != receipt_id:
                    packet.issue("route_lease_mismatch", routes_path, route.get("id", ""))
        for receipt_id in receipt_index.keys() - routed_receipts:
            packet.issue("receipt_without_route", routes_path, receipt_id)
        if current:
            # Two consistent route copies can still lie about the same receipt.
            expected = capture_validation(packet, routes_path,
                                          lambda: verifier.expected_receipt_routes(proofs, leases),
                                          "invalid_route_source")
            if expected is not None:
                def by_receipt(rows: list[dict]) -> list[dict]:
                    normalized = [dict(row, lease_ids=sorted(packet.strings(row, routes_path, "lease_ids")))
                                  for row in rows]
                    return sorted(normalized, key=lambda row: label(row.get("receipt_id")))

                if not same(by_receipt(routes), by_receipt(expected)):
                    packet.issue("route_projection_mismatch", routes_path)

    calibration_path = "review/calibration.json"
    calibration = packet.load(calibration_path, dict, "ub-review.calibration.v0")
    if calibration is not None and ledger:
        reported = packet.mapping(calibration, calibration_path, "counts").get(
            "proof_requests_executed"
        )
        # This v0 field counts ALL proof receipts, including skipped receipts,
        # not executed requests or physical command sides.
        count = len(proofs)
        if reported != count or not integer(reported):
            packet.issue("calibration_proof_count_mismatch", calibration_path)

    metrics_path = "review/metrics.json"
    metrics = packet.load(metrics_path, dict, required=current)
    if current:
        reported = delivery(packet, verifier, binding, admission, gate or {}, metrics or {}, len(proofs),
                            planned, sensor_rows)
        compare_rows(packet, "proof_requests.ndjson", requests)
        compare_rows(packet, "proof_receipts.ndjson", raw_proofs)
        compare_rows(packet, "resource_leases.ndjson", leases)
        compare_rows(packet, "receipt_routes.ndjson", routes if routes_doc is not None else [])
        compatibility(packet, queue, candidates, ledger)
    metrics_run = packet.mapping(metrics, metrics_path, "run") if metrics is not None else {}
    if metrics is not None and (current or ledger):
        measured = metrics_run.get("proof_command_duration_ms_sum")
        if (current or measured is not None) and not integer(measured, 128):
            packet.input_unavailable = True
            packet.issue("invalid_metric_duration", metrics_path)
        elif measured is not None and receipt_ms is not None and measured != receipt_ms:
            packet.issue("proof_duration_projection_mismatch", metrics_path)
    if current and metrics is not None:
        run_clocks(packet, verifier, metrics, scheduler)
    elif scheduler is not None and metrics is not None:
        for key in ("elapsed_wall_ms", "scheduler_roles", "streams", "loops", "phases"):
            if key in scheduler and key in metrics_run and scheduler[key] != metrics_run[key]:
                packet.issue("scheduler_metric_mismatch", scheduler_path, key)
    cost_path = "review/ub-review-cost.json"
    cost = packet.load(cost_path, dict, "ub-review.cost_receipt.v1")
    if cost is not None:
        joined(cost, cost_path)
        # This schema contains no task count or whole-workflow measurement.
        # Absence is coverage, not zero cost or inferred physical execution.
        packet.coverage["cost_task_counts"] = "not_exposed_by_v1"
        packet.coverage["whole_workflow_cost"] = "not_measured_by_v1"

    groups = {}
    for ref, (proof, command) in commands.items():
        key = canonical({"revision": proof.get("revision"), "kind": proof.get("kind"),
                         "mode": proof.get("test_patch_mode"), "side": command.get("side"),
                         "command": command.get("command"), "env": command.get("env")})
        groups.setdefault(hashlib.sha256(key).hexdigest(), []).append(ref)
    similar = [{"candidate_fingerprint": key, "receipt_references": sorted(refs),
                "equivalence": "unproven"} for key, refs in sorted(groups.items()) if len(refs) > 1]
    packet.coverage["canonical_execution_equivalence"] = "not_available_before_860"
    packet.coverage["model_execution"] = "outside_sensor_proof_worker_ledger"
    shadow = verify_finalization(packet, binding, verified_proofs, require_finalized) if current else None
    if require_finalized and not current:
        packet.issue("missing_finalization_contract", OUTCOME)
    complete = not legacy and binding is not None and packet.coverage.get("task_ledger") == "replay_verified"
    status = "contradictory" if packet.issues or packet.overflow else ("coherent" if complete else "unverifiable")
    report = {"schema": SCHEMA, "packet_kind": kind, "mode": "legacy" if legacy else "current",
              "authority": "shadow-only", "status": status, "revision": binding,
              "issue_count_retained": len(packet.issues), "issues_truncated": packet.overflow,
              "observations_truncated": packet.observations_overflow,
              "input_unavailable": packet.input_unavailable,
              "issues": [{"code": c, "artifact": p, "identity": i} for c, p, i in sorted(packet.issues)],
              "observations": [{"code": c, "artifact": p, "identity": i} for c, p, i in sorted(packet.observations)],
              "counts": {"ledger_tasks": len(ledger) if complete else None,
                         "executed_sensor_tasks": executed_sensors if complete else None,
                         "executed_proof_command_tasks": executed_proofs if complete else None,
                         "proof_receipts": len(proofs) if proof_doc is not None else None,
                         "queue_tasks": len(queue) if queue_doc is not None else None,
                         "portfolio_candidates": len(candidates) if portfolio is not None else None},
              "similar_command_candidates": similar[:MAX_ISSUES],
              "similar_groups_truncated": len(similar) > MAX_ISSUES,
              "coverage": dict(sorted(packet.coverage.items())),
              "source_artifacts": [packet.sources[k] for k in sorted(packet.sources)]}
    if current:
        report["reported_outcome"] = reported
        if shadow and status == "coherent" and not packet.input_unavailable:
            report["finalized_outcome"] = shadow
    if len(canonical(report)) > MAX_REPORT_BYTES:
        raise PacketError("reconciliation report exceeds hard byte limit")
    return report


def publish_report(root: Path, report: dict) -> None:
    packet = Packet(root)
    destination = packet.path(REPORT_PATH)
    destination.parent.mkdir(parents=True, exist_ok=True)
    data = canonical(report)
    if len(data) > MAX_REPORT_BYTES:
        raise PacketError("report byte budget exceeded")
    fd, temporary = tempfile.mkstemp(prefix=".task-projections-", dir=destination.parent)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, destination)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def action_outputs(report: dict, *, base: str, reviewed: str, pr_head: str, posting: str,
                   post_outcome: str, model_mode: str, mode: str, review_mode: str,
                   run_pass: str, execution: str, event_name: str = "", event_action: str = "") -> bytes:
    """Only return bounded, independently derived tokens for this invocation."""
    if report["input_unavailable"] or report["status"] != "coherent":
        raise PacketError("unverified report")
    result = report["finalized_outcome"]
    expected_head = pr_head or reviewed
    require_fact(result["base_commit"] == base and result["revision"]["reviewed_commit"] == reviewed
                 and result["pr_head_commit"] == expected_head, "stale_action_revision")
    require_fact(result["run_pass"] == expected_run_pass(run_pass, event_name, event_action), "wrong_action_pass")
    require_fact(result["execution_scope"] == execution, "wrong_action_execution")
    policy = result["run_policy"]
    mode = "review-byok" if mode == "review-direct" else mode
    require_fact(isinstance(policy, dict) and mode in ("review-byok", "intelligent-ci")
                 and (not review_mode or review_mode in REVIEW_PRESETS)
                 and policy["review_mode"] == (review_mode or None), "wrong_action_mode")
    if review_mode:
        mode, forward = REVIEW_PRESETS[review_mode]
        require_fact(policy["review_forward"] is forward, "wrong_action_mode")
    require_fact(policy["mode"] == mode and result["posting"] == posting and result["model_mode"] == model_mode,
                 "wrong_action_mode")
    if posting == "review":
        require_fact(post_outcome in ("success", "failure") and result["current_post"]
                     and (post_outcome == "success" or result["delivery_result"] == "failed"), "missing_current_post")
    else:
        require_fact(posting == "artifact-only" and post_outcome == "skipped"
                     and not result["current_post"], "unexpected_current_post")
    availability = result["review_availability"]
    if isinstance(availability, dict):
        availability = availability["unavailable"]
    tokens = {"verified": "true", "ci-evidence-result": result["ci_evidence_result"],
              "review-result": result["review_result"], "review-availability": availability,
              "delivery-result": result["delivery_result"], "run-result": result["run_result"],
              "conclusion-disagrees": str(result["compatibility"]["conclusion_disagrees"]).lower(),
              "ci-inputs-sha256": result["ci_inputs_sha256"]}
    require_fact(all(re.fullmatch("[a-z0-9_]{1,64}", v) for v in tokens.values()), "invalid_shadow_token")
    return "".join(f"shadow-{k}={v}\n" for k, v in tokens.items()).encode("ascii")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packet", type=Path)
    parser.add_argument("--kind", choices=("review", "worker"), default="review")
    parser.add_argument("--legacy", action="store_true", help="inspect retained legacy contradictions; never grants current authority")
    parser.add_argument("--action-outputs", action="store_true", help="emit verified shadow tokens for the composite Action")
    for option in ("expected-base", "expected-reviewed", "expected-pr-head", "expected-posting",
                   "post-outcome", "expected-model-mode", "expected-mode", "expected-review-mode",
                   "expected-run-pass", "expected-execution", "event-name", "event-action"):
        parser.add_argument("--" + option, default="")
    parser.add_argument("--require-finalized-outcome", action="store_true",
                        help="require admitted run policy, current declaration and recomputed shadow output")
    parser.add_argument("--write-report", action="store_true", help=f"atomically write only {REPORT_PATH}")
    args = parser.parse_args(argv)
    if args.action_outputs and (args.legacy or args.kind != "review" or args.write_report):
        parser.error("Action output verification requires a current, read-only review")
    try:
        if args.write_report:
            old_report = Packet(args.packet).path(REPORT_PATH)
            if old_report.exists():
                old_report.unlink()
        report = reconcile(args.packet, legacy=args.legacy, kind=args.kind,
                           require_finalized=args.require_finalized_outcome or args.action_outputs)
        if args.action_outputs:
            sys.stdout.buffer.write(action_outputs(
                report, base=args.expected_base, reviewed=args.expected_reviewed, pr_head=args.expected_pr_head,
                posting=args.expected_posting, post_outcome=args.post_outcome, model_mode=args.expected_model_mode,
                mode=args.expected_mode, review_mode=args.expected_review_mode,
                run_pass=args.expected_run_pass, execution=args.expected_execution, event_name=args.event_name,
                event_action=args.event_action))
            return 0
        if args.write_report:
            publish_report(args.packet, report)
        sys.stdout.buffer.write(canonical(report))
        if report["input_unavailable"]:
            return 2
        return 0 if report["status"] == "coherent" else 1
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, RecursionError):
        print("task-projection verification failed: input, output, or budget unavailable", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
