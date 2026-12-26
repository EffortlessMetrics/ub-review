#!/usr/bin/env python3
"""Reconcile review preparation and terminal publication receipts in shadow.

The checker is deliberately read-only and shadow-only. It binds the exact
prepared/skip surface, the exact posted payload, terminal delivery transaction,
post success/error receipt, and run-stage publication projection to one admitted
revision. It never changes product enforcement; #959/#960 own that migration.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import sys
import tempfile
from typing import Any

SCHEMA = "ub-review.publication_boundary_reconciliation.v1"
REPORT_PATH = "review/publication_boundary_reconciliation.json"
REVISION_ADMISSION_SCHEMA = "ub-review.revision_admission.v1"
REVISION_CANONICAL_VERSION = "ub-review.revision-identity.v1"
REVISION_DIGEST_DOMAIN = b"ub-review.revision-identity.digest.v1"
DELIVERY_TRANSACTION_SCHEMA = "ub-review.delivery_transaction.v1"
MAX_FILE_BYTES = 4 * 1024 * 1024
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_INPUT_FILES = 40
MAX_ISSUES = 128
MAX_REPORT_BYTES = 256 * 1024
OID_RE = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
SKIP_STATUSES = {
    "skipped_empty_smoke",
    "skipped_artifact_only_body",
    "skipped_pass_policy",
    "skipped_gate_failure_artifact_only",
}
TERMINAL_STATUSES = {
    "needs-reviewer-attention",
    "sufficient",
    "artifact-only",
    "failed-to-review",
}
POST_ERROR_PAIRS = {
    ("missing_token", "preflight"),
    ("invalid_repo", "preflight"),
    ("missing_pull_number", "preflight"),
    ("invalid_review_payload", "payload_validation"),
    ("post_http_error", "network_post"),
    ("post_failed", "network_post"),
    ("failed", "unknown"),
}
SKIP_FIELDS = {
    "schema_version",
    "status",
    "reason",
    "review_payload_status",
    "terminal_state",
    "github_review_json",
    "run_pass",
    "model_mode",
    "inline_comments",
    "summary_only_findings",
    "missing_or_failed_sensor_evidence",
    "missing_or_failed_model_evidence",
}


def canonical(value: Any) -> bytes:
    return (
        json.dumps(
            value,
            sort_keys=True,
            separators=(",", ":"),
            ensure_ascii=False,
            allow_nan=False,
        )
        + "\n"
    ).encode("utf-8")


def unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def strict_json(data: bytes) -> Any:
    def reject_constant(value: str) -> None:
        raise ValueError(f"non-finite JSON number: {value}")

    return json.loads(
        data,
        object_pairs_hook=unique_object,
        parse_constant=reject_constant,
    )


def safe_label(value: Any) -> str:
    if not isinstance(value, str):
        return "invalid-identity"
    printable = "".join(character if character.isprintable() else "?" for character in value)
    if len(printable) <= 120:
        return printable
    digest = hashlib.sha256(value.encode("utf-8", errors="replace")).hexdigest()[:16]
    return f"{printable[:96]}~{digest}"


class PacketError(ValueError):
    pass


class Packet:
    def __init__(self, root: Path):
        self.root = root.resolve(strict=True)
        if not self.root.is_dir():
            raise PacketError("packet root is not a directory")
        self.raw: dict[str, bytes | None] = {}
        self.sources: dict[str, dict[str, Any]] = {}
        self.total_bytes = 0
        self.input_unavailable = False
        self.issues: set[tuple[str, str, str]] = set()
        self.observations: set[tuple[str, str, str]] = set()
        self.issues_truncated = False
        self.observations_truncated = False

    def issue(self, code: str, artifact: str, identity: str = "") -> None:
        row = (safe_label(code), safe_label(artifact), safe_label(identity))
        if row in self.issues:
            return
        if len(self.issues) >= MAX_ISSUES:
            self.issues_truncated = True
            return
        self.issues.add(row)

    def observe(self, code: str, artifact: str, identity: str = "") -> None:
        row = (safe_label(code), safe_label(artifact), safe_label(identity))
        if row in self.observations:
            return
        if len(self.observations) >= MAX_ISSUES:
            self.observations_truncated = True
            return
        self.observations.add(row)

    def unavailable(self, code: str, artifact: str, identity: str = "") -> None:
        self.input_unavailable = True
        self.issue(code, artifact, identity)

    def path(self, name: str) -> Path:
        relative = PurePosixPath(name)
        if (
            not name
            or relative.is_absolute()
            or ".." in relative.parts
            or "\\" in name
            or str(relative) != name
            or "\x00" in name
        ):
            raise PacketError("unsafe packet path")
        path = self.root
        for part in relative.parts:
            path = path / part
            if path.is_symlink():
                raise PacketError("symlink packet input")
        return path

    def read(self, name: str, *, required: bool = False) -> bytes | None:
        if name in self.raw:
            data = self.raw[name]
            if required and data is None:
                self.unavailable("missing_publication_artifact", name)
            return data
        if len(self.raw) >= MAX_INPUT_FILES:
            raise PacketError("input file budget exceeded")
        path = self.path(name)
        if not path.exists():
            self.raw[name] = None
            if required:
                self.unavailable("missing_publication_artifact", name)
            return None
        if not path.is_file():
            raise PacketError("packet input is not a regular file")
        remaining = MAX_INPUT_BYTES - self.total_bytes
        if remaining <= 0:
            raise PacketError("input byte budget exceeded")
        with path.open("rb") as stream:
            data = stream.read(min(MAX_FILE_BYTES, remaining) + 1)
        if len(data) > MAX_FILE_BYTES:
            raise PacketError("per-file byte budget exceeded")
        self.total_bytes += len(data)
        if self.total_bytes > MAX_INPUT_BYTES:
            raise PacketError("input byte budget exceeded")
        self.raw[name] = data
        self.sources[name] = {
            "path": name,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        }
        return data

    def load(self, name: str, *, required: bool = False) -> Any:
        try:
            data = self.read(name, required=required)
            if data is None:
                return None
            return strict_json(data)
        except (OSError, ValueError, RecursionError):
            self.unavailable("invalid_publication_artifact", name)
            return None


def valid_oid(value: Any) -> bool:
    return (
        isinstance(value, str)
        and OID_RE.fullmatch(value) is not None
        and any(character != "0" for character in value)
    )


def parse_pair(value: str) -> tuple[str, str]:
    parts = value.split(" ")
    if len(parts) != 2 or not all(valid_oid(part) for part in parts):
        raise ValueError("revision pair must contain two valid object ids")
    return parts[0], parts[1]


def parse_revision_canonical(text: Any) -> dict[str, Any]:
    if not isinstance(text, str) or "\r" in text or not text.endswith("\n"):
        raise ValueError("canonical revision identity must use normalized LF text")
    lines = text[:-1].split("\n")
    if len(lines) != 8 or lines[0] != REVISION_CANONICAL_VERSION:
        raise ValueError("unsupported or malformed canonical revision identity")
    expected_keys = [
        "semantics",
        "base",
        "head",
        "reviewed",
        "merge",
        "changed_paths",
        "diff",
    ]
    values: dict[str, str] = {}
    for line, expected in zip(lines[1:], expected_keys, strict=True):
        key, separator, value = line.partition("=")
        if separator != "=" or key != expected or not value:
            raise ValueError("canonical revision field order or value is invalid")
        values[key] = value

    semantics = values["semantics"]
    if semantics not in {"candidate_head", "merge_result"}:
        raise ValueError("unknown review semantics")
    base = parse_pair(values["base"])
    head = parse_pair(values["head"])
    reviewed = parse_pair(values["reviewed"])
    merge = None if values["merge"] == "-" else parse_pair(values["merge"])
    if SHA256_RE.fullmatch(values["changed_paths"]) is None:
        raise ValueError("invalid changed-path digest")
    if SHA256_RE.fullmatch(values["diff"]) is None:
        raise ValueError("invalid diff digest")
    pairs = [base, head, reviewed] + ([] if merge is None else [merge])
    if len({len(oid) for pair in pairs for oid in pair}) != 1:
        raise ValueError("mixed object-id widths")
    if semantics == "candidate_head":
        if merge is not None or reviewed != head:
            raise ValueError("candidate-head identity is contradictory")
    elif merge is None or reviewed != merge:
        raise ValueError("merge-result identity is contradictory")

    normalized = "\n".join(
        [
            REVISION_CANONICAL_VERSION,
            f"semantics={semantics}",
            f"base={base[0]} {base[1]}",
            f"head={head[0]} {head[1]}",
            f"reviewed={reviewed[0]} {reviewed[1]}",
            "merge=-" if merge is None else f"merge={merge[0]} {merge[1]}",
            f"changed_paths={values['changed_paths']}",
            f"diff={values['diff']}",
        ]
    ) + "\n"
    if normalized != text:
        raise ValueError("canonical revision identity is not normalized")
    digest = hashlib.sha256(
        REVISION_DIGEST_DOMAIN + b"\x00" + normalized.encode("utf-8")
    ).hexdigest()
    return {
        "canonical": normalized,
        "digest": digest,
        "semantics": semantics,
        "head_commit": head[0],
        "reviewed_commit": reviewed[0],
    }


def revision_binding(packet: Packet, admission: Any) -> dict[str, str] | None:
    path = "input/revision-admission.json"
    if not isinstance(admission, dict):
        packet.unavailable("invalid_revision_admission", path)
        return None
    if admission.get("schema") != REVISION_ADMISSION_SCHEMA:
        packet.unavailable("unsupported_revision_admission", path)
        return None
    try:
        parsed = parse_revision_canonical(admission.get("identity_canonical"))
    except ValueError:
        packet.unavailable("invalid_revision_canonical", path)
        return None
    valid = True
    for code, observed, expected in (
        ("revision_digest_mismatch", admission.get("identity_digest"), parsed["digest"]),
        ("revision_semantics_mismatch", admission.get("semantics"), parsed["semantics"]),
        ("reviewed_commit_mismatch", admission.get("reviewed_commit_oid"), parsed["reviewed_commit"]),
        ("pr_head_commit_mismatch", admission.get("pr_head_commit"), parsed["head_commit"]),
    ):
        if observed != expected:
            packet.unavailable(code, path)
            valid = False
    if not valid_oid(admission.get("pr_head_commit")):
        packet.unavailable("pr_head_commit_mismatch", path)
        valid = False
    if not valid:
        return None
    return {
        "digest": parsed["digest"],
        "semantics": parsed["semantics"],
        "reviewed_commit": parsed["reviewed_commit"],
        "pr_head_commit": parsed["head_commit"],
    }


def gate_projection(packet: Packet, gate: Any, binding: dict[str, str] | None) -> str | None:
    path = "review/gate_outcome.json"
    if not isinstance(gate, dict):
        packet.unavailable("invalid_gate_projection", path)
        return None
    if gate.get("schema") != "ub-review.gate_outcome.v1":
        packet.unavailable("unsupported_gate_projection", path)
        return None
    if binding is not None:
        expected_revision = {
            "digest": binding["digest"],
            "semantics": binding["semantics"],
            "reviewed_commit": binding["reviewed_commit"],
        }
        if gate.get("revision") != expected_revision:
            packet.issue("gate_revision_mismatch", path)
    publication = gate.get("publication_result")
    if publication not in ("posted", "not_needed", "failed", "not_proven"):
        packet.unavailable("invalid_gate_publication_result", path)
        return None
    return publication


def terminal_projection(packet: Packet, terminal: Any) -> dict[str, Any] | None:
    path = "review/terminal_state.json"
    if not isinstance(terminal, dict) or terminal.get("schema") != "ub-review.terminal_state.v1":
        packet.unavailable("invalid_terminal_state", path)
        return None
    status = terminal.get("status")
    payload = terminal.get("review_payload_status")
    reviewer_value = terminal.get("reviewer_value_present")
    valid = True
    if not isinstance(status, str) or status not in TERMINAL_STATUSES:
        packet.unavailable("invalid_terminal_status", path)
        valid = False
    if not isinstance(payload, str) or payload not in {"prepared", *SKIP_STATUSES}:
        packet.unavailable("invalid_terminal_payload_status", path)
        valid = False
    if type(reviewer_value) is not bool:
        packet.unavailable("invalid_terminal_reviewer_value", path)
        valid = False
    if not valid:
        return None

    combination_valid = True
    if status == "needs-reviewer-attention" and not reviewer_value:
        combination_valid = False
    elif status in {"sufficient", "artifact-only"} and reviewer_value:
        combination_valid = False
    elif not reviewer_value and terminal.get("inline_comments", 0) != 0:
        combination_valid = False
    elif payload == "prepared" and (
        status != "needs-reviewer-attention" or not reviewer_value
        or terminal.get("model_mode", "auto") != "auto"
    ):
        combination_valid = False
    if not combination_valid:
        packet.unavailable(
            "invalid_terminal_state_combination",
            path,
            f"{status}|{payload}|reviewer_value={reviewer_value}",
        )
    return {
        "status": status,
        "review_payload_status": payload,
        "reviewer_value_present": reviewer_value,
    }


def strip_bracketed_lane_prefix(value: str) -> str:
    text = value.lstrip()
    if not text.startswith("["):
        return value.strip()
    depth = 0
    escaped = False
    end = None
    for index, char in enumerate(text):
        if escaped:
            escaped = False
            continue
        if char == "\\":
            escaped = True
        elif char == "[":
            depth += 1
        elif char == "]":
            depth -= 1
            if depth == 0:
                end = index
                break
    if end is None or len(text[:end].encode("utf-8")) > 80:
        return value.strip()
    if text[end + 1 :].startswith(("(", "[")):
        return value.strip()
    return text[end + 1 :].lstrip()


def strip_raw_lane_metadata_prefix(value: str) -> str:
    lower = value.lower()
    at_index = lower.find(" at ")
    if at_index < 0:
        return value
    prefix = lower[:at_index].strip().split()
    if not prefix or any(
        token not in {"blocker", "high", "medium", "low", "medium-high"}
        for token in prefix
    ):
        return value
    after_at = value[at_index + 4 :]
    body_index = after_at.find(": ")
    return value if body_index < 0 else after_at[body_index + 2 :].lstrip()


def public_comment_body(comment: dict[str, Any]) -> str:
    body = comment["body"].strip()
    body = strip_bracketed_lane_prefix(body)
    body = strip_raw_lane_metadata_prefix(body)
    for marker in (" Evidence:", " evidence:"):
        index = body.find(marker)
        if index >= 0:
            body = body[:index].rstrip()
            break
    if not body:
        body = comment["body"].strip()
    suggestion = comment.get("suggestion")
    if suggestion is None:
        return body
    if not isinstance(suggestion, str) or not suggestion.strip():
        raise ValueError("invalid suggestion")
    return f"{body.rstrip()}\n\n```suggestion\n{suggestion.rstrip()}\n```"


def expected_post_payload(review: Any) -> dict[str, Any]:
    if not (
        isinstance(review, dict)
        and review.get("event") == "COMMENT"
        and isinstance(review.get("body"), str)
        and isinstance(review.get("comments"), list)
    ):
        raise ValueError("invalid github review")
    comments: list[dict[str, Any]] = []
    for row in review["comments"]:
        if not isinstance(row, dict):
            raise ValueError("invalid github review comment")
        path = row.get("path")
        line = row.get("line")
        side = row.get("side")
        body = row.get("body")
        if (
            not isinstance(path, str)
            or not path
            or type(line) is not int
            or line <= 0
            or not isinstance(side, str)
            or not side
            or not isinstance(body, str)
            or not body.strip()
        ):
            raise ValueError("invalid github review comment")
        comments.append(
            {
                "path": path,
                "line": line,
                "side": side,
                "body": public_comment_body(row),
            }
        )
    return {"event": "COMMENT", "body": review["body"], "comments": comments}


def prepared_review_facts(packet: Packet, review: Any) -> dict[str, Any] | None:
    path = "review/github-review.json"
    try:
        expected_payload = expected_post_payload(review)
        if not review["comments"] and not review["body"].strip():
            raise ValueError("empty prepared review")
    except (KeyError, TypeError, ValueError):
        packet.unavailable("invalid_github_review", path)
        return None
    payload_path = "review/github-review-post-payload.json"
    actual_payload = packet.load(payload_path, required=False)
    payload_verified = actual_payload is not None
    if actual_payload is not None and actual_payload != expected_payload:
        packet.unavailable("post_payload_mismatch", payload_path)
        payload_verified = False
    return {
        "event": "COMMENT",
        "body_bytes": len(review["body"].encode("utf-8")),
        "comment_count": len(review["comments"]),
        "payload": expected_payload,
        "payload_sha256": hashlib.sha256(canonical(expected_payload)).hexdigest(),
        "payload_verified": payload_verified,
    }


def pass_was_excluded(packet: Packet, skip: dict[str, Any]) -> bool:
    # The compiler applies the action filter before testing reviewer value.
    # A quiet run can be excluded, but an arbitrary "skipped" label cannot
    # establish that the admitted action was ineligible.
    plan = packet.load("resolved-plan.json", required=True)
    metrics = packet.load("review/metrics.json", required=True)
    if not isinstance(plan, dict) or not isinstance(metrics, dict):
        return False
    gate = plan.get("gate")
    selectors = plan.get("selectors")
    if not isinstance(gate, dict) or not isinstance(selectors, dict):
        return False
    allowed = gate.get("post_review_on")
    if not isinstance(allowed, list) or not all(isinstance(v, str) and v for v in allowed):
        return False
    action = skip["run_pass"]
    if action != plan.get("run_pass") or action != selectors.get("run_pass"):
        return False
    if "run_policy" in plan:
        policy = plan["run_policy"]
        if not isinstance(policy, dict) or policy.get("posting") != "review":
            return False
    if metrics.get("posting") != "review" or any(
        metrics.get(key) != skip[key]
        for key in ("run_pass", "model_mode", "review_payload_status", "terminal_state")
    ):
        return False
    return action == "pull_request_other" or (
        action in ("opened", "reopened", "synchronize", "ready_for_review") and action not in allowed
    )


def validate_skip_receipt(packet: Packet, skip: Any) -> dict[str, Any] | None:
    path = "review/github-review-skip.json"
    if not isinstance(skip, dict) or set(skip) != SKIP_FIELDS:
        packet.unavailable("invalid_github_review_skip", path)
        return None
    valid = (
        type(skip.get("schema_version")) is int
        and skip.get("schema_version") == 1
        and skip.get("status") == "skipped"
        and isinstance(skip.get("reason"), str)
        and bool(skip["reason"].strip())
        and isinstance(skip.get("review_payload_status"), str)
        and skip["review_payload_status"] in SKIP_STATUSES
        and isinstance(skip.get("terminal_state"), str)
        and skip["terminal_state"] in TERMINAL_STATUSES
        and skip.get("github_review_json") is None
        and isinstance(skip.get("run_pass"), str)
        and bool(skip.get("run_pass"))
        and isinstance(skip.get("model_mode"), str)
        and bool(skip.get("model_mode"))
        and all(
            type(skip.get(field)) is int and skip[field] >= 0
            for field in (
                "inline_comments",
                "summary_only_findings",
                "missing_or_failed_sensor_evidence",
                "missing_or_failed_model_evidence",
            )
        )
    )
    if not valid:
        packet.unavailable("invalid_github_review_skip", path)
        return None
    if skip["review_payload_status"] == "skipped_pass_policy" and not pass_was_excluded(packet, skip):
        packet.unavailable("invalid_pass_policy_skip", path)
        return None
    return skip


def response_commit(response: Any) -> str | None:
    if not isinstance(response, dict):
        return None
    commit = response.get("commit_id")
    return commit if valid_oid(commit) else None


def validate_delivery_transaction(
    packet: Packet,
    transaction: Any,
    binding: dict[str, str] | None,
    prepared: dict[str, Any],
) -> bool:
    path = "review/delivery-transaction.json"
    if not isinstance(transaction, dict):
        packet.unavailable("missing_delivery_transaction", path)
        return False
    if transaction.get("schema") != DELIVERY_TRANSACTION_SCHEMA:
        packet.unavailable("invalid_delivery_transaction", path, "schema")
        return False
    valid = True
    if binding is None or transaction.get("exact_head_sha") != binding["pr_head_commit"]:
        packet.unavailable("delivery_transaction_head_mismatch", path)
        valid = False
    if transaction.get("state") != "receipts_persisted":
        packet.unavailable("delivery_transaction_not_terminal", path)
        valid = False
    if transaction.get("failure") is not None:
        packet.unavailable("delivery_transaction_records_failure", path)
        valid = False
    cleanup = transaction.get("cleanup")
    if cleanup != {"status": "not_attempted"}:
        packet.unavailable("delivery_transaction_cleanup_mismatch", path)
        valid = False
    planned = transaction.get("planned")
    if not isinstance(planned, list):
        packet.unavailable("invalid_delivery_transaction", path, "planned")
        return False

    available: list[tuple[str, int, str, str]] = [
        (row["path"], row["line"], row["side"], row["body"])
        for row in prepared["payload"]["comments"]
    ]
    consumed: set[int] = set()
    for index, row in enumerate(planned):
        if not isinstance(row, dict):
            packet.unavailable("invalid_delivery_transaction_plan", path, str(index))
            valid = False
            continue
        exact_head = row.get("exact_head_sha")
        action = row.get("action")
        identity = (row.get("path"), row.get("line"), row.get("side"))
        digest = row.get("expected_body_digest")
        if (
            binding is None
            or exact_head != binding["pr_head_commit"]
            or action != "inline"
            or not isinstance(row.get("claim_id"), str)
            or not row.get("claim_id")
            or not isinstance(identity[0], str)
            or type(identity[1]) is not int
            or not isinstance(identity[2], str)
            or not isinstance(digest, str)
            or SHA256_RE.fullmatch(digest) is None
        ):
            packet.unavailable("invalid_delivery_transaction_plan", path, str(index))
            valid = False
            continue
        matches = [
            position
            for position, candidate in enumerate(available)
            if position not in consumed
            and candidate[:3] == identity
            and hashlib.sha256(candidate[3].encode("utf-8")).hexdigest() == digest
        ]
        if len(matches) != 1:
            packet.unavailable("delivery_transaction_payload_mismatch", path, str(index))
            valid = False
        else:
            consumed.add(matches[0])
    return valid


def post_result_state(
    packet: Packet,
    receipt: Any,
    transaction: Any,
    binding: dict[str, str] | None,
    prepared: dict[str, Any],
) -> str:
    path = "review/post-result.json"
    if not isinstance(receipt, dict):
        packet.unavailable("invalid_post_result", path)
        return "unverifiable"
    valid = prepared["payload_verified"]
    if not valid:
        packet.unavailable("post_success_payload_unverified", path)
    if receipt.get("schema_version") != 1 or receipt.get("status") != "ok":
        packet.unavailable("invalid_post_result", path)
        valid = False
    for key in (
        "repo_valid",
        "review_json_exists",
        "review_json_valid",
        "token_present",
        "payload_written",
        "post_stdout_written",
        "post_stderr_written",
    ):
        if receipt.get(key) is not True:
            packet.unavailable("post_success_precondition_missing", path, key)
            valid = False
    expected_metadata = {
        "review_event": prepared["event"],
        "review_body_bytes": prepared["body_bytes"],
        "review_comment_count": prepared["comment_count"],
        "comments": prepared["comment_count"],
    }
    for key, expected in expected_metadata.items():
        if receipt.get(key) != expected:
            packet.unavailable("post_success_payload_mismatch", path, key)
            valid = False
    pull_number = receipt.get("pull_number")
    if type(pull_number) is not int or pull_number <= 0:
        packet.unavailable("invalid_post_pull_number", path)
        valid = False
    status = receipt.get("http_status")
    if type(status) is not int or not 200 <= status < 300:
        packet.unavailable("post_success_http_status_invalid", path)
        valid = False
    for artifact, code in (
        ("review/post-stdout.json", "post_stdout_missing"),
        ("review/post-stderr.txt", "post_stderr_missing"),
    ):
        try:
            exists = packet.path(artifact).is_file()
        except OSError:
            exists = False
        if not exists:
            packet.unavailable(code, artifact)
            valid = False
    response = receipt.get("response")
    if not isinstance(response, dict) or response.get("state") != "COMMENTED":
        packet.unavailable("invalid_post_response_state", path)
        valid = False
    commit = response_commit(response)
    if commit is None:
        packet.observe("post_response_head_unavailable", path)
        valid = False
    if not validate_delivery_transaction(packet, transaction, binding, prepared):
        valid = False
    if not valid or binding is None:
        return "unverifiable"
    if commit != binding["pr_head_commit"]:
        packet.issue("post_response_head_mismatch", path, commit)
        return "failed"
    return "confirmed"


def post_error_state(packet: Packet, receipt: Any) -> str:
    path = "review/post-error.json"
    if not isinstance(receipt, dict):
        packet.unavailable("invalid_post_error", path)
        return "unverifiable"
    if receipt.get("schema_version") != 1 or receipt.get("status") != "failed":
        packet.unavailable("invalid_post_error", path)
        return "unverifiable"
    pair = (receipt.get("error_kind"), receipt.get("failure_stage"))
    if pair not in POST_ERROR_PAIRS:
        packet.unavailable("invalid_post_error_classification", path, f"{pair[0]}|{pair[1]}")
        return "unverifiable"
    return "failed"


def valid_skip_post_result(packet: Packet, receipt: Any, skip: dict[str, Any]) -> bool:
    path = "review/post-result.json"
    if receipt != skip:
        packet.unavailable("skip_post_result_mismatch", path)
        return False
    return True



# The post command retains older diagnostics across retries. Only the current
# marker selects a receipt. A legacy XOR is never a fallback for a broken marker.
CURRENT_POST = "review/post-current.json"
GATE = "review/gate_outcome.json"
GRAPH = "review/claim_graph.json"
ATTEMPT = "review/delivery-attempt.json"
DECISIONS = "review/delivery-retry-decisions.json"
RESULT = "review/post-result.json"
ERROR = "review/post-error.json"


def current_contract(gate: Any, result: Any) -> bool:
    if isinstance(gate, dict) and any(key in gate for key in (
        "prepared_delivery", "delivery_result", "delivery_attempt", "delivery_reason",
        "code_gate_result", "delivery_receipt_sha256", "delivery_review_sha256",
    )):
        return True
    return (isinstance(result, dict) and isinstance(result.get("response"), dict)
            and "delivery_confirmation" in result["response"])


class DeliveryMismatch(ValueError):
    def __init__(self, artifact: str, code: str):
        self.artifact = artifact
        self.code = code
        super().__init__(code)


def require_delivery(condition: bool, artifact: str, code: str) -> None:
    if not condition:
        raise DeliveryMismatch(artifact, code)


def exact(actual: Any, expected: Any) -> bool:
    # Python otherwise accepts True as 1 and 0.0 as 0 in nested records.
    return canonical(actual) == canonical(expected)


def positive_id(value: Any) -> bool:
    return ((type(value) is int or (isinstance(value, str)
             and re.fullmatch(r"[1-9][0-9]{0,19}", value) is not None))
            and 0 < int(value) < 2**64)


def receipt_id(value: Any) -> bool:
    return isinstance(value, str) and positive_id(value)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def submitted_body(review: dict, payload: dict) -> tuple[str, bool]:
    """Derive the review body still owed after confirming all inline surfaces."""
    body, comments = payload["body"], payload["comments"]
    if not comments:
        return body, False
    decision = "## Decision\n\n- Needs reviewer attention before upstream: findings remain.\n"
    heading = "\n## Confirmed findings\n\n"
    rendered = [decision, heading]
    for row in review["comments"]:
        sentence = public_comment_body({"body": row["body"]}).strip()
        if not sentence.endswith((".", "!", "?")):
            sentence += "."
        rendered.append("- " + sentence.replace("|", "\\|") + "\n")
    prefix = "".join(rendered)
    if body.startswith(prefix):
        rest = body[len(prefix):]
        if rest and not rest.startswith("\n## "):
            decision += heading
        return decision + rest, not rest
    # Non-rendered input can repeat full wire comments. Remove at most one
    # complete, contiguous occurrence per confirmed comment. Leave all other
    # text intact, including partial matches and independent summary findings.
    for row in comments:
        lines = body.splitlines()
        match = row["body"].splitlines()
        if not match:
            continue
        for i in range(len(lines) - len(match) + 1):
            if (lines[i].strip().removeprefix("- ") == match[0]
                    and lines[i + 1:i + len(match)] == match[1:]):
                body = "\n".join(lines[:i] + lines[i + len(match):])
                break
    duplicate_only = all(line.strip() in ("", "## Findings", "## Confirmed findings")
                         for line in body.splitlines())
    return body, duplicate_only


def post_failure(receipt: dict) -> tuple[str, str]:
    stage, kind = receipt.get("failure_stage"), receipt.get("error_kind")
    allowed = {
        "preflight": ("missing_token", "invalid_repo", "missing_pull_number",
                      "prepared_review_changed", "prepared_skip_changed",
                      "invalid_publication_revision", "claim_revision_mismatch",
                      "stale_head", "invalid_delivery_id", "previous_attempt_unresolved",
                      "post_http_error", "post_failed", "remote_outcome_unknown"),
        "payload_validation": ("invalid_review_payload",),
        "network_post": ("post_http_error", "post_failed", "remote_outcome_unknown",
                         "invalid_delivery_id", "body_unconfirmed", "stale_head",
                         "receipt_persistence"),
        "reconciliation": ("previous_attempt_unresolved", "body_unconfirmed", "invalid_delivery_id"),
        "unknown": ("failed",),
    }
    require_delivery(receipt.get("status") == "failed" and kind in allowed.get(stage, ())
                     and type(receipt.get("failure_tolerated")) is bool
                     and receipt.get("fail_on_post_error") is not receipt["failure_tolerated"]
                     and type(receipt.get("fail_on_post_error")) is bool,
                     ERROR, "invalid_post_error_classification")
    if kind == "missing_token":
        require_delivery(receipt.get("token_present") is False, ERROR, "invalid_post_token_state")
    attempt = {"preflight": "blocked", "payload_validation": "blocked",
               "network_post": "attempted", "reconciliation": "not_attempted"}
    if kind in ("invalid_repo", "missing_pull_number", "invalid_review_payload",
                "post_http_error", "failed"):
        kind = "post_failed"
    return attempt.get(stage, "unknown"), kind


class CurrentDelivery:
    """Compare current post evidence without trusting gate projections or file order."""

    def __init__(self, packet: Packet, admission: dict, binding: dict, gate: dict):
        self.packet = packet
        self.admission = admission
        self.head = binding["pr_head_commit"]
        self.revision = {k: binding[k] for k in ("digest", "semantics", "reviewed_commit")}
        self.gate = gate

    def load(self, path: str, shape: type = dict) -> Any:
        data = self.packet.load(path, required=True)
        require_delivery(isinstance(data, shape), path, "missing_or_invalid_delivery_record")
        return data

    def digest(self, path: str) -> str:
        data = self.packet.read(path, required=True)
        require_delivery(data is not None, path, "missing_delivery_bytes")
        return sha256(data)

    def projection(self, result: str, attempt: str, reason: str) -> str:
        publication = {"confirmed": "posted", "not_needed": "not_needed",
                       "failed": "failed"}.get(result, "not_proven")
        code = self.gate.get("code_gate_result")
        aggregate = "not_proven" if publication in ("failed", "not_proven") else code
        expected = {"publication_result": publication, "delivery_result": result,
                    "delivery_attempt": attempt, "delivery_reason": reason,
                    "gate_result": aggregate, "revision": self.revision}
        require_delivery(code in ("pass", "finding", "not_proven")
                         and all(self.gate.get(k) == v for k, v in expected.items()),
                         GATE, "delivery_projection_mismatch")
        return result

    def compare(self, terminal: dict, review: Any, skip: Any, marker: Any,
                result: Any, error: Any) -> tuple[str, str]:
        prepared = review is not None
        path = "review/github-review.json" if prepared else "review/github-review-skip.json"
        if prepared:
            graph = self.load(GRAPH)
            require_delivery(graph.get("schema") == "ub-review.claim_graph.v1"
                             and graph.get("revision") == self.revision,
                             GRAPH, "delivery_graph_revision_mismatch")
            facts = prepared_review_facts(self.packet, review)
            require_delivery(facts is not None and terminal["review_payload_status"] == "prepared"
                             and terminal.get("model_mode") == "auto"
                             and exact(terminal["inline_comments"], facts["comment_count"]),
                             path, "terminal_payload_mismatch")
            initial = ("prepared", "not_attempted", "post_confirmation_unavailable")
        else:
            require_delivery(validate_skip_receipt(self.packet, skip) is not None
                             and skip["review_payload_status"] == terminal["review_payload_status"]
                             and skip["terminal_state"] == terminal["status"]
                             and exact(skip["inline_comments"], terminal["inline_comments"])
                             and exact(skip["summary_only_findings"], terminal["summary_only_findings"]),
                             path, "terminal_skip_mismatch")
            material = (terminal["inline_comments"], terminal["substantive_summary_only_findings"])
            require_delivery(all(type(n) is int and n >= 0 for n in material),
                             path, "invalid_terminal_finding_counts")
            if terminal["status"] == "failed-to-review":
                initial = ("unknown", "not_attempted", "post_confirmation_unavailable")
            elif any(material):
                initial = ("failed", "not_attempted", "public_value_withheld")
            else:
                initial = ("not_needed", "not_attempted", "public_value_not_needed")
        snapshot = {"kind": initial[0], "sha256": self.digest(path)}
        require_delivery(self.gate.get("prepared_delivery") == snapshot,
                         GATE, "prepared_delivery_mismatch")
        if marker is None:
            require_delivery(CURRENT_POST not in self.packet.sources
                             and result is None and error is None
                             and "delivery_receipt_sha256" not in self.gate
                             and "delivery_review_sha256" not in self.gate
                             and all(self.packet.read(p) is None for p in (
                                 ATTEMPT, DECISIONS, RESULT, ERROR, "review/delivery-transaction.json",
                                 "review/github-review-post-payload.json", "review/delivery-reply-receipts.json",
                                 "review/delivery-reconciliation.json", "review/delivery-receipts.json")),
                             CURRENT_POST, "current_post_missing")
            return initial[0], self.projection(*initial)
        require_delivery(isinstance(marker, dict)
                         and marker.get("schema") == "ub-review.current_post.v1"
                         and marker.get("prepared_delivery") == snapshot
                         and marker.get("revision") == self.revision
                         and marker.get("publication_head") == self.head,
                         CURRENT_POST, "current_post_subject_mismatch")
        selected = marker.get("receipt")
        require_delivery(isinstance(selected, dict)
                         and selected.get("file") in ("post-error.json", "post-result.json"),
                         CURRENT_POST, "current_post_unresolved")
        failed = selected["file"] == "post-error.json"
        receipt = error if failed else result
        source = ERROR if failed else RESULT
        require_delivery(isinstance(receipt, dict) and exact(receipt.get("schema_version"), 1)
                         and selected.get("sha256") == self.digest(source),
                         source, "current_post_receipt_mismatch")
        # Rust hashes the compact serde_json::Value for the gate, but the
        # marker names the persisted bytes. These are different commitments.
        require_delivery(self.gate.get("delivery_receipt_sha256") == sha256(canonical(receipt)[:-1])
                         and "delivery_review_sha256" in self.gate
                         and self.gate["delivery_review_sha256"] == (snapshot["sha256"] if prepared else None),
                         GATE, "current_post_digest_mismatch")
        if not failed and not prepared:
            require_delivery(exact(receipt, skip), RESULT, "skip_post_result_mismatch")
            return initial[0], self.projection(*initial)
        require_delivery(receipt.get("repo") == marker.get("repo")
                         and exact(receipt.get("pull_number"), marker.get("pull_number")),
                         source, "current_post_target_mismatch")
        if failed:
            return initial[0], self.projection("failed", *post_failure(receipt))
        require_delivery(prepared, RESULT, "post_without_preparation")
        attempt = self.confirm(review, facts, receipt)
        return initial[0], self.projection("confirmed", attempt, "current_revision_confirmed")

    def confirm(self, review: dict, facts: dict, receipt: dict) -> str:
        payload, count = facts["payload"], facts["comment_count"]
        metadata = {"review_event": facts["event"], "review_body_bytes": facts["body_bytes"],
                    "review_comment_count": count, "comments": count, "off_diff_comment_count": 0}
        repo, number = receipt.get("repo"), receipt.get("pull_number")
        flags = ("repo_valid", "review_json_exists", "review_json_valid", "token_present", "payload_written")
        require_delivery(receipt.get("status") == "ok" and facts["payload_verified"]
                         and exact(self.load("review/github-review-post-payload.json"), payload)
                         and all(receipt.get(k) is True for k in flags)
                         and all(exact(receipt.get(k), v) for k, v in metadata.items())
                         and isinstance(repo, str)
                         and re.fullmatch(r"[\w.-]+/[\w.-]+", repo, re.ASCII) is not None
                         and type(number) is int and positive_id(number)
                         and type(receipt.get("http_status")) is int
                         and 200 <= receipt["http_status"] < 300,
                         RESULT, "post_success_payload_mismatch")
        response = receipt["response"]
        confirmation = response["delivery_confirmation"]
        kind = confirmation.get("kind")
        expected = {"kind": kind, "exact_head_sha": self.head, "planned_count": count,
                    "confirmed_count": count, "decisions_sha256": self.digest(DECISIONS)}
        require_delivery(kind in ("submitted_review", "reconciled_comments")
                         and exact(confirmation, expected),
                         RESULT, "delivery_confirmation_mismatch")
        plan = self.plan(payload)
        decisions = self.load(DECISIONS, list)
        require_delivery(len(decisions) == count, DECISIONS, "delivery_decision_count_mismatch")
        pending, replies, prior, seen = [], [], [], set()
        for identity, row in zip(plan, decisions):
            observation = row["observation"]
            source, comment_id = observation["source"], observation["comment_id"]
            new = "pending_review" if identity["action"] == "inline" else "new_reply"
            require_delivery(exact(row["identity"], identity) and row["status"] == "confirmed_current_head"
                             and source in ("current_comment", new) and receipt_id(comment_id)
                             and comment_id != identity["source_thread_id"] and comment_id not in seen,
                             DECISIONS, "delivery_decision_identity_mismatch")
            seen.add(comment_id)
            if source == "pending_review":
                pending.append((identity, comment_id))
            elif source == "new_reply":
                replies.append((identity, comment_id))
            else:
                prior.append((identity, comment_id))
        grouped = kind == "submitted_review"
        attempted = grouped or bool(replies)
        reserved = self.packet.read(ATTEMPT) is not None
        if attempted or reserved:
            self.reservation(payload, repo, number)
        elif prior:
            # A live reply can exist without any local attempt. A missing
            # reservation beside retained write evidence is a broken retry,
            # even if the decision now calls it a current comment.
            local_writes = ("delivery-reply-receipts", "delivery-reply-payload",
                            "delivery-transaction", "delivery-reconciliation", "delivery-receipts",
                            "delivery-pending-review-payload", "delivery-submit-review-payload")
            require_delivery(not any(self.packet.read(f"review/{name}.json") is not None
                                     for name in local_writes), ATTEMPT, "missing_retry_reservation")
        if prior:
            self.prior_receipts(prior, reserved and not attempted)
        if replies:
            self.reply_receipts(replies)
        body, accounted = submitted_body(review, payload)
        if grouped:
            require_delivery((not count or bool(pending)) and positive_id(response.get("id"))
                             and response.get("state") in ("COMMENTED", "commented")
                             and response.get("commit_id", self.head) == self.head
                             and response.get("body", body) == body
                             and receipt.get("post_stdout_written") is True
                             and receipt.get("post_stderr_written") is True,
                             RESULT, "invalid_current_review_submission")
            self.grouped(payload, response, pending, body)
        else:
            # The comments endpoint cannot publish a separate summary. A retry
            # may have confirmed every item without performing a new write.
            expected_response = ({"state": "commented", "id": replies[-1][1]}
                                 if replies else {"state": "already_delivered"})
            require_delivery(bool(count) and not pending and accounted
                             and exact(response, dict(expected_response, delivery_confirmation=confirmation)),
                             RESULT, "unconfirmed_comments_or_body")
        return "attempted" if attempted else "not_attempted"

    def reservation(self, payload: dict, repo: str, number: int) -> None:
        record = self.load(ATTEMPT)
        api = record.get("api")
        # The reservation hashes a Rust struct in declaration order (unlike
        # the receipt's serde_json::Value). Rebuild it from the prepared review.
        wire = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode()
        expected = {"schema": "ub-review.delivery_attempt.v1", "api": api,
                    "repo": repo, "pull_number": number, "exact_head_sha": self.head,
                    "payload_digest": sha256(wire)}
        require_delivery(isinstance(api, str) and re.fullmatch(r"https?://[^\s/?#@]+(?:/[^\s?#]*)?", api)
                         and not api.endswith("/") and exact(record, expected),
                         ATTEMPT, "delivery_attempt_mismatch")

    def plan(self, payload: dict) -> list[dict]:
        graph = self.load(GRAPH)
        labels = {self.head}
        if self.revision["semantics"] == "merge_result":
            self.merge_binding(payload)
            labels.update(("HEAD", self.revision["reviewed_commit"]))
        else:
            # Preserve the saved label for display only. A branch name never
            # supplies an object identity and a different literal cannot alias H.
            label = graph.get("head_sha")
            saved = ("plan.json", "resolved-plan.json", "review/metrics.json")
            if label != self.head or any(self.packet.read(p) is not None for p in saved):
                require_delivery(self.revision["reviewed_commit"] == self.head
                                 and isinstance(label, str) and label
                                 and (label == self.head or not re.fullmatch(r"[A-Fa-f0-9]{40}(?:[A-Fa-f0-9]{24})?", label))
                                 and all(self.load(p).get("head") == label for p in saved)
                                 and all(t.get("head_sha") == label for t in graph.get("topics", [])),
                                 GRAPH, "delivery_graph_revision_mismatch")
                labels = {label}
        require_delivery(graph.get("schema") == "ub-review.claim_graph.v1"
                         and graph.get("revision") == self.revision
                         and graph.get("head_sha") in labels and isinstance(graph.get("topics"), list),
                         GRAPH, "delivery_graph_revision_mismatch")
        # Only compiler-selected public topics may authorize a location.
        # A private observation with the same anchor is not another delivery.
        topics = {}
        for topic in graph["topics"]:
            if topic.get("delivery") != "inline-candidate":
                continue
            key = (topic["path"].strip().replace("\\", "/"), topic["anchor"])
            require_delivery(topic.get("head_sha") in labels and type(key[1]) is int
                             and key not in topics, GRAPH, "ambiguous_delivery_topic")
            topics[key] = topic
        plan, seen = [], set()
        for comment in payload["comments"]:
            path = comment["path"].strip().replace("\\", "/")
            topic = topics.pop((path, comment["line"]), None)
            require_delivery(topic is not None, GRAPH, "missing_delivery_topic")
            claim, action = topic["claim_id"], topic["planned_action"]
            parent = topic.get("planned_thread_id")
            require_delivery(isinstance(claim, str) and claim and claim not in seen
                             and comment["side"] in ("RIGHT", "LEFT")
                             and ((action == "reply" and receipt_id(parent))
                                  or (action == "inline" and parent is None)),
                             GRAPH, "invalid_delivery_topic")
            seen.add(claim)
            plan.append({"claim_id": claim, "action": action, "source_thread_id": parent,
                         "path": path, "line": comment["line"], "side": comment["side"],
                         "exact_head_sha": self.head,
                         "expected_body_digest": sha256(comment["body"].encode())})
        return plan

    def merge_binding(self, payload: dict) -> None:
        path = "review/delivery-revision-binding.json"
        link = self.load(path)
        require_delivery(link.get("schema") == "ub-review.delivery_revision_binding.v1"
                         and link.get("publication_head") == self.head
                         and exact(link.get("admission"), self.admission),
                         path, "delivery_revision_mismatch")
        # revision_binding already parsed and normalized the canonical identity.
        sides = dict(line.split("=", 1) for line in self.admission["identity_canonical"].splitlines()[1:])
        for key, role in (("merge_object", "reviewed"), ("head_object", "head"), ("base_object", "base")):
            obj = link[key]
            require_delivery((obj["sha"], obj["tree"]["sha"]) == parse_pair(sides[role]),
                             path, "delivery_object_mismatch")
        parents = [p["sha"] for p in link["merge_object"]["parents"]]
        paths = sorted({c["path"] for c in payload["comments"]})
        require_delivery(parents == [link["base_object"]["sha"], self.head]
                         and all(c["side"] == "RIGHT" for c in payload["comments"])
                         and [a["path"] for a in link["anchors"]] == paths
                         and all(valid_oid(a["blob"]) for a in link["anchors"]),
                         path, "delivery_merge_anchor_mismatch")

    def reply_receipts(self, replies: list[tuple[dict, str]]) -> None:
        path = "review/delivery-reply-receipts.json"
        recorded = self.load(path, list)
        require_delivery(len(recorded) == len(replies), path, "reply_receipt_count_mismatch")
        for row, (identity, comment_id) in zip(recorded, replies):
            expected = dict(identity, schema="ub-review.reply_delivery_receipt.v1",
                            confirmed_head_sha=self.head, comment_id=comment_id)
            if "review_id" in row:
                require_delivery(receipt_id(row["review_id"]), path, "invalid_reply_review_id")
                expected["review_id"] = row["review_id"]
            require_delivery(exact(row, expected), path, "reply_receipt_mismatch")

    def prior_receipts(self, prior: list[tuple[dict, str]], reserved: bool) -> None:
        # A write creates a fresh reservation. A previously reserved retry can
        # only re-observe existing comments. It cannot send another request.
        # For replies without an earlier reservation the producer can instead
        # reconcile a unique live match on the exact source thread.
        replies = [pair for pair in prior if pair[0]["action"] == "reply"]
        if replies and reserved:
            self.reply_receipts(replies)
        inline = [pair for pair in prior if pair[0]["action"] == "inline"]
        if not inline:
            return
        path = "review/delivery-reconciliation.json"
        recon = self.load(path)
        review_id = recon.get("review_id")
        require_delivery(receipt_id(review_id), path, "missing_prior_delivery_review")
        self.transaction(inline, review_id)

    def transaction(self, pending: list[tuple[dict, str]], review_id: str) -> None:
        tx_path = "review/delivery-transaction.json"
        transaction = self.load(tx_path)
        # DeliveryTransaction sorts by DeliveryIdentity. This revision is
        # shared and claim IDs are unique. Decisions and the submitted
        # payload must retain their original review order.
        plan = sorted((item for item, _ in pending), key=lambda item: item["claim_id"])
        require_delivery(transaction.get("schema") == DELIVERY_TRANSACTION_SCHEMA
                         and transaction.get("state") == "receipts_persisted"
                         and transaction.get("exact_head_sha") == self.head
                         and transaction.get("failure") is None
                         and transaction.get("cleanup") == {"status": "not_attempted"}
                         and exact(transaction.get("planned"), plan),
                         tx_path, "current_transaction_mismatch")
        recon_path = "review/delivery-reconciliation.json"
        recon = self.load(recon_path)
        records = self.load("review/delivery-receipts.json", list)
        expected = {"schema": "ub-review.delivery_reconciliation.v1", "review_id": review_id,
                    "planned_count": len(plan), "observed_count": len(plan),
                    "exact_head_sha": self.head, "receipts": records}
        require_delivery(exact(recon, expected) and len(records) == len(plan),
                         recon_path, "current_reconciliation_mismatch")
        receipts = {key: dict(item, schema="ub-review.delivery_receipt.v1", comment_id=key,
                              review_id=review_id, confirmed_head_sha=self.head)
                    for item, key in pending}
        require_delivery(all(exact(row, receipts.pop(row["comment_id"], None)) for row in records)
                         and not receipts, recon_path, "current_delivery_receipt_mismatch")

    def grouped(self, payload: dict, response: dict, pending: list[tuple[dict, str]], body: str) -> None:
        review_id = str(response["id"])
        self.transaction(pending, review_id)
        plan = [item for item, _ in pending]
        sent = self.load("review/delivery-pending-review-payload.json")
        created = self.load("review/pending-review-stdout.json")
        comments = {(c["path"].strip().replace("\\", "/"), c["line"]): c for c in payload["comments"]}
        selected = [comments[(row["path"], row["line"])] for row in plan]
        require_delivery(exact(sent, {"commit_id": self.head, "body": payload["body"], "comments": selected})
                         and positive_id(created.get("id")) and str(created["id"]) == review_id
                         and created.get("commit_id", self.head) == self.head
                         and created.get("state", "PENDING") in ("PENDING", "pending"),
                         "review/pending-review-stdout.json", "current_pending_review_mismatch")
        listed_path = "review/delivery-pending-review-comments.json"
        listed = self.load(listed_path, list)
        remaining = {key: value for value, key in pending}
        for row in listed:
            item = remaining.pop(str(row.get("id")), None)
            require_delivery(item is not None and positive_id(row.get("id"))
                             and row.get("in_reply_to_id") is None
                             and str(row.get("pull_request_review_id", review_id)) == review_id
                             and row["commit_id"] == self.head
                             and row["path"].strip().replace("\\", "/") == item["path"]
                             and exact(row["line"], item["line"]) and row["side"] == item["side"]
                             and sha256(row["body"].encode()) == item["expected_body_digest"],
                             listed_path, "current_pending_comment_mismatch")
        require_delivery(not remaining, listed_path, "missing_current_pending_comments")
        submitted = self.load("review/delivery-submit-review-payload.json")
        stdout = self.load("review/post-stdout.json")
        bare = {k: v for k, v in response.items() if k != "delivery_confirmation"}
        require_delivery(submitted == {"event": "COMMENT", "body": body}
                         and exact(stdout, bare) and self.packet.read("review/post-stderr.txt", required=True) is not None,
                         RESULT, "current_submission_mismatch")


def reconcile(root: Path) -> dict[str, Any]:
    packet = Packet(root)
    admission = packet.load("input/revision-admission.json", required=True)
    binding = revision_binding(packet, admission)
    gate = packet.load("review/gate_outcome.json", required=True)
    publication = gate_projection(packet, gate, binding)
    terminal_value = packet.load("review/terminal_state.json", required=True)
    terminal = terminal_projection(packet, terminal_value)

    review = packet.load("review/github-review.json")
    skip_value = packet.load("review/github-review-skip.json")
    result = packet.load("review/post-result.json")
    error = packet.load("review/post-error.json")
    transaction = packet.load("review/delivery-transaction.json")

    review_present = review is not None
    skip_present = skip_value is not None
    result_present = result is not None
    error_present = error is not None

    preparation_state = "unverifiable"
    delivery_state = "unverifiable"

    preparation_xor = review_present == skip_present
    marker = packet.load(CURRENT_POST)
    current = current_contract(gate, result) or CURRENT_POST in packet.sources
    post_xor = result_present and error_present and not current
    if preparation_xor:
        packet.issue("prepared_review_xor_violation", "review")
        if not review_present:
            packet.input_unavailable = True
    if post_xor:
        packet.issue("post_receipt_xor_violation", "review")

    if preparation_xor or post_xor:
        pass
    elif current:
        if binding is not None and publication is not None and terminal is not None:
            try:
                reader = CurrentDelivery(packet, admission, binding, gate)
                preparation_state, delivery_state = reader.compare(
                    terminal_value, review, skip_value, marker, result, error
                )
            except DeliveryMismatch as exc:
                packet.issue(exc.code, exc.artifact)
            except (AttributeError, IndexError, KeyError, OSError, RecursionError, TypeError, ValueError):
                packet.unavailable("invalid_current_delivery_record", CURRENT_POST)
    elif review_present:
        prepared = prepared_review_facts(packet, review)
        if prepared is not None:
            preparation_state = "prepared"
            if terminal is not None and terminal["review_payload_status"] != "prepared":
                packet.issue("terminal_payload_mismatch", "review/terminal_state.json")
            if result_present:
                delivery_state = post_result_state(
                    packet, result, transaction, binding, prepared
                )
            elif error_present:
                delivery_state = post_error_state(packet, error)
            else:
                delivery_state = "prepared"
                packet.observe("post_attempt_not_recorded", "review/github-review.json")
    else:
        skip = validate_skip_receipt(packet, skip_value)
        if skip is not None:
            preparation_state = "not_needed"
            if terminal is not None:
                if terminal["review_payload_status"] != skip["review_payload_status"]:
                    packet.issue("terminal_payload_mismatch", "review/terminal_state.json")
                if terminal["status"] != skip["terminal_state"]:
                    packet.issue("terminal_status_mismatch", "review/terminal_state.json")
            if result_present:
                if valid_skip_post_result(packet, result, skip):
                    delivery_state = "not_needed"
            elif error_present:
                delivery_state = post_error_state(packet, error)
                if delivery_state == "failed":
                    packet.issue("post_error_present_for_skip", "review/post-error.json")
            else:
                delivery_state = "not_needed"

    if publication is not None:
        if delivery_state == "confirmed" and publication != "posted":
            packet.issue("confirmed_delivery_not_projected_posted", "review/gate_outcome.json")
        elif delivery_state == "failed" and publication == "posted":
            packet.issue("failed_delivery_projected_posted", "review/gate_outcome.json")
        elif delivery_state == "prepared" and publication == "posted":
            packet.issue("prepared_payload_projected_posted", "review/gate_outcome.json")
        elif delivery_state == "not_needed" and publication == "posted":
            packet.issue("skipped_review_projected_posted", "review/gate_outcome.json")
        elif delivery_state == "unverifiable" and publication == "posted":
            packet.issue("unverifiable_delivery_projected_posted", "review/gate_outcome.json")

    complete = (
        binding is not None
        and terminal is not None
        and publication is not None
        and preparation_state != "unverifiable"
        and delivery_state != "unverifiable"
    )
    if packet.input_unavailable:
        status = "unverifiable"
    elif packet.issues or packet.issues_truncated:
        status = "contradictory"
    elif complete:
        status = "coherent"
    else:
        status = "unverifiable"

    report = {
        "schema": SCHEMA,
        "authority": "shadow-only",
        "status": status,
        "revision": binding,
        "preparation_state": preparation_state,
        "delivery_state": delivery_state,
        "gate_publication_result": publication,
        "input_unavailable": packet.input_unavailable,
        "issue_count_retained": len(packet.issues),
        "issues_truncated": packet.issues_truncated,
        "observations_truncated": packet.observations_truncated,
        "issues": [
            {"code": code, "artifact": artifact, "identity": identity}
            for code, artifact, identity in sorted(packet.issues)
        ],
        "observations": [
            {"code": code, "artifact": artifact, "identity": identity}
            for code, artifact, identity in sorted(packet.observations)
        ],
        "source_artifacts": [packet.sources[name] for name in sorted(packet.sources)],
    }
    if len(canonical(report)) > MAX_REPORT_BYTES:
        raise PacketError("publication reconciliation report exceeds hard byte limit")
    return report


def publish_report(root: Path, report: dict[str, Any]) -> None:
    packet = Packet(root)
    destination = packet.path(REPORT_PATH)
    destination.parent.mkdir(parents=True, exist_ok=True)
    data = canonical(report)
    if len(data) > MAX_REPORT_BYTES:
        raise PacketError("report byte budget exceeded")
    descriptor, temporary = tempfile.mkstemp(
        prefix=".publication-boundary-", dir=destination.parent
    )
    try:
        with os.fdopen(descriptor, "wb") as stream:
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
    parser.add_argument(
        "--write-report",
        action="store_true",
        help=f"atomically write only {REPORT_PATH}",
    )
    args = parser.parse_args(argv)
    try:
        if args.write_report:
            old_report = Packet(args.packet).path(REPORT_PATH)
            if old_report.exists():
                old_report.unlink()
        report = reconcile(args.packet)
        if args.write_report:
            publish_report(args.packet, report)
        sys.stdout.buffer.write(canonical(report))
        if report["input_unavailable"]:
            return 2
        return 0 if report["status"] == "coherent" else 1
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RecursionError):
        print(
            "publication-boundary verification failed: input, output, or budget unavailable",
            file=sys.stderr,
        )
        return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
