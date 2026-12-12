# Task timing history membership

These are captures from three independent invocations of the real model-off
`ub-review run` on main `a81fe8a1ed20ea4432067706a0a90e67e25e21dc`.
The fixture repository, base and head, Rust 1.95.0 toolchain,
`gh-runner-full` profile, head-only Required Cargo command, and empty initial
Cargo target directory were the same for each launch. A/B used Cargo dev
opt-level 0. C used opt-level 2 through an ancestor Cargo configuration.
The resolved UB Review configuration, profile, and proof task rows were
byte-identical. All three reported local run ID `local-74574a5cf386`.

The per-launch files retain the raw event stream, derived snapshot, receipt
array, the sole broker decision, and the observed mode line from Cargo stderr. The native verifier replays each stream before the
test joins the command row to its terminal receipt. The capture manifest
binds the fixture operator's launch labels and Cargo mode observations to
the retained snapshot, receipts, and mode line. Its labels distinguish independent launches of the same
command even when their receipt IDs repeat. They apply only to this corpus.
The stderr marker corroborates the controlled mode in the experiment.

Run `cargo test --locked --offline --bin ub-review timing_history_membership_from_three_cli_attempts`.
The level-0 query admits A (207 ms) and B (189 ms), excludes C, ignores
grouped request rows, and counts a second ingestion of A once across both
ingestions. Packet-only v1 data leaves the effective mode and launch
identity unknown. The fixture oracle refuses these samples, leaving the
deterministic 30-second command allowance available. Main has no production
history-membership reader. The test exercises native replay and the expected
membership contract. A production consumer is needed to verify quantiles,
live fallback selection, and replanning.

[Original experiment and ownership](https://github.com/EffortlessMetrics/ub-review/issues/993#issuecomment-7371710921).
