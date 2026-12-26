#!/usr/bin/env python3
"""Executable #957 publication-boundary reconciliation regressions."""
from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location(
    "publication_boundaries",
    HERE / "reconcile-publication-boundaries.py",
)
assert SPEC is not None and SPEC.loader is not None
subject = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(subject)


def write_json(root: Path, path: str, value: object) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(subject.canonical(value))


def read_json(root: Path, path: str) -> object:
    return json.loads((root / path).read_bytes())


def revision_identity(semantics: str = "merge_result") -> dict[str, str]:
    base = ("1" * 40, "2" * 40)
    head = ("3" * 40, "4" * 40)
    merge = ("5" * 40, "6" * 40)
    reviewed = head if semantics == "candidate_head" else merge
    canonical_text = "\n".join(
        [
            subject.REVISION_CANONICAL_VERSION,
            f"semantics={semantics}",
            f"base={base[0]} {base[1]}",
            f"head={head[0]} {head[1]}",
            f"reviewed={reviewed[0]} {reviewed[1]}",
            "merge=-" if semantics == "candidate_head" else f"merge={merge[0]} {merge[1]}",
            f"changed_paths={'7' * 64}",
            f"diff={'8' * 64}",
        ]
    ) + "\n"
    digest = hashlib.sha256(
        subject.REVISION_DIGEST_DOMAIN + b"\x00" + canonical_text.encode("utf-8")
    ).hexdigest()
    return {
        "canonical": canonical_text,
        "digest": digest,
        "semantics": semantics,
        "reviewed_commit": reviewed[0],
        "pr_head_commit": head[0],
    }


def skip_receipt(payload_status: str = "skipped_artifact_only_body") -> dict[str, object]:
    return {
        "schema_version": 1,
        "status": "skipped",
        "reason": "artifact-only",
        "review_payload_status": payload_status,
        "terminal_state": "sufficient",
        "github_review_json": None,
        "run_pass": "opened",
        "model_mode": "off",
        "inline_comments": 0,
        "summary_only_findings": 0,
        "missing_or_failed_sensor_evidence": 0,
        "missing_or_failed_model_evidence": 0,
    }


def base_packet(
    root: Path,
    *,
    prepared: bool = False,
    semantics: str = "merge_result",
    comments: list[dict[str, object]] | None = None,
) -> dict[str, str]:
    identity = revision_identity(semantics)
    write_json(
        root,
        "input/revision-admission.json",
        {
            "schema": subject.REVISION_ADMISSION_SCHEMA,
            "identity_canonical": identity["canonical"],
            "identity_digest": identity["digest"],
            "semantics": identity["semantics"],
            "reviewed_commit_oid": identity["reviewed_commit"],
            "pr_head_commit": identity["pr_head_commit"],
            "worktree_dirty": False,
        },
    )
    write_json(
        root,
        "review/gate_outcome.json",
        {
            "schema": "ub-review.gate_outcome.v1",
            "revision": {
                "digest": identity["digest"],
                "semantics": identity["semantics"],
                "reviewed_commit": identity["reviewed_commit"],
            },
            "conclusion": "pass",
            "analysis_result": "clean",
            "publication_result": "posted" if prepared else "not_needed",
            "gate_result": "pass",
        },
    )
    payload_status = "prepared" if prepared else "skipped_artifact_only_body"
    write_json(
        root,
        "review/terminal_state.json",
        {
            "schema": "ub-review.terminal_state.v1",
            "status": "needs-reviewer-attention" if prepared else "sufficient",
            "reviewer_value_present": prepared,
            "review_payload_status": payload_status,
        },
    )
    if prepared:
        write_json(
            root,
            "review/github-review.json",
            {
                "event": "COMMENT",
                "body": "Material review.",
                "comments": comments or [],
            },
        )
    else:
        write_json(root, "review/github-review-skip.json", skip_receipt(payload_status))
    return identity


def write_post_payload(root: Path) -> dict[str, object]:
    review = read_json(root, "review/github-review.json")
    payload = subject.expected_post_payload(review)
    write_json(root, "review/github-review-post-payload.json", payload)
    return payload


def write_transaction(
    root: Path,
    identity: dict[str, str],
    payload: dict[str, object],
    **changes: object,
) -> None:
    planned = []
    for index, comment in enumerate(payload["comments"]):
        planned.append(
            {
                "exact_head_sha": identity["pr_head_commit"],
                "claim_id": f"claim-{index}",
                "action": "inline",
                "path": comment["path"],
                "line": comment["line"],
                "side": comment["side"],
                "source_thread_id": None,
                "expected_body_digest": hashlib.sha256(
                    comment["body"].encode("utf-8")
                ).hexdigest(),
            }
        )
    transaction: dict[str, object] = {
        "schema": subject.DELIVERY_TRANSACTION_SCHEMA,
        "exact_head_sha": identity["pr_head_commit"],
        "planned": planned,
        "state": "receipts_persisted",
        "failure": None,
        "cleanup": {"status": "not_attempted"},
    }
    transaction.update(changes)
    write_json(root, "review/delivery-transaction.json", transaction)


def post_result(root: Path, identity: dict[str, str], *, commit: str | None = None) -> None:
    payload = write_post_payload(root)
    write_transaction(root, identity, payload)
    write_json(root, "review/post-stdout.json", {"id": 7})
    stderr = root / "review/post-stderr.txt"
    stderr.parent.mkdir(parents=True, exist_ok=True)
    stderr.write_text("", encoding="utf-8")
    write_json(
        root,
        "review/post-result.json",
        {
            "schema_version": 1,
            "status": "ok",
            "repo": "EffortlessMetrics/ub-review",
            "repo_valid": True,
            "pull_number": 1,
            "comments": len(payload["comments"]),
            "review_json": "target/ub-review/review/github-review.json",
            "review_json_exists": True,
            "review_json_valid": True,
            "review_event": "COMMENT",
            "review_body_bytes": len(payload["body"].encode("utf-8")),
            "review_comment_count": len(payload["comments"]),
            "http_status": 200,
            "token_present": True,
            "payload_written": True,
            "post_stdout_written": True,
            "post_stderr_written": True,
            "response": {
                "id": 7,
                "state": "COMMENTED",
                "commit_id": commit or identity["pr_head_commit"],
            },
        },
    )


def post_error(root: Path, **changes: object) -> None:
    receipt: dict[str, object] = {
        "schema_version": 1,
        "status": "failed",
        "error_kind": "post_failed",
        "failure_stage": "network_post",
    }
    receipt.update(changes)
    write_json(root, "review/post-error.json", receipt)



class CurrentPostBoundaries(unittest.TestCase):
    """Exercise the current command's two hashes and retry selection."""

    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        identity = base_packet(self.root, prepared=True)
        self.head = identity["pr_head_commit"]
        self.gate = self.get("gate_outcome")
        self.revision = self.gate["revision"]
        self.put("terminal_state", dict(self.get("terminal_state"), inline_comments=0, model_mode="auto",
                                        summary_only_findings=1, substantive_summary_only_findings=1))
        self.put("claim_graph", {"schema": "ub-review.claim_graph.v1", "head_sha": "HEAD",
                                 "revision": self.revision, "topics": []})
        self.put("delivery-revision-binding", {
            "schema": "ub-review.delivery_revision_binding.v1", "publication_head": self.head,
            "admission": read_json(self.root, "input/revision-admission.json"),
            "merge_object": {"sha": "5" * 40, "tree": {"sha": "6" * 40},
                             "parents": [{"sha": "1" * 40}, {"sha": self.head}]},
            "head_object": {"sha": self.head, "tree": {"sha": "4" * 40}},
            "base_object": {"sha": "1" * 40, "tree": {"sha": "2" * 40}}, "anchors": [],
        })
        self.gate.update(code_gate_result="not_proven", gate_result="not_proven",
                         delivery_result="confirmed", delivery_attempt="attempted",
                         delivery_reason="current_revision_confirmed")
        post_result(self.root, identity)
        review = self.get("github-review")
        self.reserve(review)
        self.put("delivery-retry-decisions", [])
        self.put("delivery-pending-review-payload", {"body": review["body"], "commit_id": self.head,
                                                      "comments": []})
        self.put("pending-review-stdout", {"id": 7, "state": "PENDING", "commit_id": self.head})
        self.put("delivery-pending-review-comments", [])
        self.put("delivery-submit-review-payload", {"body": review["body"], "event": "COMMENT"})
        self.put("post-stdout", {"id": 7, "state": "commented"})
        self.put("delivery-receipts", [])
        self.put("delivery-reconciliation", {"schema": "ub-review.delivery_reconciliation.v1",
                                             "review_id": "7", "exact_head_sha": self.head,
                                             "planned_count": 0, "observed_count": 0, "receipts": []})
        receipt = self.get("post-result")
        receipt.update(off_diff_comment_count=0, response=self.get("post-stdout"))
        self.put("post-result", receipt)
        self.seal()

    def get(self, name):
        return read_json(self.root, f"review/{name}.json")

    def put(self, name, value):
        write_json(self.root, f"review/{name}.json", value)

    def path(self, name):
        return self.root / "review" / (name + ".json")

    def digest(self, name):
        return hashlib.sha256(self.path(name).read_bytes()).hexdigest()

    def reserve(self, review):
        wire = json.dumps({k: review[k] for k in ("event", "body", "comments")},
                          separators=(",", ":")).encode()
        self.put("delivery-attempt", {
            "schema": "ub-review.delivery_attempt.v1", "api": "https://api.github.com",
            "repo": "EffortlessMetrics/ub-review", "pull_number": 1, "exact_head_sha": self.head,
            "payload_digest": hashlib.sha256(wire).hexdigest(),
        })

    def seal(self, source="post-result", kind="submitted_review"):
        receipt = self.get(source)
        if source == "post-result":
            receipt["response"]["delivery_confirmation"] = {
                "kind": kind, "exact_head_sha": self.head,
                "planned_count": receipt["comments"], "confirmed_count": receipt["comments"],
                "decisions_sha256": self.digest("delivery-retry-decisions"),
            }
            self.put(source, receipt)
        # The raw receipt file has a trailing newline. The gate's compact
        # serde_json::Value digest deliberately does not.
        compact = json.dumps(receipt, sort_keys=True, separators=(",", ":")).encode()
        raw = self.digest("github-review")
        self.gate.update(prepared_delivery={"kind": "prepared", "sha256": raw},
                         delivery_review_sha256=raw, delivery_receipt_sha256=hashlib.sha256(compact).hexdigest())
        self.put("gate_outcome", self.gate)
        self.put("post-current", {
            "schema": "ub-review.current_post.v1", "revision": self.revision,
            "prepared_delivery": self.gate["prepared_delivery"], "publication_head": self.head,
            "repo": receipt["repo"], "pull_number": receipt["pull_number"],
            "receipt": {"file": source + ".json", "sha256": self.digest(source)},
        })

    def replay(self, state=None):
        report = subject.reconcile(self.root)
        if state is None:
            self.assertNotEqual(report["status"], "coherent", report)
        else:
            self.assertEqual(report["status"], "coherent", report["issues"])
            self.assertEqual(report["delivery_state"], state)
        return report

    def test_current_preparation_needs_model_mode_and_nonempty_surface(self):
        terminal = self.get("terminal_state")
        self.replay("confirmed")
        for mode in ("off", "future", None, False):
            with self.subTest(mode=mode):
                self.put("terminal_state", dict(terminal, model_mode=mode))
                self.replay()
        self.put("terminal_state", {k: v for k, v in terminal.items() if k != "model_mode"})
        self.replay()
        self.put("terminal_state", terminal)
        self.put("github-review", dict(self.get("github-review"), body="  "))
        report = self.replay()
        self.assertIn("invalid_github_review", {r["code"] for r in report["issues"]})

    def test_summary_only_replay_separates_gate_digest_from_current_bytes(self):
        report = self.replay("confirmed")
        self.assertEqual(self.replay("confirmed"), report)
        self.assertEqual(self.get("gate_outcome")["gate_result"], "not_proven")
        self.assertIn("review/post-stderr.txt", {r["path"] for r in report["source_artifacts"]})
        self.put("gate_outcome", dict(self.gate, delivery_receipt_sha256=self.digest("post-result")))
        self.replay()
        self.put("gate_outcome", self.gate)
        self.path("post-result").write_bytes(self.path("post-result").read_bytes() + b" ")
        self.replay()

    def test_merge_objects_and_exact_publication_head_are_required(self):
        marker, link = self.get("post-current"), self.get("delivery-revision-binding")
        self.put("post-current", dict(marker, publication_head=self.revision["reviewed_commit"]))
        self.replay()
        self.put("post-current", marker)
        link["merge_object"]["parents"].reverse()
        self.put("delivery-revision-binding", link)
        self.replay()

    def test_current_post_wins_in_both_retry_directions(self):
        post_error(self.root, repo="EffortlessMetrics/ub-review", pull_number=1,
                   failure_tolerated=True, fail_on_post_error=False, error_kind="remote_outcome_unknown")
        self.replay("confirmed")
        self.gate.update(delivery_result="failed", publication_result="failed",
                         delivery_reason="remote_outcome_unknown")
        self.seal("post-error")
        self.replay("failed")
        self.put("post-current", dict(self.get("post-current"), receipt=None))
        self.replay()
        self.path("post-current").unlink()
        self.replay()

    def test_corrupt_transport_cannot_confirm_even_with_rehashed_receipt(self):
        original = self.get("post-result")
        for key, value in (("id", True), ("id", "07"), ("id", 2**64),
                           ("state", "PENDING"), ("commit_id", self.revision["reviewed_commit"])):
            with self.subTest(key=key, value=value):
                corrupted = dict(original["response"])
                del corrupted["delivery_confirmation"]
                corrupted[key] = value
                self.put("post-stdout", corrupted)
                self.put("post-result", dict(original, response=corrupted))
                self.seal()
                self.replay()
        self.put("post-result", original)
        self.put("post-stdout", {"id": 7, "state": "commented"})
        self.seal()
        self.replay("confirmed")
        for name in ("claim_graph", "github-review-post-payload", "delivery-attempt",
                     "delivery-transaction", "delivery-reconciliation", "delivery-retry-decisions",
                     "delivery-pending-review-comments", "pending-review-stdout", "post-stdout",
                     "delivery-submit-review-payload", "delivery-receipts", "post-current"):
            with self.subTest(name=name):
                data = self.path(name).read_bytes()
                self.path(name).unlink()
                self.replay()
                self.path(name).write_bytes(data)

    def prior_comment(self, action="reply"):
        parent = "8" if action == "reply" else None
        for name in ("delivery-attempt", "delivery-transaction", "delivery-reconciliation",
                     "delivery-pending-review-comments", "pending-review-stdout", "post-stdout",
                     "delivery-pending-review-payload", "delivery-submit-review-payload", "delivery-receipts"):
            self.path(name).unlink()
        (self.root / "review/post-stderr.txt").unlink()
        self.put("terminal_state", dict(self.get("terminal_state"), inline_comments=1,
                                        summary_only_findings=0, substantive_summary_only_findings=0))
        self.put("claim_graph", dict(self.get("claim_graph"), topics=[{
            "claim_id": "c", "head_sha": "HEAD", "path": "src/a.rs", "anchor": 4,
            "delivery": "inline-candidate", "planned_action": action, "planned_thread_id": parent,
        }]))
        self.put("delivery-revision-binding", dict(self.get("delivery-revision-binding"),
                                                   anchors=[{"path": "src/a.rs", "blob": "b" * 40}]))
        identity = {"claim_id": "c", "path": "src/a.rs", "line": 4, "side": "RIGHT",
                    "action": action, "exact_head_sha": self.head, "source_thread_id": parent,
                    "expected_body_digest": hashlib.sha256(b"Fix the bound.").hexdigest()}
        decision = {"identity": identity, "observation": {"source": "current_comment", "comment_id": "9"},
                    "status": "confirmed_current_head"}
        self.gate.update(delivery_attempt="not_attempted")
        self.put("delivery-retry-decisions", [decision])
        row = {"path": "src/a.rs", "line": 4, "side": "RIGHT", "body": "Fix the bound."}
        review = {"event": "COMMENT", "body": "- Fix the bound.\n", "comments": [row]}
        self.put("github-review", review)
        self.put("github-review-post-payload", review)
        self.put("post-result", dict(self.get("post-result"), comments=1, review_comment_count=1,
                                     review_body_bytes=len(review["body"]), post_stdout_written=False,
                                     post_stderr_written=False, response={"state": "already_delivered"}))
        self.seal(kind="reconciled_comments")
        return review, decision

    def test_prior_comment_can_confirm_without_a_new_write_but_cannot_cover_a_summary(self):
        _, decision = self.prior_comment()
        self.replay("confirmed")
        self.put("delivery-retry-decisions", [dict(decision, identity=dict(decision["identity"], source_thread_id="99"))])
        self.seal(kind="reconciled_comments")
        self.replay()
        self.put("delivery-retry-decisions", [decision])
        review = dict(self.get("github-review"))
        review["body"] += "\n## Other\n\n- Independent concern\n"
        self.put("github-review", review)
        self.put("github-review-post-payload", review)
        self.put("post-result", dict(self.get("post-result"), review_body_bytes=len(review["body"])))
        self.seal(kind="reconciled_comments")
        self.replay()

    def test_reserved_reply_retry_needs_the_actual_receipt_even_without_a_parent_review(self):
        review, decision = self.prior_comment()
        self.reserve(review)
        self.replay()
        record = dict(decision["identity"], schema="ub-review.reply_delivery_receipt.v1",
                      confirmed_head_sha=self.head, comment_id="9")
        self.put("delivery-reply-receipts", [record])
        self.replay("confirmed")
        for change in ({"review_id": "0007"}, {"comment_id": "10"}, {"source_thread_id": "17"}):
            with self.subTest(change=change):
                self.put("delivery-reply-receipts", [dict(record, **change)])
                self.replay()
        self.put("delivery-reply-receipts", [dict(record, review_id="7")])
        self.replay("confirmed")
        decision["observation"]["comment_id"] = "10"
        self.put("delivery-retry-decisions", [decision])
        self.seal(kind="reconciled_comments")
        self.replay()

    def test_lost_reservation_cannot_turn_retained_writes_into_manual_matches(self):
        _, decision = self.prior_comment()
        self.replay("confirmed")
        receipt = dict(decision["identity"], schema="ub-review.reply_delivery_receipt.v1",
                       confirmed_head_sha=self.head, comment_id="10")
        for name, data in (("delivery-reply-receipts", [receipt]),
                           ("delivery-reply-receipts", [dict(receipt, comment_id="9")]),
                           ("delivery-reply-payload", {"body": "Fix the bound.", "in_reply_to": 8})):
            with self.subTest(name=name, data=data):
                self.put(name, data)
                self.replay()
                self.path(name).unlink()
        self.replay("confirmed")

    def test_only_the_transaction_reorders_planned_deliveries_by_identity(self):
        _, decision = self.prior_comment("inline")
        supplied = [(dict(decision["identity"], claim_id="z"), "456"),
                    (dict(decision["identity"], claim_id="a", line=5), "457")]
        expected = [supplied[1][0], supplied[0][0]]
        tx = {"schema": "ub-review.delivery_transaction.v1", "state": "receipts_persisted",
              "exact_head_sha": self.head, "planned": expected, "cleanup": {"status": "not_attempted"}}
        receipts = [dict(item, schema="ub-review.delivery_receipt.v1", confirmed_head_sha=self.head,
                         comment_id=physical, review_id="7") for item, physical in reversed(supplied)]
        self.put("delivery-receipts", receipts)
        self.put("delivery-reconciliation", {"schema": "ub-review.delivery_reconciliation.v1",
                                             "review_id": "7", "exact_head_sha": self.head,
                                             "planned_count": 2, "observed_count": 2, "receipts": receipts})

        def check():
            reader = subject.CurrentDelivery(subject.Packet(self.root), {},
                                             dict(self.revision, pr_head_commit=self.head), self.gate)
            reader.transaction(supplied, "7")

        self.put("delivery-transaction", tx)
        check()
        self.assertEqual([row["claim_id"] for row, _ in supplied], ["z", "a"])
        self.put("delivery-transaction", dict(tx, planned=list(reversed(expected))))
        with self.assertRaises(subject.DeliveryMismatch):
            check()
        self.put("delivery-transaction", tx)
        supplied[1] = (supplied[1][0], "458")
        with self.assertRaises(subject.DeliveryMismatch):
            check()

    def test_inline_retry_needs_the_completed_transaction_and_the_same_physical_comment(self):
        review, decision = self.prior_comment("inline")
        self.reserve(review)
        identity = decision["identity"]
        tx = {"schema": "ub-review.delivery_transaction.v1", "state": "receipts_persisted",
              "exact_head_sha": self.head, "planned": [identity], "cleanup": {"status": "not_attempted"}}
        receipts = [dict(identity, schema="ub-review.delivery_receipt.v1", confirmed_head_sha=self.head,
                         comment_id="9", review_id="7")]
        self.put("delivery-receipts", receipts)
        self.put("delivery-reconciliation", {"schema": "ub-review.delivery_reconciliation.v1",
                                             "review_id": "7", "exact_head_sha": self.head,
                                             "planned_count": 1, "observed_count": 1, "receipts": receipts})
        self.replay()
        self.put("delivery-transaction", dict(tx, state="submitted"))
        self.replay()
        self.put("delivery-transaction", tx)
        self.replay("confirmed")
        decision["observation"]["comment_id"] = "10"
        self.put("delivery-retry-decisions", [decision])
        self.seal(kind="reconciled_comments")
        self.replay()


class PublicationBoundaries(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def report(self) -> dict:
        return subject.reconcile(self.root)

    @staticmethod
    def codes(report: dict) -> set[str]:
        return {row["code"] for row in report["issues"]}

    @staticmethod
    def observations(report: dict) -> set[str]:
        return {row["code"] for row in report["observations"]}

    def test_artifact_only_boundary_is_coherent(self) -> None:
        base_packet(self.root)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["preparation_state"], "not_needed")
        self.assertEqual(report["delivery_state"], "not_needed")
        self.assertEqual(report["gate_publication_result"], "not_needed")
        self.assertEqual(report["authority"], "shadow-only")

    def test_candidate_head_identity_is_coherent(self) -> None:
        base_packet(self.root, semantics="candidate_head")
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["revision"]["semantics"], "candidate_head")
        self.assertEqual(
            report["revision"]["reviewed_commit"],
            report["revision"]["pr_head_commit"],
        )

    def test_prepared_payload_is_not_confirmed_delivery(self) -> None:
        base_packet(self.root, prepared=True)
        report = self.report()
        self.assertEqual(report["delivery_state"], "prepared")
        self.assertIn("prepared_payload_projected_posted", self.codes(report))
        self.assertIn("post_attempt_not_recorded", self.observations(report))

    def test_exact_pr_head_post_is_confirmed(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["delivery_state"], "confirmed")

    def test_stale_or_wrong_post_head_is_rejected(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity, commit="9" * 40)
        report = self.report()
        self.assertEqual(report["status"], "contradictory")
        self.assertEqual(report["delivery_state"], "failed")
        self.assertIn("post_response_head_mismatch", self.codes(report))

    def test_post_error_cannot_remain_projected_as_posted(self) -> None:
        base_packet(self.root, prepared=True)
        post_error(self.root)
        report = self.report()
        self.assertEqual(report["delivery_state"], "failed")
        self.assertIn("failed_delivery_projected_posted", self.codes(report))

    def test_success_without_response_head_is_unverifiable(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        result = read_json(self.root, "review/post-result.json")
        result["response"].pop("commit_id")
        write_json(self.root, "review/post-result.json", result)
        report = self.report()
        self.assertEqual(report["status"], "contradictory", report["issues"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("unverifiable_delivery_projected_posted", self.codes(report))
        self.assertIn("post_response_head_unavailable", self.observations(report))

    def test_invalid_success_receipt_never_confirms(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        result = read_json(self.root, "review/post-result.json")
        result["http_status"] = 500
        write_json(self.root, "review/post-result.json", result)
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("post_success_http_status_invalid", self.codes(report))

    def test_success_receipt_must_bind_prepared_payload_metadata(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        result = read_json(self.root, "review/post-result.json")
        result["review_body_bytes"] += 1
        result["review_comment_count"] = 1
        write_json(self.root, "review/post-result.json", result)
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("post_success_payload_mismatch", self.codes(report))

    def test_same_length_post_body_substitution_is_rejected(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        payload = read_json(self.root, "review/github-review-post-payload.json")
        payload["body"] = "Tampered review."
        self.assertEqual(len(payload["body"]), len("Material review."))
        write_json(self.root, "review/github-review-post-payload.json", payload)
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("post_payload_mismatch", self.codes(report))

    def test_same_count_comment_substitution_is_rejected(self) -> None:
        comment = {
            "path": "src/lib.rs",
            "line": 7,
            "side": "RIGHT",
            "body": "[tests] Verify parser ownership.",
            "suggestion": None,
        }
        identity = base_packet(self.root, prepared=True, comments=[comment])
        post_result(self.root, identity)
        payload = read_json(self.root, "review/github-review-post-payload.json")
        payload["comments"][0]["path"] = "src/bin.rs"
        write_json(self.root, "review/github-review-post-payload.json", payload)
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("post_payload_mismatch", self.codes(report))

    def test_leading_markdown_link_matches_actual_post_payload(self) -> None:
        comment = {
            "path": "src/lib.rs", "line": 7, "side": "RIGHT",
            "body": "[tests](https://example.com) explains the failure",
            "suggestion": None,
        }
        identity = base_packet(self.root, prepared=True, comments=[comment])
        post_result(self.root, identity)
        payload = read_json(self.root, "review/github-review-post-payload.json")
        payload["comments"][0]["body"] = comment["body"]
        write_json(self.root, "review/github-review-post-payload.json", payload)
        write_transaction(self.root, identity, payload)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["delivery_state"], "confirmed")

    def test_public_comment_bracket_parity_controls(self) -> None:
        cases = [
            ("[tests] finding", "finding"),
            ("[tests] [tests](url) finding", "[tests](url) finding"),
            ("[tests](url) finding", "[tests](url) finding"),
            ("[label [nested]][ref] finding", "[label [nested]][ref] finding"),
            (r"[label \] nested](url) finding", r"[label \] nested](url) finding"),
            ("[" + "é" * 40 + "] finding", "[" + "é" * 40 + "] finding"),
        ]
        for body, expected in cases:
            with self.subTest(body=body):
                self.assertEqual(subject.public_comment_body({"body": body}), expected)

    def test_missing_terminal_transaction_never_confirms(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        (self.root / "review/delivery-transaction.json").unlink()
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("missing_delivery_transaction", self.codes(report))

    def test_nonterminal_transaction_never_confirms(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        transaction = read_json(self.root, "review/delivery-transaction.json")
        transaction["state"] = "submitted"
        write_json(self.root, "review/delivery-transaction.json", transaction)
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("delivery_transaction_not_terminal", self.codes(report))

    def test_transaction_head_mismatch_never_confirms(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        transaction = read_json(self.root, "review/delivery-transaction.json")
        transaction["exact_head_sha"] = "9" * 40
        write_json(self.root, "review/delivery-transaction.json", transaction)
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("delivery_transaction_head_mismatch", self.codes(report))

    def test_transaction_payload_digest_mismatch_never_confirms(self) -> None:
        comment = {
            "path": "src/lib.rs",
            "line": 7,
            "side": "RIGHT",
            "body": "[tests] Verify parser ownership.",
            "suggestion": None,
        }
        identity = base_packet(self.root, prepared=True, comments=[comment])
        post_result(self.root, identity)
        transaction = read_json(self.root, "review/delivery-transaction.json")
        transaction["planned"][0]["expected_body_digest"] = "0" * 64
        write_json(self.root, "review/delivery-transaction.json", transaction)
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("delivery_transaction_payload_mismatch", self.codes(report))

    def test_success_receipt_requires_terminal_log_files(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        (self.root / "review/post-stderr.txt").unlink()
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("post_stderr_missing", self.codes(report))

    def test_success_receipt_requires_commented_response_state(self) -> None:
        identity = base_packet(self.root, prepared=True)
        post_result(self.root, identity)
        result = read_json(self.root, "review/post-result.json")
        result["response"]["state"] = "PENDING"
        write_json(self.root, "review/post-result.json", result)
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("invalid_post_response_state", self.codes(report))

    def test_invalid_error_receipt_is_unverifiable(self) -> None:
        base_packet(self.root, prepared=True)
        post_error(self.root, error_kind="anything", failure_stage="elsewhere")
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("invalid_post_error_classification", self.codes(report))

    def test_malformed_review_is_not_prepared(self) -> None:
        base_packet(self.root, prepared=True)
        write_json(self.root, "review/github-review.json", {"body": 7, "comments": []})
        report = self.report()
        self.assertEqual(report["preparation_state"], "unverifiable")
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("invalid_github_review", self.codes(report))

    def test_malformed_skip_is_not_not_needed(self) -> None:
        base_packet(self.root)
        write_json(self.root, "review/github-review-skip.json", {})
        report = self.report()
        self.assertEqual(report["preparation_state"], "unverifiable")
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("invalid_github_review_skip", self.codes(report))

    def test_skip_post_result_is_accepted_only_when_exact(self) -> None:
        base_packet(self.root)
        skip = read_json(self.root, "review/github-review-skip.json")
        write_json(self.root, "review/post-result.json", skip)
        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["delivery_state"], "not_needed")

    def test_truncated_skip_post_result_is_rejected(self) -> None:
        base_packet(self.root)
        write_json(
            self.root,
            "review/post-result.json",
            {"schema_version": 1, "status": "skipped", "reason": "artifact-only"},
        )
        report = self.report()
        self.assertEqual(report["delivery_state"], "unverifiable")
        self.assertIn("skip_post_result_mismatch", self.codes(report))

    def test_skip_post_error_is_failed_and_contradictory(self) -> None:
        base_packet(self.root)
        post_error(self.root)
        report = self.report()
        self.assertEqual(report["status"], "contradictory")
        self.assertEqual(report["delivery_state"], "failed")
        self.assertIn("post_error_present_for_skip", self.codes(report))

    def test_proof_only_reviewer_value_can_skip_empty_publication(self) -> None:
        base_packet(self.root)
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal["status"] = "needs-reviewer-attention"
        terminal["reviewer_value_present"] = True
        terminal["review_payload_status"] = "skipped_empty_smoke"
        write_json(self.root, "review/terminal_state.json", terminal)
        skip = read_json(self.root, "review/github-review-skip.json")
        skip["terminal_state"] = "needs-reviewer-attention"
        skip["review_payload_status"] = "skipped_empty_smoke"
        write_json(self.root, "review/github-review-skip.json", skip)

        report = self.report()
        self.assertEqual(report["status"], "coherent", report["issues"])
        self.assertEqual(report["preparation_state"], "not_needed")
        self.assertEqual(report["delivery_state"], "not_needed")
        self.assertNotIn("invalid_terminal_state_combination", self.codes(report))

    def test_pass_policy_skip_can_precede_reviewer_value_but_requires_an_excluded_pass(self) -> None:
        base_packet(self.root)
        status = "skipped_pass_policy"
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal.update(status="artifact-only", review_payload_status=status)
        write_json(self.root, "review/terminal_state.json", terminal)
        for action, allowed, excluded in [
            ("opened", [], True), ("synchronize", ["opened"], True),
            ("ready_for_review", ["reopened"], True), ("reopened", [], True),
            ("pull_request_other", ["pull_request_other"], True),
            ("opened", ["opened"], False), ("manual", [], False),
            ("other", [], False), ("opened", "synchronize", False),
            ("opened", [False], False), ("opened", [""], False),
        ]:
            with self.subTest(action=action, allowed=allowed):
                skip = dict(skip_receipt(status), terminal_state="artifact-only", run_pass=action)
                plan = {"run_pass": action, "selectors": {"run_pass": action},
                        "run_policy": {"posting": "review"}, "gate": {"post_review_on": allowed}}
                write_json(self.root, "resolved-plan.json", plan)
                write_json(self.root, "review/metrics.json", dict(skip, posting="review"))
                write_json(self.root, "review/github-review-skip.json", skip)
                report = self.report()
                self.assertEqual(report["status"] == "coherent", excluded, report["issues"])
                self.assertEqual("invalid_pass_policy_skip" in self.codes(report), not excluded)

    def test_skip_cannot_invent_or_change_the_pass_receipts(self) -> None:
        base_packet(self.root)
        status = "skipped_pass_policy"
        skip = skip_receipt(status)
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal["review_payload_status"] = status
        write_json(self.root, "review/terminal_state.json", terminal)
        write_json(self.root, "review/github-review-skip.json", skip)
        self.assertIn("invalid_pass_policy_skip", self.codes(self.report()))
        plan = {"run_pass": "opened", "selectors": {"run_pass": "opened"},
                "run_policy": {"posting": "review"}, "gate": {"post_review_on": []}}
        metrics = dict(skip, posting="review")
        for plan_change, metrics_change in [
            ({"run_pass": "reopened"}, {}), ({"selectors": None}, {}),
            ({"selectors": {"run_pass": "reopened"}}, {}), ({"gate": None}, {}),
            ({"run_policy": None}, {}), ({"run_policy": {"posting": "artifact-only"}}, {}),
            ({}, {"posting": "artifact-only"}), ({}, {"run_pass": "reopened"}),
            ({}, {"model_mode": "auto"}), ({}, {"review_payload_status": "prepared"}),
            ({}, {"terminal_state": "needs-reviewer-attention"}),
        ]:
            with self.subTest(plan=plan_change, metrics=metrics_change):
                write_json(self.root, "resolved-plan.json", plan | plan_change)
                write_json(self.root, "review/metrics.json", metrics | metrics_change)
                self.assertIn("invalid_pass_policy_skip", self.codes(self.report()))
        write_json(self.root, "resolved-plan.json", plan)
        write_json(self.root, "review/metrics.json", metrics)
        self.assertEqual(self.report()["status"], "coherent")
        for change in [{"schema_version": True}, {"terminal_state": []}, {"review_payload_status": {}}]:
            write_json(self.root, "review/github-review-skip.json", skip | change)
            self.assertIn("invalid_github_review_skip", self.codes(self.report()))

    def test_prepared_payload_needs_actual_reviewer_value(self) -> None:
        base_packet(self.root, prepared=True)
        terminal = read_json(self.root, "review/terminal_state.json")
        for state in ("needs-reviewer-attention", "artifact-only", "sufficient", "failed-to-review"):
            terminal.update(status=state, reviewer_value_present=False)
            write_json(self.root, "review/terminal_state.json", terminal)
            self.assertIn("invalid_terminal_state_combination", self.codes(self.report()))

    def test_terminal_payload_must_match_prepared_surface(self) -> None:
        base_packet(self.root, prepared=True)
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal["review_payload_status"] = "skipped_pass_policy"
        write_json(self.root, "review/terminal_state.json", terminal)
        report = self.report()
        self.assertIn("terminal_payload_mismatch", self.codes(report))

    def test_terminal_payload_and_status_must_match_skip(self) -> None:
        base_packet(self.root)
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal["review_payload_status"] = "skipped_pass_policy"
        terminal["status"] = "artifact-only"
        write_json(self.root, "review/terminal_state.json", terminal)
        report = self.report()
        self.assertIn("terminal_payload_mismatch", self.codes(report))
        self.assertIn("terminal_status_mismatch", self.codes(report))

    def test_impossible_terminal_state_combination_fails_closed(self) -> None:
        base_packet(self.root, prepared=True)
        terminal = read_json(self.root, "review/terminal_state.json")
        terminal["status"] = "sufficient"
        write_json(self.root, "review/terminal_state.json", terminal)
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertIn("invalid_terminal_state_combination", self.codes(report))

    def test_forged_revision_digest_is_rejected(self) -> None:
        base_packet(self.root)
        admission = read_json(self.root, "input/revision-admission.json")
        admission["identity_digest"] = "a" * 64
        write_json(self.root, "input/revision-admission.json", admission)
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertIsNone(report["revision"])
        self.assertIn("revision_digest_mismatch", self.codes(report))

    def test_exposed_revision_fields_must_match_canonical(self) -> None:
        base_packet(self.root)
        admission = read_json(self.root, "input/revision-admission.json")
        admission["semantics"] = "candidate_head"
        admission["reviewed_commit_oid"] = "9" * 40
        admission["pr_head_commit"] = "a" * 40
        write_json(self.root, "input/revision-admission.json", admission)
        report = self.report()
        codes = self.codes(report)
        self.assertIn("revision_semantics_mismatch", codes)
        self.assertIn("reviewed_commit_mismatch", codes)
        self.assertIn("pr_head_commit_mismatch", codes)

    def test_non_normalized_canonical_identity_is_rejected(self) -> None:
        base_packet(self.root)
        admission = read_json(self.root, "input/revision-admission.json")
        admission["identity_canonical"] = admission["identity_canonical"].replace("\n", "\r\n")
        write_json(self.root, "input/revision-admission.json", admission)
        report = self.report()
        self.assertIn("invalid_revision_canonical", self.codes(report))

    def test_review_and_post_receipts_are_xor_surfaces(self) -> None:
        identity = base_packet(self.root, prepared=True)
        write_json(self.root, "review/github-review-skip.json", skip_receipt())
        post_result(self.root, identity)
        post_error(self.root)
        report = self.report()
        codes = self.codes(report)
        self.assertIn("prepared_review_xor_violation", codes)
        self.assertIn("post_receipt_xor_violation", codes)
        self.assertEqual(report["preparation_state"], "unverifiable")

    def test_duplicate_json_keys_fail_closed(self) -> None:
        base_packet(self.root)
        (self.root / "review/gate_outcome.json").write_bytes(
            b'{"schema":"ub-review.gate_outcome.v1","schema":"other"}'
        )
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["status"], "unverifiable")
        self.assertIn("invalid_publication_artifact", self.codes(report))

    def test_missing_required_input_is_unverifiable(self) -> None:
        base_packet(self.root)
        (self.root / "input/revision-admission.json").unlink()
        report = self.report()
        self.assertTrue(report["input_unavailable"])
        self.assertEqual(report["status"], "unverifiable")
        self.assertIn("missing_publication_artifact", self.codes(report))

    def test_symlink_input_is_rejected(self) -> None:
        base_packet(self.root)
        target = self.root / "review/github-review-skip.json"
        target.unlink()
        target.symlink_to(self.root / "review/gate_outcome.json")
        completed = subprocess.run(
            [sys.executable, str(HERE / "reconcile-publication-boundaries.py"), str(self.root)],
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(completed.returncode, 2)

    def test_report_is_deterministic_bounded_and_atomic(self) -> None:
        base_packet(self.root)
        first = self.report()
        second = self.report()
        self.assertEqual(subject.canonical(first), subject.canonical(second))
        for source in first["source_artifacts"]:
            data = (self.root / source["path"]).read_bytes()
            self.assertEqual(source["bytes"], len(data))
            self.assertEqual(source["sha256"], hashlib.sha256(data).hexdigest())
        subject.publish_report(self.root, first)
        report_path = self.root / subject.REPORT_PATH
        self.assertEqual(report_path.read_bytes(), subject.canonical(first))
        self.assertLessEqual(len(report_path.read_bytes()), subject.MAX_REPORT_BYTES)
        self.assertFalse(list((self.root / "review").glob(".publication-boundary-*")))

    def test_cli_replaces_stale_report_and_uses_stable_exit_codes(self) -> None:
        base_packet(self.root)
        write_json(self.root, subject.REPORT_PATH, {"schema": subject.SCHEMA, "stale": True})
        completed = subprocess.run(
            [
                sys.executable,
                str(HERE / "reconcile-publication-boundaries.py"),
                str(self.root),
                "--write-report",
            ],
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        report = json.loads(completed.stdout)
        self.assertEqual(report["status"], "coherent")
        self.assertEqual(read_json(self.root, subject.REPORT_PATH), report)


if __name__ == "__main__":
    unittest.main()
