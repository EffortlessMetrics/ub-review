# Task projection reconciliation

Run `scripts/reconcile-task-projections.py` to check whether the queue,
portfolio, physical executions, receipts, Required consumers and delivery
describe one admitted revision. The comparison is read-only by default.
It has no scheduling, gate, posting or merge authority.

## Run

From the repository root, using Python 3.10 or later:

```sh
python scripts/test-task-projections.py -v
python scripts/verify-bun-review-artifacts.py target/ub-review
python scripts/reconcile-task-projections.py target/ub-review --write-report
```

The ordinary verifier remains required. The comparison reuses its revision,
TaskLedger replay, proof command, Cargo test, gate result and transaction
checks. It also invokes the repository's publication comparison on the same
source files. Use the scripts from the same revision together. Recompute in
an unprivileged environment on a completed, immutable packet with no other
writer. No network or provider is needed.

On Unix, this test runs the CLI on a small Rust project, observes the same
test pass on the head and fail on base+tests, recomputes the report twice,
and checks that a false delivery claim is rejected.

```sh
cargo test --locked --test cli cli_reconciles_real_proof_and_rejects_changed_delivery -- --exact
```

For standalone worker output, select the different receipt layout explicitly:

```sh
python scripts/reconcile-task-projections.py target/worker-proof --kind worker
```

The standalone worker does not publish `input/revision-admission.json`. Worker
reconciliation therefore derives a **shadow comparison binding**, not revision
admission authority, by requiring exact agreement among the revision-stamped
`proof_receipt.json`, the published head `resource_lease.json`, and the
replay-verified TaskLedger event/snapshot pair. The receipt head must equal the
binding's reviewed commit and the lease consumer must equal the proof ID. This
is enough to detect disagreement inside one worker packet; it does not prove the
producer or elevate worker output into merge authority.

An unresolved typed worker proof is coherent only in its exact production
shape: the nightly preflight is a separately receipted ledger task, the head
command is skipped, the aggregate result is `skipped_unresolved`, and the
published head lease is `refused` with zero resources. A skipped head paired
with a granted lease, or an unresolved result paired with an executed head, is
a contradiction. The preflight may fail during setup or be cancelled: its
skipped receipt must join the matching released `SetupFailed` or `Cancelled`
task. A missing preflight task or a claimed execution without that ledger state
is contradictory; unavailable setup is not invented physical execution. This
preflight ownership check applies to every worker result, including passed heads.

For the retained #961 incidents, use `--legacy` with a case directory under
`fixtures/authority-incidents`. Legacy packets do not gain current-revision
or execution authority from this verifier. The regression suite consumes the
manifest's original bytes, digests, sizes and expected violation codes without
adding incident-specific branches to production logic.

## Result

The command prints deterministic JSON. `--write-report` also replaces
`review/task_projection_reconciliation.json` atomically. It invalidates an old
report before starting; an input or publication failure cannot leave an old
successful report looking current. The default invocation writes nothing.

| Exit | Meaning |
| --- | --- |
| `0` | The available compared projections are coherent with the replay-verified ledger. |
| `1` | A contradiction was found, or current ledger/revision verification is unavailable. |
| `2` | Input, output, decoding, shape or resource limits prevented completion. |

**Read the result in two steps.** First check the comparison's `status`,
`input_unavailable` and issue list. A coherent packet can describe a failed
check or missing proof. Then inspect `reported_outcome` and the original
gate artifact. For example, disabled review lanes can yield
`gate_result=not_proven` in a coherent packet. An unresolved comparison
requires investigation regardless of any reported verdict.

The report keeps the legacy enforcement conclusion separate from the
typed evidence result. It records their disagreement as an observation
on current packets. A typed pass missing Required proof or a planner gap
without a matching explanation is a contradiction. The existing Rust gate
still owns enforcement. Independent required checks stay in place.
The contained CI comparison remains non-blocking. Rerun it on the retained
bytes instead of trusting a saved report. Hashes identify the bytes read
and confer no producer or current-queue authority.

A missing report or a timed-out checker is unavailable evidence, not coherence.
Malformed or unreadable input sets `input_unavailable` and returns exit 2, even
when the report retains useful diagnostics from other readable projections.
`observations_truncated` is separate from `issues_truncated`; many non-blocking
observations do not turn coherent accounting into a contradiction.
Nested collections and objects are validated before iteration. A malformed
route lease list, task consumer/reservation list, queue lease, Required-proof
map, runtime map, calibration count map, or metrics run map cannot suppress
independent diagnostics or leave a stale coherent report in place.
Review, worker and queue lease quantities are checked against their Rust
unsigned domains (32-bit CPU, 64-bit memory, disk and timeout) before reservation
comparison. Missing, negative, fractional, boolean or out-of-range quantities
are unavailable input and retain the exit-2 JSON report.
Command durations and their sum use the Rust 128-bit unsigned domain. Every
duration is validated even when metrics are absent; malformed values and sum
overflow remain unavailable instead of being silently omitted from accounting.

## Current review inputs

The reader requires a clean admission and a valid, replayed TaskLedger.
It compares the following sources using their original bytes and exact
task, request, receipt and revision identities.

| Source | What the comparison establishes |
| --- | --- |
| `plan.json`, `work_queue_plan.json`, `work_events_plan.ndjson` and `proof_tasks.ndjson` | Selected sensors, immutable queue rows, request links and reservation inputs |
| `work_queue_terminal.json` and `work_events_terminal.ndjson` | Each planned row has the terminal disposition derived from its receipts. A later impact receipt can add a row. |
| `review/proof_portfolio_plan.json` and `review/proof_portfolio_terminal.json` | Every broker round contributes candidates, decisions and explicit shared evidence. The producing round owns the command's requirement. |
| `review/execution_accounting.json` | A row for every ledger task, with exact status, reason, timing, process start, authority, observation and receipt or explicit nonexecution |
| Proof, request, route and lease JSON and NDJSON | Every command side and sensor belongs to one ledger task. Proof and lease copies in `review/review.json` must agree. Cargo claims need actual case evidence in the retained streams. |
| `review/gate_outcome.json`, terminal state, metrics and publication receipts | Gate coverage, model applicability, Required evidence and recorded delivery match the source records. Read `coverage.publication_boundary` for the recomputed delivery state. |

A configured request and a required planner comparison have different
denominators. A head-only success can meet a configured request. The
planner comparison needs a discriminating pair bound to the same request
and revision. A completed head with an unbuildable test patch cannot
receive credit for the pair. A verified discriminating base failure remains a
failed process in the ledger. The report labels it `discriminating_base_failure`
once both command sides have credit on the same admitted revision.

The compatibility queue, last portfolio and optional investment ledger
remain available for observations. Their symbolic labels, planner states
and narrower inventories cannot supply the terminal facts. Use
`--legacy` to recover the old contradiction diagnostics on historical
incidents. Those inputs cannot qualify a current run.

Current review packets require the receipt-route artifact. Every proof receipt
must have exactly one route, and its lease IDs must name every owned lease once,
including refused leases. Lease ID order has no authority. Rebuilding routes
from receipts and leases catches inconsistent request IDs, status, consumer
or evidence links even when both route copies agree with each other.
Standalone worker and legacy packets may omit this artifact. The checker
compares any published route inventory.

## Compared surfaces and limits

The checker validates receipt ownership, proof side identity, terminal state,
resource release, lease quantities, queue and portfolio inventories, Required
proof counts and links, execution accounting, receipt routes and scheduler
metrics. It compares each source request's consumers, authority, timeout and
disposition with its replayed proposal and derives terminal status from the
linked receipts. It distinguishes setup failure from process cancellation and
worker preflight from the requested proof.

A current packet requires both ledger files for replay. An empty run can omit
both by design. The comparison then reports unavailable evidence, even if it
sees no work. Absence alone cannot establish that nothing ran.

Some current fields have narrower meanings than their names suggest:

- `calibration.v0.counts.proof_requests_executed` counts proof receipts, including
  skipped receipts. It is not the number of physical commands or source requests.
- A sensor's configured timeout applies to each command. The ledger ceiling
  covers up to six subprocesses for tokmd, two for RIPR and one for other
  sensors. Unselected sensors have zero queue deadlines.
- Command receipt duration and TaskLedger process span have different timing
  boundaries. Differences are observations, not invented clock equality.
- Similar commands are candidate groups with `equivalence: unproven`. No tasks
  are merged and no avoided execution or financial savings is claimed.
- The standalone worker does not publish a separate preflight lease. Scheduler
  and cost v1 do not expose complete task counts or whole-workflow cost. Coverage
  records those limits instead of filling them with zero.

Inputs are limited to 4 MiB per file, 32 MiB total, 256 files and 16,384 rows per
array. Reads may consume one extra probe byte to establish an exceeded limit;
rejected bytes still consume the aggregate read budget. Issues and observations
are bounded; the serialized report has a 512 KiB hard limit. The reader rejects duplicate JSON keys, non-finite numbers, unsafe
relative paths and symlink components. The report omits raw commands, prompts,
subprocess logs and free-form diagnostic reasons. These reader/report limits do
**not** bound production subprocess output or the complete gate packet; #1269
still owns that work.

## Exercise a candidate and a merge offline (#962)

Use a clean, trusted workspace with the locked dependencies already cached,
Git, Python 3.10 or later, Cargo and rustfmt. Use a new output directory.
The profile's ordinary host limits apply on Cargo's build volume. The
temporary subject runs fast rustfmt and late Cargo check. Other tools,
including optional tokmd, remain in its inventory as disabled. The child
processes isolate synthetic commits from user and system Git settings.
The workspace keeps its own tool selection.

```sh
cargo xtask authority-integration --out target/authority-pair
```

This runs the workspace CLI twice on a temporary Rust project. A test of
three items at 17 cents each passes with 51 on the fix and fails with 20 on
the baseline plus the test. The second run reviews a two-parent merge that
includes a separate change to the base. The PR head stays the same.
The command checks the Git trees and parents, compares the two offline
replays byte for byte and exercises the Action's shadow output command.
A wrong PR head must produce no output tokens.

Open `authority_integration_receipt.json`. Each run lists its identity,
task dispositions, receipt references, releases, proof leases, sensor and
worker counts, compatibility differences, delivery and outcome. A task with
a recorded start can cover multiple subprocesses. The packet records
fast formatting, late compilation, an actual repair, Impact proofs, an
unsupported command and a deliberate timeout. Expect **NOT_PROVEN**.
The legacy gate still decides enforcement. Model review is disabled.
The artifact-only run binds its skip receipt and makes no post.

The receipt also lists the negative controls and the expected findings from
#915, #916 and #921. Keep both packet directories, `subject.bundle`,
`settings.toml`, `invocation.json` and `source.json` with it. The invocation
records the CLI digest. The source record distinguishes a clean checkout
from a development run with local edits. The bundle contains only the
generated Rust project's commits.

Cargo can reuse an older executable from a different checkout when they
share a build directory. The command isolates both Cargo output directories
by checkout and revision. Repeated runs on that source reuse the same
build. The source record is written after checking the selected executable
against the actual Cargo build, the invocation against the receipt and the
five verifier files and incident manifest against the workspace. Keep the
matching build key in both source and invocation. A dirty checkout or an
index that hides worktree changes cannot qualify a clean revision. During
coverage runs the instrumented CLI sends its raw profiles to the collector
so the subject still has to pass the ordinary clean-checkout test.

To replay without building or executing either subject, use the same
verifier revision and the four expected commit IDs from the original Git
invocation. Supply `A` and `B` as the original and updated bases, `H` as
the candidate and `S` as the reviewed merge. Keep the frozen directories
unchanged.

```sh
pair=target/authority-pair
python3 -I -B scripts/test-task-projections.py \
  --authority-integration "$pair" --candidate-base "$A" --merge-base "$B" \
  --pr-head "$H" --merge-result "$S" > target/authority-replay.json
cmp "$pair/authority_integration_receipt.json" target/authority-replay.json
```

Only private copies receive the altered evidence. The reader requires the
latest completed attempt to agree with the recorded plan. The fill ledger
uses a pair of fields, kind and check ID, so a planner skip and a sensor
with the same name remain distinct. Its optional scope excludes a Required
sensor only when the queue and the replayed consumers agree.

This command supplies local shadow evidence. A hosted upload, a real model
review, confirmed delivery, and a protected queue decision each require
their own current observations. The reduced tool inventory belongs only
to the generated example.

## What remains before #957 closes

Retain the exact source, configuration, report, verified packet, independent
inspection and mutation controls together. A coherent local CLI packet
qualifies only its exercised scope. Hosted integration, independently
verified delivery, the #958–#962 authority migration and any live scheduler
or queue cutover have separate acceptance requirements.

The Python implementation is an explicitly temporary extension of the existing
artifact-verifier boundary. Issue #1292 owns moving the projection reader,
reducer joins, bounded report contract, and parity corpus into Rust before the
current policy review date. Its exit condition includes a retained-packet
parity window and deletion of `scripts/reconcile-task-projections.py` and
`scripts/test-task-projections.py`; policy expiry is not an implicit migration.

## Check an integration group (#1465)

A group has an exact event base `B` and integration commit `G`. Its reviewed
commit, head and merge fields all identify `G`. There is no PR delivery
head. A successful candidate packet for the same Git objects still belongs
to the candidate. Take the two commits from the native event.

For a retained model-off, artifact-only run, check both readers offline.

```sh
python3 -I -B scripts/verify-bun-review-artifacts.py \
  --expected-repo-kind ub-review --expected-review-profile ub-review-self \
  --expected-merge-group "$B" "$G" --require-finalized-outcome "$packet"
python3 -I -B scripts/reconcile-task-projections.py \
  --require-finalized-outcome --action-outputs --expected-merge-group \
  --expected-base "$B" --expected-reviewed "$G" \
  --expected-posting artifact-only --post-outcome skipped \
  --expected-model-mode off -- "$packet"
```

The Action selects the group from its input before reading the packet.
An absent PR head alone does not select a group. Either source mismatch
withholds the verified output. A matching receipt can still describe a
failed or incomplete run. Read `shadow-ci-evidence-result` separately.
The shadow check never supplies queue membership, current run selection,
independent baseline proof, PR publication or landing authority.
