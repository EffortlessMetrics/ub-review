# Native TaskLedger projection shadow candidate

This review candidate for #1292 leaves the Python reconciler, workflow and gate unchanged. It does not establish new authority, remove the Python comparison, or enable a command in the default build. The opt-in command names are for local review only; do not publish or depend on them.

Run the self-contained controls without a developer-specific checkout:

```sh
cargo test --locked --bin ub-review --features local-task-projection-proof task_projection_shadow_probe
cargo clippy --locked --bin ub-review --features local-task-projection-proof --tests -- -D warnings
```

Tests requiring independently prepared packets are explicit ignored tests. When the corresponding named corpus is available, run the specific test with the appropriate environment variable and `-- --ignored`. They do not substitute generated fixture results for archive evidence. The release-qualification record remains on [#1292](https://github.com/EffortlessMetrics/ub-review/issues/1292).

## Transition boundary

- Only typed, revision-bound, bounded packet inputs feed the current producer. The local candidate rejects unsupported combinations instead of minting missing evidence.
- A parity result compares separately captured canonical bytes and producer exit codes. Even exact agreement on a contradiction is shadow evidence, not a gate pass. The local comparator labels matching reports with unavailable inputs separately. A missing, abbreviated or invalid candidate is unavailable, not a match. Caller-supplied captures do not prove fresh process execution.
- A future transition should keep the incumbent Python write independent and reuse the source-built candidate from that same workflow attempt, with separate non-blocking comparison and output. Avoid a second build or a second Python invocation.
- Native Windows, the exact hosted workflow attempt and policy disposition remain separate evidence requirements. Do not interpret an expired exception as proof of a migration.

The opt-in attempt observer requires runner-supplied expectation metadata stored separately from the two capture files. It checks run ID and attempt number, checkout and admitted revision, live bounded packet input digest, producer identities, and exact output lengths and digests. The observer labels this an internally consistent handoff, not attestation that those executions happened. The runner must obtain each record from the actual process in the same attempt. A missing or unverified handoff must not suppress or repeat the Python writer.

For a separate, explicitly nominated Linux trial, a local source action can accept a fresh private `source-task-projection-shadow-handoff` directory directly under `RUNNER_TEMP`. The optional mode checks that the action is the checked-out workspace at the runner's expected commit, then enables the one fixed feature in a single locked build from the commit's Git archive, not working-tree bytes. The trial runs Cargo in that archive directory, not the checkout, so checkout-local Cargo configuration does not select its build. This does not attest a hermetic toolchain or environment. After a successful install it writes an attempt-bound `source-build.json` receipt containing the fresh directory identity and actual executable path and digest. The caller must allocate a new directory per invocation and never consume an older marker. This receipt names the successful installer output even if a later gate step fails; an absent/invalid marker remains unavailable. The opt-in must not be set on ordinary workflows until a separate hosted trial has been qualified.
