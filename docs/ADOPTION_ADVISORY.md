# Non-blocking advisory evaluation for a generic Rust repository

**First run: model-off, artifact-only, non-required. Keep existing required CI.**
This recipe is an engineering evaluation of the pinned source, not proof of
production support, release-only installation, complete bounded output, or
sole-gate readiness. [Product state](PRODUCT_STATE.md) owns earned capability;
[Quickstart](QUICKSTART.md) covers identity selection and support diagnostics.

## What you need

Use a disposable repository or evaluation branch, GitHub-hosted Linux execution,
a reviewed full Action commit SHA, and the two files below. No provider secret
is needed. Start with same-repository PRs; this recipe deliberately skips forks
rather than claiming fork coverage. The target's existing CI remains unchanged.

Replace `<UB_REVIEW_FULL_COMMIT_SHA>` with the reviewed 40-character commit.
The checkout and uploader pins below are the exact pins already used by this
repository's protected-base independent baseline, not claims that they are the
latest versions. Audit nested Action dependencies as part of tool selection.

## 1. Evaluation workflow

`.github/workflows/ub-review-evaluation.yml`:

```yaml
name: ub-review advisory evaluation

on:
  pull_request:
    types: [opened, reopened, ready_for_review, synchronize]

permissions: {}

concurrency:
  group: ub-review-evaluation-${{ github.event.pull_request.number }}
  cancel-in-progress: true

jobs:
  evidence:
    if: github.event.pull_request.head.repo.full_name == github.repository
    runs-on: ubuntu-24.04
    timeout-minutes: 20
    permissions:
      contents: read
    steps:
      - name: Checkout exact candidate without persisted credentials
        uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09
        with:
          ref: ${{ github.event.pull_request.head.sha }}
          fetch-depth: 0
          persist-credentials: false
      - name: Evaluate without model or publication credentials
        uses: EffortlessMetrics/ub-review@<UB_REVIEW_FULL_COMMIT_SHA>
        with:
          install-mode: source
          review-mode: advisory
          profile: gh-runner
          model-mode: off
          posting: artifact-only
          allow-heavy: 'false'
          config: policy/ub-review.toml
          root: .
          base: origin/${{ github.base_ref }}
          head: ${{ github.event.pull_request.head.sha }}
          pr-head-sha: ${{ github.event.pull_request.head.sha }}
          out: target/ub-review
      - name: Retain the evaluation packet
        if: always()
        uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a
        with:
          name: ub-review-evaluation-${{ github.event.pull_request.head.sha }}
          path: target/ub-review
          if-no-files-found: error
          retention-days: 7
```

Leave this job out of required-check settings. Non-required does not mean that
an error must be hidden: installation, configuration, or upload failure may
leave a red advisory check and should be investigated. The advisory preset
sets `fail-on-gate: false`; it does not make its evidence complete or correct.

The example source-builds the tool using its selected Action and toolchain.
That is explicit development-source use, not a no-Cargo installation claim.
`allow-heavy: false` leaves heavy witness classes unavailable unless separately
authorized; their absence is not proof that the change is safe. A job timeout
and seven-day retention do not implement process-stream or packet byte limits.
[#1269](https://github.com/EffortlessMetrics/ub-review/issues/1269) owns output
containment. Use disposable runners and inspect size before expanding a pilot.

## 2. Evaluation config

This example assumes the target Rust repository has no
`scripts/verify-bun-review-artifacts.py`. A fresh `gh-runner` starter checks
the reviewed Git tree and skips the verifier when the script is absent.
A tracked link in the path or a non-regular file leaves missing evidence.
Older binaries and explicit tool selections can still try to run a missing
script and record Python exit 2. The example disables this sensor explicitly
for compatibility. If your repository supplies the script, omit the example's
`[tools.artifact-verifier]` table. An explicit `--config` selects one file.
Carry any existing verifier policy into that file because the CLI does not
merge it with `.ub-review.toml`.

Create `policy/ub-review.toml` on the evaluation branch.

```toml
profile = "gh-runner"

[repo]
kind = "rust"
ledger = ""
base = "origin/main"
head = "HEAD"

[review_body]
summary_only_body = "suppress"

[tools.artifact-verifier]
enabled = false
```

The local review executes repository code, including Cargo tests. Use a
trusted, clean checkout with the configuration committed and the development
binary on `PATH`. Run this command from the repository root at an ordinary
non-merge commit. Choose a locally available base ref for your change and a
fresh output directory for each comparison.

```bash
ub-review run --root . --config policy/ub-review.toml \
  --base origin/main --head "$(git rev-parse HEAD)" \
  --profile gh-runner --review-mode advisory --model-mode off \
  --posting artifact-only --no-github-summary --out target/ub-review
```

Open `target/ub-review/review/review.md`. For this example, the verifier
status in `target/ub-review/sensors/artifact-verifier/ub-review-sensor-status.json`
should be `skipped` by configuration. This setting affects only the target's
local sensor. Keep any independent workflow checks of the resulting packet.

Check `target/ub-review/sensors/cargo-test/ub-review-sensor-status.json` if
the review reports failed Cargo evidence. An advisory review can exit zero
even when the sensor failed. Sensors run with a restricted environment. A
rustup proxy on `PATH` can lose access to a toolchain installed under a
custom `RUSTUP_HOME`, even when `cargo test` works in your shell.

If the sensor reports that rustup cannot select a toolchain, run
`rustup which cargo` in the checkout. When it returns the intended Cargo
binary, prefix the review command with
`PATH="$(dirname "$(rustup which cargo)"):$PATH"` and use a fresh output
directory. This puts the selected toolchain binaries first for that run.
Verify the new sensor status and check its stderr for any remaining
dependency or test failures.

The workflow's exact base/head arguments select the reviewed revision. Do not
copy Bun-specific Required obligations or claim the generic profile replaces
your repository's CI. Inspect the effective config and tool-selection receipts;
missing tools remain missing evidence. Choose relevant sensors and explicit
proof obligations only after reviewing the target repository's contract.

## Inspect the first packet

Record the exact Action SHA, candidate SHA, admitted revision identity, run and
attempt, artifact digest, selected tools, terminal sensor/proof receipts, and
missing evidence. Inspect `review/gate_outcome.json`, `review/calibration.json`,
and the public payload or skip receipt; compare available task/publication
shadow reports without treating them as production enforcement authority.

This recipe intentionally posts nothing and performs no model investigation.
It therefore cannot prove review usefulness, provider reliability, or confirmed
GitHub delivery. A missing packet is a failed evidence collection, not an
expected-quiet review. Keep diagnostic failure separate from deterministic code
failure, and retain successful Required evidence separately from review prose.

### When the regression is unproven

Run `ub-review summary --run-dir <packet>` on the retained packet and open
`running-summary.md`. A link such as `review/proof_receipts.json#/1` points to
the second attempt in that array. An attempt can be recorded even when no
receipt satisfies the obligation.

| What the summary reports | What to check next |
| --- | --- |
| Baseline skipped | Separate the test from the fix in the named file. The baseline needs the test alone. |
| Baseline compilation failed | Open the compiler location when available. Make the test compile with the old API before checking the assertion. |
| No head test ran | Check the target and filter against the actual test names. |
| Different test harnesses | Run the same case in the same Cargo test target on both revisions. |
| Different sets of tests passed | Check the feature flags and select the same case in the same test target. A shared control may pass without running the regression. |
| The case passed on the baseline | Add a check that distinguishes the broken behavior from the repair. |

The summary only explains attempts it can trace to the saved run. Keep an
unverified attempt open. After changing the test or the fix, run a fresh review
at the new commit and check the assertion on both sides of the comparison.

## Move to model-on advisory review deliberately

Model-on review is a separate, explicitly reviewed pilot. Its goal is one useful
grouped neutral `COMMENT` review when material findings warrant it, not a lane
roster or a comment on every run. It requires valid provider output and actual
current-head delivery confirmation. Preparing a payload is not posting it.

Do not simply add provider keys or a write token to the candidate-execution job
above. Separate trusted reviewer/publisher execution from untrusted code and
validate artifact identity, schema, size, and provenance at each handoff. A
same-repository guard, masked logs, or passing a secret via `with:` is not that
isolation boundary. `pull_request_target` is not a shortcut for obtaining keys.
The stable coordinator and external proof remain tracked by
[#658](https://github.com/EffortlessMetrics/ub-review/issues/658) and
[#811](https://github.com/EffortlessMetrics/ub-review/issues/811).

For a reviewed model-on pilot, calibrate accepted/invalid/duplicate/missed
findings, proof-changed conclusions, quiet-clean behavior, delivery failures,
latency, provider cost, and artifact size. Keep existing CI and non-required
review posture while collecting that evidence. Merely seeing no complaints or
one acted-on comment does not authorize required-check promotion.

## Pinning, upgrades, and rollback

Published archive history is in [the release runbook](RELEASE_RUNBOOK.md);
archives do exist, but publication alone does not establish current support.
Keep the Action source SHA distinct from the release version and exact archive
digest. Strict release installation requires independently verified positive
and negative asset/runtime tests, with no silent source fallback.

For an upgrade, retain the previous verified immutable pin and compare the
workflow, config, tool, and artifact identities. Re-run the same evaluation
before expansion. If it regresses, restore that prior workflow/config/pin or
remove the non-required evaluation workflow. Do not change existing required CI,
move historical tags, overwrite release assets, or relabel old receipts.

## Related

- [Quickstart and support evidence](QUICKSTART.md).
- [Mode and promotion boundaries](ADOPTION_MODES.md).
- [Runtime profiles](RUNTIME_PROFILES.md) and [tool policy](POLICY_ALLOWLISTS.md).
- [GitHub secure use](https://docs.github.com/en/actions/reference/security/secure-use).
- [GitHub privileged PR workflow guidance](https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target).
