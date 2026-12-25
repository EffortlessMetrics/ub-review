# Artifact packet

`ub-review` retains the evidence and intermediate results behind a run. Files vary with
selected sensors, model modes, proof, and posting; the inventory below is the existing
packet surface, not a promise that every path exists in every run.

For a first look, open `target/ub-review/running-summary.md` and
`target/ub-review/review/review.md`. If a public review was prepared, inspect
`review/github-review.json`; otherwise see `review/github-review-skip.json`. Posting
receipts are separate from a prepared payload. The
[review body contract](REVIEW_BODY_CONTRACT.md) explains what belongs on GitHub.

## Preview and choose review lanes

Run `ub-review plan --base HEAD~1 --head HEAD` to list the lanes for a
standard review. Use `--write` to save the plan. The preview runs no model
or sensor. A run can change the roster through its depth, width and provider
options.

Applicable `[[lanes]]` entries replace a builtin with the same ID or append a
new lane. Set `enable_default_lanes = false` under `[review]` to keep only
repository lanes. Both commands apply `--lanes` first and `--except-lanes`
second. Unknown IDs fail before either command writes a plan.

The printed roster, `plan.json` and `resolved-plan.json` show the selected
lanes in execution order. Check `selectors.effective_model_lanes` in
`resolved-plan.json` for the IDs. A run writes one Markdown packet per
selected lane, even with `--model-mode off`. The packet records the inputs
for that role. Check `review/review.json` for actual model activity.

## Check the reviewed revision

`input/revision-admission.json` records the canonical identity and its digest.
The summary and offline verifier check that the recorded review semantics,
reviewed commit and PR head agree with that identity. A merge review records
both the merge commit it analyzed and the PR head used for delivery.
Older candidate-head packets may omit the redundant PR head.

If the summary reports an unavailable gate, keep the original packet together
and check its admission and gate receipt. Recomputing a digest cannot repair
contradictory revision fields.

## Separate CI evidence, review, delivery and run status

Check the [shadow outcome](FINALIZED_OUTCOME.md) with
`scripts/reconcile-task-projections.py --require-finalized-outcome`. It
recomputes the four results and compares the pre-join CI digest with
`review/finalization_sources.json` and `review/finalized_outcome.json`.
A successful verification can report a deterministic failure or missing
evidence. Inspect the individual obligations. The legacy gate remains
responsible for enforcement.

A current run records the normalized mode, optional review preset, effective
review-forward setting, model mode and posting choice under
`resolved-plan.json#/run_policy`. Match its SHA-256 with the latest completed
attempt's `run_started.payload.run_policy_sha256` in `events.ndjson`.
A saved result without these witnesses can only describe history.

## Trace a proof across broker passes

Start with `review/proof_portfolio_terminal.json` for the admitted revision.
Check its two SHA-256 digests against the original bytes of the plan history
and the final proof receipts. A missing terminal file or a different digest
leaves that history unverified.

Each row in `receipts` points to a zero-based index in
`review/proof_receipts.json`. When present, `round` points to the broker pass
that produced the receipt in `review/proof_portfolio_plan.json`. A receipt
can exist without a candidate. A candidate may have several consumers or
refer to another proof through `shared_evidence_ids`. Count the receipt once
and inspect its result and commands before giving it execution credit.
For example, a skipped proof still has a receipt.

The plan history keeps each phase's own candidate list, decisions and
produced receipt IDs. The final planner binds late consumers through
`planner_request_ids`, including when the broker reuses settled work.
A follow-up with candidates is recorded even if no new command runs.
A follow-up with neither candidates nor receipts adds no round.
A later model request cannot replace a prior impact round. `missing_receipt_ids` lists references without a final receipt.
The compatibility portfolio, scheduler and gate keep their existing roles.

## Count physical work once

For a completed `run`, start with `review/execution_accounting.json` and
check the admitted `revision`. The v1 scope is
`sensor_attempts_and_proof_commands_v1`. This shadow report joins the
replayed TaskLedger, all planned sensor statuses and every command in
the terminal portfolio. Standalone worker packets have a separate
lifecycle. This report cannot schedule work, satisfy a Required check
or grant posting or merge authority.

- Count `process_started` entries for physical execution. A sensor task
  can supervise several subprocesses. A proof has one task per command
  side. A red/green pair can account for two processes while the portfolio
  contains one receipt with several consumers.
- Read `state` and `terminal_reason` for the lifecycle decision. A tool
  missing at setup has a status receipt and no process. Declined work
  can have a skipped observation while `receipt_reference` remains null.
  A consumer grouped into another request adds no execution.
- The `observation` preserves the source status, reason, exit code, timeout
  flag and `duration_ms`. The ledger's `process_ms` measures the observed
  process interval separately. These clocks can differ. A proof joins by
  its exact zero-based receipt and command indices, including its side
  and aggregate result.
- `authority` on each entry comes from the ledger's explicit requirement
  and value metadata. Required and gate-critical map to Required. Optional
  claim-directed, advisory and telemetry consumers map to Detective,
  Advisory and Diagnostic respectively. A failed process alone says
  nothing about the gate result.
- Check `source_sha256` against the original artifact bytes. The producer
  binds executed sensor receipts during their current attempts and proof
  bytes at aggregate publication. An absent, contradictory or stale join
  leaves the terminal record unavailable. Preserve ledger diagnostics.
  A new plan, proof publication or ledger write invalidates the old marker.
  The ledger event stream and snapshot must also match the exact bytes
  recorded by the current run, even for another attempt on the same revision.

The legacy calibration field `proof_requests_executed` counts aggregate
receipts, including skips. Its companion `proof_receipts_routed` counts
lane answers. Neither measures physical execution.

Use a single writer per output directory. When a new plan narrows the
sensor selection, the producer checks the previous ledger and receipt
digests before moving obsolete statuses into
`sensors/<id>/previous-status-<sha256>.json`. Only the canonical
`ub-review-sensor-status.json` belongs to the current inventory. Choose a
fresh `--out` for older packets without a matching marker, unclaimed or
modified files, links, or filesystems without hard links.

`review/fill-ledger.json` covers optional investment and planner skips.
Its new `investment_scope` is `optional_investment_v1`. The prior
`catalog_scope` remains a compatibility field. Older packets without
terminal accounting cannot establish a complete count. Use the
[reconciliation work](https://github.com/EffortlessMetrics/ub-review/issues/1311)
to check independent cross-artifact agreement.

## Packet layout

```text
target/ub-review/
  input/
    changed-files.txt
    diff.patch
    diff-context.json
    revision-admission.json

  sensors/
    tokmd/
    cargo-allow/
    ripr/
    unsafe-review/
    ast-grep/
    actionlint/
    */ub-review-sensor-status.json

  lanes/
    ub.md
    source-route.md
    tests.md
    arch.md
    opposition.md
    security.md

  candidates/
    candidate-0000-abc123def456.json
    ...

  observations/
    tests-oracle.ndjson
    source-route.ndjson
    ...

  proof_requests/
    proof-001.json
    ...

  questions/
    tests-oracle/
      red-green.json
      ...
    orchestrator-follow-up/
      follow-up-001.json
      ...

  review/
    shared_context.md
    metrics.json
    review.json
    review.md
    candidates.json
    observations.json
    unique_observations.json
    merged_observations.json
    dropped_observations.json
    orchestrator_plan.json
    final_orchestrator_plan.json
    model_stages.json
    follow_up_results.json
    follow_up_outputs.json
    follow_up_evidence.json
    resolved_candidates.json
    final_compiler_input.json
    witnesses.json
    witness_registry.json
    proof_requests.json
    proof_request_groups.json
    proof_portfolio.json
    proof_portfolio_plan.json
    proof_portfolio_terminal.json
    execution_accounting.json
    finalization_sources.json
    finalized_outcome.json
    proof_receipts.json
    proof_plan.md
    receipt_routes.json
    resource_leases.json
    resource_plan.md
    github-review.json
    github-review-skip.json
    post-result.json
    post-error.json
    github-review-post-payload.json
    post-stdout.json
    post-stderr.txt

  events.ndjson
  candidates.ndjson
  follow_up_questions.ndjson
  follow_up_results.ndjson
  follow_up_outputs.ndjson
  resolved_candidates.ndjson
  model_stages.ndjson
  witnesses.ndjson
  proof_requests.ndjson
  proof_receipts.ndjson
  receipt_routes.ndjson
  resource_leases.ndjson
  running-summary.md
```

Use a separate `--out` directory for each concurrent run. When reusing an
output directory, `run` replaces the generated Markdown packets in `lanes/`
with the current selection, including an empty selection. Non-Markdown files
are left alone. Each packet has a SHA-256 checksum in an HTML comment before
the closing instructions. This detects edits between runs. It does not
authenticate the author.

Use a fresh `--out` directory to keep a prior review, including packets
from versions without checksums. If a packet was edited, lacks a checksum
or is a symlink, the next run stops before replacing the plan.
A symlink at the lane directory also stops the run.

Start with:

```text
target/ub-review/running-summary.md
target/ub-review/lanes/tests.md
target/ub-review/lanes/ub.md
target/ub-review/input/diff.patch
```

`resolved_candidates` reconciles `review/candidates.json` with
`review/follow_up_results.json` and `review/follow_up_outputs.json`. It records
unchanged, unresolved, unavailable, resolved, or conflicting candidate state
after follow-up evidence; it is an audit receipt, not reviewer-facing text.

See [Product state](PRODUCT_STATE.md) for the distinction between prepared review,
confirmed delivery, and CI result authority.
