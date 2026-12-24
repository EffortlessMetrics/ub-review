# Review a RIPR suppression change

Use `cargo xtask ripr-ledger` to make a reviewed edit to
`.ripr/suppressions.toml`. The [transaction contract](https://github.com/EffortlessMetrics/ub-review/issues/1286)
covers how to edit and verify a ledger. [Suppression health](https://github.com/EffortlessMetrics/ub-review/issues/872)
owns each justification and any change to the umbrella. The command does
not run RIPR, select exceptions, grant approval or change the strict-zero gate.

## Prepare a request

Start with a commit containing the ledger you reviewed. The following
request has no changes and works as an installation check.

```sh
mkdir -p target/suppression-review
request=target/suppression-review/request.toml
cat > "$request" <<EOF
schema = "ub-review.ripr_suppression_delta.v1"
source_revision = "$(git rev-parse HEAD)"
ripr_version = "0.10.0"
EOF
```

For each reviewed finding, append one `[[changes]]` table. Its nonempty
`owner`, `reason` and `evidence` describe the decision. Include the exact
invariant and the test, command, retained evidence or upstream change that
justifies the operation. Keep these decision fields separate from the
record's own metadata.

| Operation | `[changes.before]` | `[changes.after]` |
| --- | --- | --- |
| Add | Omit | Complete proposed record |
| Remove | Complete pinned record | Omit |
| Update | Complete pinned record | Complete replacement with the same ID |
| Retain | Omit the entire change | Unchanged |

Copy all fields, including unfamiliar metadata, into each complete
record. The required fields are `kind`, `finding_id`, `owner` and `reason`.
An omitted field in a replacement requests its removal. The tool preserves
the exact ID and rejects conflicting records. The pin binds to the Git
blob with replacement objects disabled. Check out the reviewed bytes
without a newline conversion.

Removing a table also removes at most one empty line directly before
its header. The writer keeps comments and additional group spacing.
An edit that would drop a comment inside a multiline array fails before
publication. Nested sections that lack a safe source span, nonfinite
numbers and a linked `.ripr` directory also fail closed.

A missing match on one diff does not justify deletion. Check the affected
source, pinned analyzer identity and evidence for the specific ID. Retain
the original ID when platform or root spelling changes classification.
Resolve the discrepancy upstream. Do not alias it to a new local ID.

## Preview, apply and verify

Run at the repository root. Use a fresh output directory per operation
to preserve each receipt.

```sh
review=target/suppression-review
cargo xtask ripr-ledger plan --request "$request" --out "$review/preview"
cargo xtask ripr-ledger verify --request "$request" --out "$review/preview" \
  --after "$review/preview/proposed.toml"
cat "$review/preview/summary.md"
```

Check the exact owners, reasons and IDs in `receipt.json`. Include the
bounded `summary.md` in the PR evidence with the file and semantic digests.
Confirm each update against the native analyzer and applicable policy.
Once the selected changes are approved, apply the same request.

```sh
cargo xtask ripr-ledger apply --request "$request" --out "$review/applied"
cargo xtask ripr-ledger verify --request "$request" --out "$review/applied"
git diff --histogram -- .ripr/suppressions.toml
cargo xtask policy-check
```

Verify reads the current ledger by default. It independently parses the
before and after records, checks every delta against the request, rejects
undeclared byte changes and compares both reports to a reconstruction.
A preview or an interrupted apply can leave reports on disk. Only a
successful verification against the intended output establishes agreement.

For an idempotence check, save the applied ledger as a separate input,
repeat `apply` with a new output directory, and verify that receipt with
`--before <saved-input>`. The only accepted inputs are the pinned blob and
the exact result of the pinned request. A no-op leaves the live file
untouched. The writer syncs a sibling temporary file and rechecks the source
before replacement. Keep one writer per checkout. The check cannot lock
out a separate process between the final comparison and rename.

## Reproduce the historical #1266 comparison

With both exact Git objects available, this command writes a read-only
`history.json` and `history.md` and exits nonzero because the comments changed.

```sh
cargo xtask ripr-ledger history \
  --before 2f99279ab561bfd730101c8de2ac4d84baa17b40 \
  --after adf0cca90e6b2a8963994ddbff80d2ecfa9571cc \
  --out target/suppression-review/pr-1266
```

| File | Git blob | SHA-256 |
| --- | --- | --- |
| Before | `a73cc611c777bc6ca029739e1610e3379673c4f3` | `9affa7ddf7368fab977c181e60f8c5618953f3d76ee6176e1063df297e30d647` |
| After | `d05e1bb4a0b2e158cfc3afe0d60f705c7d72cfdb` | `4ad0e7218ca1787fe01afd01a613d477e362f349525d13277b5d600d125d4256` |

The comparison records 5,596 rows before and 5,579 after. It identifies
488 additions, 505 removals and four updates. All 5,087 retained bodies
and their relative order match. The comment stream fell from 282 lines
to 215. Git's default comparison reported 11,952 additions and 11,729
deletions. Histogram alignment reported 3,342 and 3,119. Neither line
count measures semantic changes.

The historical JSON maps each of the 997 changed IDs to its exact before
and after record. An offline replay of that semantic delta on the original
blob preserved comments and reconstructed all 5,579 resulting records.
The canonical semantic SHA-256 was
`29ba45983ecdb02330991bfed8dc51acbbe54f02f86e18c16050cd22639edb9e`.
The verifier refused the historical file as the replay's byte-preserving
result. Historical records convey no new suppression authority.
