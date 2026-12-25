#!/usr/bin/env python3
"""Read-only, bounded cross-projection verification for TaskLedger shadow packets.

The existing artifact verifier owns revision and event replay. This command
compares its verified ledger with the existing output planes; it neither
executes work nor changes a CI, review, publication, or scheduling decision.
"""
from __future__ import annotations

import argparse
import contextlib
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
        if (reported_delivery != "confirmed" or review.get("posting") == "artifact-only"
                or (marker is None and not legacy_id)):
            packet.issue("posted_without_confirmed_delivery", "review/post-result.json")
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
            else:
                for name, task in ledger.items():
                    if (task.get("source") == "Sensor" and task["timing"].get("process_started_at") is not None
                            and name.removeprefix("sensor-") not in rows):
                        packet.observe("executed_sensor_missing_from_fill", path, name)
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


def reconcile(root: Path, *, legacy: bool = False, kind: str = "review") -> dict:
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


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packet", type=Path)
    parser.add_argument("--kind", choices=("review", "worker"), default="review")
    parser.add_argument("--legacy", action="store_true", help="inspect retained legacy contradictions; never grants current authority")
    parser.add_argument("--write-report", action="store_true", help=f"atomically write only {REPORT_PATH}")
    args = parser.parse_args(argv)
    try:
        if args.write_report:
            old_report = Packet(args.packet).path(REPORT_PATH)
            if old_report.exists():
                old_report.unlink()
        report = reconcile(args.packet, legacy=args.legacy, kind=args.kind)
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
