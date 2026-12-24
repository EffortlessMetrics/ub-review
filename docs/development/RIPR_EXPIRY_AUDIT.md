# Expire the old RIPR grant without renewing any finding

As of 24 December 2026, the owner `ub-review/core` keeps one file for
historical review under [#872](https://github.com/EffortlessMetrics/ub-review/issues/872).
The file contains **zero active exceptions**. The grant for undated rows
ended on 22 December. [The previous pass](RIPR_LINE_KEY_AUDIT.md) removed
the obsolete line numbers. This pass records the existing cutoff on every
remaining undated row and leaves earlier dates alone. An absent match
alone cannot justify deletion. A match cannot justify renewal.

## What was reviewed

Start at `4bd2649aa53ed408037cd4d7e11c6f47dbe689dd` and its source
`935efdbe3ed67cd2bff69f4876c88c7b46401dfb`. For each retained fingerprint,
follow the first-parent history of `.ripr/suppressions.toml` to the
introduction of its current uninterrupted presence. Bind the owner,
reason digest, date, exact ID and introduction to its tree and parent.
Replay all 153 introductions, including those missing from the bounded
[source snapshot](RIPR_LINE_KEY_AUDIT.md), using Linux RIPR 0.10.0 with
both root spellings. Use the complete parent diff from the clean checkout
at each introduction. Keep a separate raw digest for each run.

```sh
# In a disposable clean checkout at the introducing commit
head=$(git rev-parse HEAD)
git diff --binary --no-ext-diff "$head^1" "$head" -- > "$out/$head.patch"
ripr check --root . --mode ready --diff "$out/$head.patch" --format json > "$out/$head.rel.json"
ripr check --root "$PWD" --mode ready --diff "$out/$head.patch" --format json > "$out/$head.abs.json"
```

The 306 reports identify the same file and expression in the snapshot
for 6,144 IDs. Another 634 occurred only at introduction. The remaining
185 did not appear at introduction, including 182 also absent from the
snapshot. Both forms of absence leave the original rationale unverified.
The snapshot observed 6,147 fingerprints and missed 816. These counts
join by ID across both root spellings while retaining each raw
classification and repeated occurrence. They do not establish that
any prior test still catches a mutation.

| Provenance | Already expired | Original umbrella cutoff applied |
| --- | ---: | ---: |
| Same subject in both | 252 | 5,892 |
| Introduction only | 36 | 598 |
| Missing at introduction | 0 | 185 |
| Total | 288 | 6,675 |

No addition, deletion, reordering, duplicate, conflict or malformed
record. Of the 6,963 IDs, 12 expire on 16 November and 6,951 on
22 December. The pinned analyzer's own suppression parser and matcher
were also exercised on fixed candidate sets from both source passes.
A date is inclusive. The original 288 dated rows matched 288, 276, 276,
zero and zero times on 16 and 17 November and 22, 23 and 24 December.
The all-ID control on 24 December fell from 6,675 matches to zero.
The actual CLI replays below separately test whether real gaps resurface.

## Reproduce the transaction

The [#1286 ledger tool](https://github.com/EffortlessMetrics/ub-review/commit/0a26685340c836679420128b80c51a66f8da4adc)
took one update per undated record. Each update retained the full old
row and its owner. The only new field is `expires = "2026-12-22"`.
Reversing the input order yielded the same proposal and receipt.
Run the standalone history check using that tool and the commit
containing this document.

```sh
before=4bd2649aa53ed408037cd4d7e11c6f47dbe689dd
after=$(git rev-parse HEAD)
out=target/ripr-expiry-history
"$xtask" ripr-ledger history --before "$before" --after "$after" --out "$out"
jq -e '
  (.actual.retained | length) == 288 and
  (.actual.updated | length) == 6675 and
  .actual.added == [] and .actual.removed == [] and
  .actual.unaffected_records_moved == 0 and
  .retained_bodies_rewritten == 0 and (.comments_changed | not)
' "$out/history.json"
git diff --histogram --numstat "$before" "$after" -- .ripr/suppressions.toml
cargo xtask policy-check
cargo test --locked --package xtask --bin xtask -- ripr_archive ripr_suppression_ledger
```

| Retained artifact | SHA-256 |
| --- | --- |
| Introduction report index | `2f41e9360425535d80797befc1c39943ec850f75ad9887b8402f63f878d48177` |
| Per-ID evidence | `cdd4519957a2bd527f3a61239d3dbca35d4da130106a43560297559d8610346f` |
| Input ledger | `2f956404b457795e5fce346befd58a322db3b7ccb370a9c387642c3424c4f1ad` |
| Output ledger | `1d0f8c06da39f73a044e03816144b89a90a526318a744349cb4248a08f59097e` |
| Transaction receipt | `a080cd79692988b93cf2d4a5979b939bfe6562bca087c34a5b29d39766444e24` |

## What turns red

Replay [the same two changes](RIPR_LINE_KEY_AUDIT.md#recheck-the-same-rust-changes)
without changing the patch bytes. Use the clean checkout at
`4bd2649a` and replace only the ledger between runs. For each row,
the two JSON reports were byte-identical. The badge lost one
suppression in each case. Unmatched and expired warnings rose from
6,962 to 6,963. The zero-gap requirement remains in force.

| Replay | Root | Unsuppressed before → after | Newly visible ID suffix |
| --- | --- | --- | --- |
| #1700 | absolute | 2 → 3 | `src_proof_patch_split.rs:error_path:ef22daae` |
| #1700 | relative | 0 → 1 | `src_proof_patch_split.rs:error_path:ef22daae` |
| #1708 | absolute | 0 → 1 | `src_revision_admission.rs:return_value:6907d721` |
| #1708 | relative | 0 → 1 | `src_revision_admission.rs:return_value:6907d721` |

The default comparison depends on checkout state. With no explicit
diff, the earlier ledger-only checkout gave zero findings. At the clean
archive implementation `f4308c0570a22a0cf1952b5c368b94110da128a3`,
the same command found 15 probes. The badge matched the explicit
five-file comparison with seven exposed, eight unknown and zero gaps.
Use this explicit patch to reproduce the policy change even after a
documentation follow-up. Keep both kinds of reports and both roots.
An old replay cannot authorize a new merge group.

```sh
git diff --binary "$before" "$after" -- > "$out/archive.patch"
ripr check --root . --mode ready --format badge-json > "$out/default.badge"
ripr check --root . --mode ready --format json > "$out/default.json"
for root in . "$PWD"
do
  spelling=relative
  if test "$root" != .; then spelling=absolute; fi
  for format in json badge-json
  do
    ripr check --root "$root" --mode ready --diff "$out/archive.patch" \
      --format "$format" > "$out/$spelling.$format"
  done
done
```

## Retention and change policy

The file-only receipt expires on 23 January 2027. Review the warning
burden on 7 January and decide within 30 days whether to move the
evidence entirely out of the active tree. Policy checks the exact file
and refuses a link, a changed date, a new ID or any other byte drift.
For a disputed group, compare its exact old and proposed rows. Keep
expired rows inactive. A future exception requires separate review of
that specific invariant, a named discriminating test and negative
control, the current analyzer and diff, an owner and a deadline. Never
restore the whole undated ledger to recover a green run.
