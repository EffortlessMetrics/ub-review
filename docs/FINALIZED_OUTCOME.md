# Verify the shadow outcome

The pure [reducer](../src/finalized_outcome.rs) implements the value contract
from [#958]. It has no I/O, command, provider, scheduler or enforcement path.
The CLI [adapter](../src/finalized_outcome/shadow.rs) writes two files after
a normal admitted run. A colocated [#959] post updates the pair. [#960]
leaves the enforced Action step on `ub-review gate-check`.

## Read one packet

Run the trusted checkout's verifier against the retained directory. Select
the matching profile and repository kind for your packet. The second command
also checks the existing full artifact and posting contract.

```sh
packet=target/ub-review
python3 -I -B scripts/reconcile-task-projections.py --require-finalized-outcome "$packet"
python3 -I -B scripts/verify-bun-review-artifacts.py --expected-repo-kind rust \
  --require-finalized-outcome "$packet"
```

Read the first report's `finalized_outcome` only on a successful, coherent
read with available inputs. Verification can succeed for a verified failure.
Compare the base, reviewed commit and PR head with independently trusted
commits. In a merge review the reviewed commit is the synthetic merge and
the publication target is the original PR head. A historical packet has no
authority over a later run, even on an identical tree.

- `review/finalized_outcome.json` holds the four independent results and
  per-obligation status. A check can pass during a provider outage. A
  failed assertion remains a failure when another check is missing.
- `review/finalization_sources.json` binds the admitted revision, raw input
  hashes, stable gate fields, Required policy, typed facts, pre-join CI
  result, outcome digest and compatibility disagreements. The independent
  reader derives the expected outcome from the underlying records before
  comparing either claim. Moving, editing or losing a required source
  invalidates the join. The hashes prove internal consistency. They do
  not authenticate an untrusted producer or grant merge authority.
- Use `--require-finalized-outcome` for current evidence. The default full
  artifact check retains its enforced legacy behavior. The separate shadow
  reader diagnoses current packets automatically. Full verification can
  still reject a partial sensor selection or an unposted prepared review
  even when the shadow reader can account for that state. A missing
  declaration or missing pair fails the explicit check. Reusing an output
  directory retires the old outcome. A post invalidates it before writing
  the next receipt. A changed run or detached post cannot confirm delivery.

The Action reports `shadow-verified`, `shadow-ci-evidence-result`,
`shadow-ci-inputs-sha256`, `shadow-review-result`,
`shadow-review-availability`, `shadow-delivery-result`, `shadow-run-result`
and `shadow-conclusion-disagrees`. If verification fails, expect
`shadow-verified=false`, an empty digest and `not_proven` for CI and review.
Inspect `compatibility` for the legacy conclusion, combined gate, original
delivery state and their disagreements. Existing required checks still
apply independently.

## Check what the run actually requested

Before execution, `run` applies any review preset and records
`ub-review.run_policy.v1` under `resolved-plan.json#/run_policy`. It includes
`mode`, `model_mode`, `posting`, `review_forward` and `review_mode` (null for
no preset). The latest start event binds the SHA-256 of that object encoded
as compact sorted-key UTF-8 JSON with no trailing newline. The seal compares
the plan to the in-memory invocation. A saved post or summary must still
match the completed attempt. The independent reader checks the resolved
configuration and terminal copies even after their hashes have been refreshed.

A missing declaration fails strict verification with `missing_run_policy`.
An inconsistent start digest, selection or preset produces
`run_policy_mismatch`. For older outcomes lacking both witnesses, the
ordinary projection report can show `historical_replay_only` in
`coverage.finalized_outcome`. That diagnostic cannot produce Action tokens.

The run resolves its pass once. The completed start event, plan, selectors,
review, metrics and any skip receipt must agree on the canonical label.
The terminal event in that same attempt records the payload decision. A
review pass excluded by `gate.post_review_on` must record
`skipped_pass_policy` even if the compatibility gate failed. Manual review
is explicit, catch-all pull requests cannot post, and artifact-only runs
may still prepare a private payload. A preparation mismatch produces
`posting_policy_mismatch`.
A different selector or metrics label produces `run_pass_mismatch`.
Duplicate JSON names, including escaped aliases in nested objects, make
the evidence ambiguous even when a manifest records the edited bytes.

A private artifact can carry useful proof even when an investigation
failed. A quiet artifact or a sufficient result cannot claim reviewer
value. Model-off runs never prepare a public review. The compiler can
withhold a noisy summary while retaining an actionable inline finding.
In that case the body is the empty string and at least one validated
comment remains. The readers check eligible findings in rank order up
to the admitted limit, the right-side diff anchors, the exact comment
text and applicable edits. They count body bytes in UTF-8. The raw
finding count remains available for accounting before filtering.
A local skip copies the skip receipt and leaves delivery unattempted.
Neither a prepared payload nor an edited reason establishes a post.

Each new prepared payload has a UTF-8 body digest in the metrics and a
pinned `review/output_degradation.json` in the run sources. Readers check
the planned head, byte budget, output mode, topic counts and final size.
For full bodies they reproduce the retained topic IDs in order. For shortened
bodies they check that the original crossed a limit, replay the dropped
topic counts and match each retained line to its original occurrence ID.
Policy suppression can leave only inline comments even below both limits.
Both readers count bare blank context inside a Git hunk and ignore the
terminal newline when locating those comments. Older v1
prepared packets still require the compiler receipt and consume the same
read budget. Their original manifests lack that file's hash and their
metrics lack the body digest. Replaying one cannot certify its provenance
or authorize a new merge group.

The shadow Action compares its own mode, preset, model, posting, pass and
execution inputs. For `auto` the reader derives the pass from the GitHub
event. It checks `objects_only` for trusted diff admission and `executed`
for a checkout run. Missing or mismatched pins withhold verified outputs.
The legacy `review-direct` alias selects `review-byok`. With a preset, the
effective selection must match the documented advisory, gate or strict
mapping. An explicit model-off run can complete with review disabled.
An unavailable required reviewer leaves the run result `evidence_unavailable`
even when CI passed. Advisory unavailability stays visible in
`review_availability`. None of these review choices changes the frozen
deterministic digest for the same obligations and receipts.

This checks agreement within a packet and against supplied caller inputs.
A party able to rewrite the entire packet can also replace the start event.
Use a trusted producer and independent current pins for any qualification.
An offline replay alone grants no authority over a new run.

## Coverage and limits

The run records `review/execution_checkout.json` after validating the
executed commit. Hidden index flags, untracked files and dirty submodules
make admission unverified. Tracked drift during a clean run withholds the
outcome. A subsequent post cannot create a missing observation. These
boundary checks do not establish isolation from transient edits or ignored
inputs. Dry runs can only report unproven CI.

The adapter derives the Required sensor inventory before selector filtering
and matches repository proof policies against the admitted diff. It joins
the terminal ledger and execution accounting to physical receipts. Supported
Cargo tests require completed harness cases. Cargo builds require a
completion record and withhold credit for explicit no-target warnings.
A source error needs its own primary span. An unrelated warning preceding
a failed build script is insufficient. A failed test command without
such evidence, a timeout, an unsupported command or a skipped Required task
can leave an obligation unavailable. Threshold gates need a valid count.
An incomplete count can prove a breach only when it already exceeds the
limit. No model verdict adds a Required consumer.

For review-forward policy, `review/reporter_resolution.json` records the
invocation's selected turn, an unusable result or absence. The reader checks
the selected turn against the reporter thread, including the typed fields,
matching response summary and reviewed commit. Partial
coverage preserves findings with `review_availability=partial`. Required
review gaps prevent run success even if delivery is confirmed.

Review describes current compatibility evidence. Clean requires usable
coverage of the planned primary lanes. Planner, refuter and follow-up work
cannot stand in for those lanes. Availability distinguishes model-off from
an unavailable provider or exhausted budget. These records alone cannot
establish live provider quality or reviewer usefulness. A no-payload
artifact-only run with unknown legacy delivery needs no post. For a prepared
payload use the current receipt and its transaction to establish confirmation.
A later explicit post after artifact-only preparation is recorded separately.
Only the current transaction can establish that delivery. It grants no
authority over the code result or another revision.

The adapter reads regular sources under a bounded inventory of 256 files,
4 MiB per decoded record and 32 MiB combined. The raw patch and its escaped
copy in the diff context are hashed as streams within the same total. A
larger or malformed packet may have
no verified shadow result. Keep its original evidence and inspect the
diagnostic. The compatibility path still runs.

## Producer boundary

Supply the admitted canonical revision from the existing revision reader,
the repository policy's complete list of applicable Required consumers and
the terminal facts separately. The adapter must check original receipt bytes,
attest which verdict a tool produced and resolve their exact consumers.
Parsing an asserted digest does not authenticate those bytes. A raw process
exit, an advisory finding or a model request cannot establish a deterministic
violation.

- `ub-review.required_policy.v1` contains the policy SHA-256 and obligations.
  Each obligation has a unique ID and an expected executor. Skipped or
  unstarted Required work still belongs in this inventory.
- `ub-review.terminal_facts.v1` contains the admitted revision, evidence by
  obligation ID, review, delivery and run health. Evidence is either an
  explicit gap or a terminal verdict with the receipt hash, revision, policy
  digest and executor. A missing row stays visible. Duplicate or unregistered
  rows, malformed inputs and unknown versions are errors.
- `ub-review.finalized_outcome.v1` records the four results, admitted revision,
  deterministic input hash, ordered obligation results and review availability.
  Verification recomputes the full record from the independently supplied
  inputs. Missing or rejected inputs cannot produce a successful verified record.

## Precedence

Freeze the deterministic inputs in key order before consuming any reviewer,
provider, publication or run health data. The digest covers the revision,
policy identity, applicable obligation IDs and executors, and terminal
evidence sorted by ID. Its domain is
`ub-review.ci-evidence-inputs.digest.v1` followed by one zero byte. The
[reference test](../src/finalized_outcome/evidence.rs) pins the v1 digest.

| Plane | Rule |
| --- | --- |
| CI evidence | A current deterministic violation wins even if a different obligation is unavailable. A nonempty inventory with every obligation satisfied passes. All other complete reductions report `not_proven`. |
| Review | Keep the evaluated judgment. A disabled reviewer and a provider outage both lack a review judgment. Availability distinguishes them. Limited or missing required review affects run completion only. |
| Delivery | Prepared remains prepared. Confirmation needs a validated post transaction for the exact admitted revision and PR head. In merge mode the PR head and reviewed commit are distinct. |
| Run | From highest priority to lowest, report internal failure, deterministic code failure, delivery failure, evidence unavailable, or success. Pending delivery, runner or analyzer inability and incomplete required review all prevent success. |

A disabled model is a valid complete configuration. A successful deterministic
run with no review can therefore have `review_result=not_proven` and
`ci_evidence_result=pass`. An advisory provider outage stays visible in
review availability. A prepared payload cannot yield a successful finalized
run while confirmation is pending. The single run label never rewrites the
other results.

## Local proof

```sh
cargo test --locked --bin ub-review finalized_outcome::
cargo test --locked --test cli finalized_outcome::
cargo test --locked --test public_metadata_contract
```

The suite covers all 48 review, CI and delivery combinations, model-off,
provider loss, receipt ordering, missing or mixed-revision inputs and forged
output. The CLI tests replay the missing Required proofs seen in #915, #916
and #921 on new admitted commits. Frozen incident packets remain historical.
[#1277] owns the separate live authority guard.

[#958]: https://github.com/EffortlessMetrics/ub-review/issues/958
[#959]: https://github.com/EffortlessMetrics/ub-review/issues/959
[#960]: https://github.com/EffortlessMetrics/ub-review/issues/960
[#1277]: https://github.com/EffortlessMetrics/ub-review/issues/1277
