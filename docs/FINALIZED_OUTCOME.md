# Finalized outcome reducer

The pure [reducer](../src/finalized_outcome.rs) implements the value contract
from [#958]. It has no I/O, command, provider, scheduler or enforcement path.
The CLI and Action still use their existing compatibility fields. Use this
contract only with an independently admitted integrated run. A standalone
source review owns no CI decision.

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
```

The suite covers all 48 review, CI and delivery combinations, model-off,
provider loss, receipt ordering, missing or mixed-revision inputs and forged
output. No production artifact is written. [#959] owns the post transaction
adapter. [#960] owns evidence assembly, shadow output and independent packet
verification. [#1277] owns the live non-interference guard.

[#958]: https://github.com/EffortlessMetrics/ub-review/issues/958
[#959]: https://github.com/EffortlessMetrics/ub-review/issues/959
[#960]: https://github.com/EffortlessMetrics/ub-review/issues/960
[#1277]: https://github.com/EffortlessMetrics/ub-review/issues/1277
