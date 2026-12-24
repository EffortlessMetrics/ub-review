# Prepared output and confirmed publication

[Issue #959](https://github.com/EffortlessMetrics/ub-review/issues/959) uses the
existing #765 transaction and the [frozen #1317 repair](https://github.com/EffortlessMetrics/ub-review/pull/1317).
The recovery controls come from #1370. This port keeps #1394 HTTP classification,
#1433 write reservations, #1494 summary-only binding, #1602 merge delivery and
#1708 canonical PR head validation. #960 owns the separate whole-run result.

## From preparation to a receipt

`ub-review run` writes `review/gate_outcome.json`. It records an immutable
`prepared_delivery` with the initial delivery kind and SHA-256 of the exact
`github-review.json` or `github-review-skip.json` bytes it produces. The
Action's separate `post` command uses that payload and the saved input diff.
It reads the gate next to the review. A standalone post without a gate retains
the receipt-only path.

The gate keeps an independent `code_gate_result`. Post never re-evaluates
the code, alters coverage, invokes a model or selects work during finalization.
The compatibility projection `gate_result` is `not_proven` for failed or
unproven publication. It otherwise reports the frozen code projection. The
Action publishes these fields after post, including a tolerated failure.
`gate-check` still enforces the legacy `conclusion`.

| Observed evidence | publication_result | delivery_result | delivery_attempt |
| --- | --- | --- | --- |
| Prepared review | not_proven | prepared | not_attempted |
| Nothing public required | not_needed | not_needed | not_attempted |
| Material value withheld | failed | failed | not_attempted |
| Missing token or failed admission | failed | failed | blocked |
| Submission failed or response lost | failed | failed | attempted |
| Confirmed grouped review or direct reply | posted | confirmed | attempted |
| All planned comments reconciled on the current head | posted | confirmed | not_attempted |
| Interrupted retry with a reserved write | not_proven | unknown | unknown |
| Incomplete successful response | not_proven | unknown | attempted |
| Receipt could not be persisted | failed | failed | unknown |

A failed client operation can have a remote effect. For example,
`remote_outcome_unknown` records a transport loss after reservation.
`previous_attempt_unresolved` tells the operator to reconcile the prior
attempt. Keep `delivery-attempt.json`. Neither deleting a reservation nor
using a fresh output directory is a safe automatic retry strategy.

## What confirms a delivery

1. Freeze the independent gate source and the actual review digest. Invalidate
   prior confirmation before the attempt. Compare the frozen run intent with
   the current bytes. A prepared review requires the same admitted revision in
   the gate, canonical revision admission and claim graph. This applies to a
   review with no inline comments as well.
2. Post only to the admitted PR head. A candidate review names this head as its
   reviewed commit. A merge-result review keeps its own reviewed merge identity.
   The existing merge checks verify the live PR head, commit trees, parents and
   applicable anchor blobs. The private delivery projection and
   `delivery-revision-binding.json` keep the two identities distinct.
3. For grouped reviews require a successful HTTP status, the same positive
   review ID at creation and submission, and `COMMENTED` or `commented`.
   A missing response commit needs native head confirmation. An explicit
   response commit must match independently. Planned, confirmed, prepared and
   receipted comment counts must agree, including zero for summary-only reviews.
   Replies require exact source threads. A single physical comment ID cannot
   satisfy multiple planned comments.
4. Reuse requires current remote reconciliation. A retained receipt must name
   the same physical comment. A reserved retry must match the API, repository,
   PR, head and payload digest. A reserved inline submission also needs the
   completed transaction. A reply observed without an earlier local attempt
   keeps the existing exact live-comment path.
5. Persist the current `post-result.json` or `post-error.json`. Keep the
   other file for diagnosis. `post-current.json` starts with a null receipt
   and then binds the current filename and raw SHA-256 to the revision, initial
   intent, PR head, repository and PR. Each file is staged and renamed
   separately. A missing or partial record cannot confirm delivery. The gate
   also stores the SHA-256 of the compact receipt JSON and the raw review hash.
   Repeating finalization of the same frozen inputs produces identical bytes.

## Reproduction and limits

```sh
cargo test --locked --bin ub-review -- post_command::publication_tests github_delivery::tests gate_truth::tests
cargo test --locked --test cli -- run_and_post_keep_current_publication_separate_from_code action_exposes_publication
```

The CLI test creates two local commits. A loopback provider returns an
authored finding. The real command prepares a review, records strict and
tolerated missing-token failures, submits to a loopback GitHub responder
and retains a previous success across a subsequent blocked attempt. The
tests also cover a lost accepted response, cleanup failure, interrupted
persistence, malformed IDs and a changed subject. These controls establish
local application behavior. They cannot authenticate an external transport,
authorize a write, or qualify an installed build or protected gate.

The packet assumes one writer. The gate, review, skip and revision reads at
the finalization boundary are capped at 1 MiB each. Concurrent replacement,
including changes reverted between reads, and power-loss durability across a
set of files are outside the contract. An older gate without the independent
code result cannot start a gated post. Rollback must keep prepared output
unconfirmed.
