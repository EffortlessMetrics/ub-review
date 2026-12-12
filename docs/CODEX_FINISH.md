# Codex lane goal

This is the historical Bun v0 lane brief. Its provider choices, implementation
sequence, and non-goals describe that lane; they do not override current repo
configuration, source, or the broader product contract.
[Issue #945](https://github.com/EffortlessMetrics/ub-review/issues/945) selects
current work, and [Product state](PRODUCT_STATE.md) defines earned capability
and authority boundaries.

`ub-review` is the Bun UB review gate: one CI pass builds shared evidence,
many cheap model investigations reason over it, and the runner compiles one
grounded Pull Request Review. Do not build a generic review bot, Droid clone,
or agent harness. Build the evidence router and review compiler that makes
reviewers sharper per CI minute.

The end state is:

```text
GitHub runner
  -> checkout once
  -> diff once
  -> run fast sensors once
  -> build shared_context.md with receipts and bounded UB ledger context
  -> fan out MiniMax M3 lanes
  -> validate RIGHT-side inline candidates
  -> dedupe and refute
  -> post one grouped Pull Request Review
  -> upload the full artifact packet
```

Inline comments are capped, lane-prefixed, actionable, and evidence-backed.
The summary gives decision, confirmed findings, summary-only findings, failed
objections, residual risk, parked follow-ups, and missing evidence. No
LGTM/rubber-stamp language is allowed. Absence of sensor or model evidence is
never treated as safety.

## Technical direction

- Rust 2024 / Rust 1.95.
- Boring explicit code; no clever async unless it earns the complexity.
- `review-byok` is the default hot path; `intelligent-ci` is the required-gate product mode.
- MiniMax M3 is the primary v0 provider.
- GLM is skipped for v0; wire it only so it can be enabled after approval.
- OpenCode Go / DeepSeek Flash may become direct provider candidate/refuter
  lanes after MiniMax works live.
- Codex/OpenCode/Pi-style agent harnesses are optional leased workers for
  investigation or patching, never the default hot-path orchestrator.
- Skip `cockpitctl` until a separate receipt director is actually needed.

Keep sensors advisory:

- `tokmd` produces deterministic PR packets and LLM-ready context.
- `ripr` reports Rust changed-behavior test-oracle weakness.
- `unsafe-review` reports unsafe/native reviewability.
- `ast-grep` reports cheap structural route hits.

## Sensor issue rule

If `ub-review` exposes a real gap in a sensor, file it upstream instead of
papering over it locally (canonical contract + routing table: `docs/specs/UB-REVIEW-SPEC-0016-sensor-upstream-boundary.md`):

| Sensor issue | File in |
|---|---|
| `ripr` bug or weak command/output contract | `ripr-swarm` |
| `unsafe-review` bug or weak ReviewCard/witness/comment-plan contract | `unsafe-review-swarm` |
| `tokmd` bug or weak packet/manifest/context contract | `tokmd-swarm` |

The issue should include minimal repro, command run, expected behavior, actual
behavior, artifact excerpt, impact on the Bun UB review lane, and proposed
acceptance criteria. Work around locally only when needed to keep `ub-review`
usable, and link the workaround to the upstream issue. Do not fork sensor
behavior silently.

## PR-by-PR workflow

Work in small green PRs. Each PR should move one layer toward the gate:

```text
baseline
MiniMax provider
provider fixtures
secure HTTP/timeouts
post smoke
dedupe
refuter
Bun integration
ledger context
deep mode
release binary
metrics
```

Do not mix layers. Use subagents deliberately for provider adapters, GitHub
posting, diff-line validation, prompt/schema work, tests, docs,
security/secret hygiene, and cleanup. Subagents may inspect and propose; the
main thread owns architecture, staging, and integration.

Clean up as you go. Remove throwaway worktrees, stale branches, temp dirs,
scratch packets, failed experiment files, and unnecessary Cargo target/cache
growth. Keep reproducible artifacts, tests, fixtures, and receipts.

Before finishing any PR, run:

```bash
bash scripts/check-pr.sh
```

This checks formatting, builds, tests, Clippy, documentation and policy against
the checked-in `Cargo.lock`. A missing or stale lockfile stops the run. The
final `cargo audit` report is advisory and tells you if the tool is missing.

Then inspect git status, document what changed, note what remains, and push the
next smallest PR.

## Likely next polish

- If cargo installs are too slow on GitHub runners, replace
  `scripts/install-gh-runner-tools.sh` with release binary downloads for
  `tokmd`, `cargo-allow`, `ripr`, `unsafe-review`, `ast-grep`, and
  `actionlint`.
- Keep the core tool set aligned with [RUNNER_IMAGE.md](RUNNER_IMAGE.md);
  missing standard-image tools and stale `tokmd` are image drift, not reasons to
  weaken the Bun profile.
- Consider adding a `--changed-files-from` mode later for PR event payloads, but
  keep git diff as the default because it is reproducible locally.
- Improve model provider adapters once MiniMax and OpenCode Go response
  envelopes are proven in live Bun runs. GLM is skipped for v0.

## Non-goals

- No issue-comment spam or one-comment-per-lane posting.
- No synthetic verdicts from missing evidence.
- No blocking policy gate.
- No cockpitctl layer yet.
- No heavy witnesses by default.
