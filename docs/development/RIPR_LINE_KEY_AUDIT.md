# Retire the line-keyed RIPR records

This [#872](https://github.com/EffortlessMetrics/ub-review/issues/872)
receipt covers the 1,755 IDs whose third component is a decimal line
number. The [upstream identity change](https://github.com/EffortlessMetrics/ripr-swarm/pull/1093)
retired that format. The [pinned analyzer contract](../specs/UB-REVIEW-SPEC-0005-sensor-tool-integration.md)
uses a family, a content fingerprint and an optional numeric suffix. A
change to line 40 can no longer justify a suppression of whichever code
occupies that position. No retired key is transferred to a fingerprint.

## Exact transaction

The input is `935efdbe3ed67cd2bff69f4876c88c7b46401dfb`, tree
`14a4c5d6a8354e4d0bcbefa8cbba09da6e2d7408`. The
[#1286 writer](https://github.com/EffortlessMetrics/ub-review/commit/0a26685340c836679420128b80c51a66f8da4adc)
took one exact removal per full legacy record, with the original owner
and the retirement evidence above. Both orderings of the request gave
identical proposals, summaries and JSON. Applying it a second time left
the file and modification time unchanged. Histogram comparison shows
10,530 deletions with zero additions. The 6,963 retained record bodies,
order and all comments are unchanged, including the content-addressed
record interleaved with legacy entries.

| Check | Value |
| --- | --- |
| Records before and after | 8,718 → 6,963 |
| Removed across 27 source tokens | 1,755 |
| Added, updated, moved | 0, 0, 0 |
| Malformed, duplicate, conflicting | 0, 0, 0 |
| Input file SHA-256 | `445f9357ce067946d31a0f50a9732fc0370978b3bb6a65ff98cd29670572eba3` |
| Output file SHA-256 | `2f956404b457795e5fce346befd58a322db3b7ccb370a9c387642c3424c4f1ad` |
| Sorted removed IDs, LF terminated, SHA-256 | `24838436c005b2d7a17f89585c530037268670fe51bc00b1dbf1dbcf1ed5710d` |
| Initial transaction receipt SHA-256 | `e9e0a21d953013d93977c655739902a1c5df455ca57d1b597fa3a7a3e7fbcd7c` |
| Second receipt SHA-256 | `a1f088544d22c24515758660273c5aeaa4576b2829bf784b5d3697081a8586d6` |

To audit the change, use the #1286 binary from the checkout containing
the two ledger revisions. Set `after` to the cleanup commit. The history
file contains a before and after record for every changed ID.

```sh
before=935efdbe3ed67cd2bff69f4876c88c7b46401dfb
out=target/ripr-line-key-history
"$xtask" ripr-ledger history --before "$before" --after "$after" --out "$out"
jq -e '
  (.actual.retained | length) == 6963 and
  (.actual.removed | length) == 1755 and
  all(.actual.removed[]; test("^probe:[^:]+:[0-9]+:[^:]+$")) and
  .actual.added == [] and .actual.updated == [] and
  .actual.unaffected_records_moved == 0 and
  .retained_bodies_rewritten == 0 and (.comments_changed | not)
' "$out/history.json"
jq -r '.actual.removed[]' "$out/history.json" | LC_ALL=C sort | sha256sum
git diff --histogram --numstat "$before" "$after" -- .ripr/suppressions.toml
```

## Recheck the same Rust changes

The Linux RIPR 0.10.0 executable SHA-256 was
`a11bacd678aaf90e3b3008800256b749e5800144c5906e1d33d62034784758a7`.
In one clean disposable checkout at the input revision, run these checks
twice. Between passes change only the ledger to the output bytes above.
Keep the checkout path fixed for byte comparison. Set `before` as above.
The #1700 command below reproduces the same patch as replacing just
`patch_split.rs` with its pre-#1700 contents on the exact input tree.
The other comparison uses the actual parent of #1708.

```sh
git diff --binary 21237d32f3a498127e8e17949c3b1a7126cebb4d "$before" \
  -- src/proof/patch_split.rs > 1700.patch
git diff --binary 115933e2381cb5859550ee6bc97adfa61adca4fe "$before" > 1708.patch
for base in 1700 1708
do
  for root in . "$PWD"
  do
    spelling=relative
    if test "$root" != .; then spelling=absolute; fi
    for format in json badge-json
    do
      ripr check --root "$root" --diff "$PWD/$base.patch" --mode ready \
        --format "$format" > "$pass-$base-$spelling.$format"
    done
  done
done
```

Set `pass` to `before` for the first run and `after` for the second.
The plain JSON in each pair was byte-identical. Removing the warnings
field yielded identical badge JSON in each pair. Warnings fell from
8,717 to 6,962 in every pair. The warning multiset lost exactly one
message per retired ID and gained none.

| Input | Patch SHA-256 | Unsuppressed gaps, absolute / relative | Unknowns on each root |
| --- | --- | ---: | ---: |
| Rebound #1700 | `9553cb195e87b574fe5627f2bfbb2f6b487b7a682ae4d785188a4a4ce7232abb` | 2 / 0 | 43 |
| #1708 | `0235b55627df4479501ce3e2fe2eb7751180a1c5142cb1b136ca6323be6f0d8d` | 0 / 0 | 20 |

The ordinary ledger-only `ripr check --root . --mode ready` pass
examined zero Rust findings. It does not explain the root discrepancy.

## Remaining review

A separate metadata scan on the input tree covered all 135 source paths
named by the ledger. It compared raw IDs in additions from the empty tree
under both roots. Large files were split into bounded inputs with 900-line
windows for `src/main.rs` and `src/ci_audit.rs`. The latter's complete
absolute-root control agreed on all 13 matched IDs and classifications.
Five IDs in `src/main.rs` had ambiguous occurrences across windows.
These results cannot supply per-record test evidence or certify a gate.

| Format | Records | Raw ID observed on both roots | Unobserved on both |
| --- | ---: | ---: | ---: |
| Retired line key | 1,755 | 0 | 1,755 |
| Undated fingerprint | 6,675 | 5,895 | 780 |
| Expired fingerprint | 288 | 252 | 36 |

Keep all 816 unobserved fingerprints pending a replay of the introducing
change. Check owner, expression, invariant, tool identity, original diff
and the named test against a specific failing control. A current match
alone cannot establish justification either. Keep absolute and relative
appearances separate where the raw classes disagree. The expired rows
include 12 dated Nov 16 and 276 dated Dec 22. None was renewed. The
umbrella still expires Dec 22, 2026. The zero-gap gate stays in force.
