#!/usr/bin/env bash
set -euo pipefail

# Validate the committed dependency graph. A stale or missing lockfile must
# fail without silently selecting different versions for later checks.
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo doc --workspace --no-deps --locked
cargo run --locked --package xtask -- policy-check
# The audit command reports findings and missing tooling as advisory.
cargo run --locked --package xtask -- audit
