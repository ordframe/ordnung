# Hard AI-review benchmark suite

This directory is a separate, optional 10-pair benchmark suite for
`ordnung check --llm`. It is not part of the default 12-pair manifest in
`benchmarks/cases.json`; case IDs and fixtures are disjoint. Each case contains
one synthetic defect diff and one clean fix diff, and all files are new so the
defect follows from the added lines alone.

The suite uses the existing `benchmarks/benchmark.py` runner unchanged, the
shared offline loopback mock, and the shared scoring policy. Only
`benchmark.py --manifest benchmarks/hard/cases.json` is needed to run it.
Leave `--live` off for the offline checks. The [optional Flash trial](../README.md#optional-deepseek-v41-flash-through-opencode-go)
is a separate measurement using a real model.

## Run the offline benchmark

From the repository root:

```sh
# Debug build (current checkout)
python3 benchmarks/benchmark.py \
  --ordnung target/debug/ordnung \
  --manifest benchmarks/hard/cases.json \
  --verify on \
  --min-recall 1.0 --min-precision 1.0 --max-false-alarms 0 \
  --report /tmp/ordnung-hard-debug.json

# Release build (current checkout)
python3 benchmarks/benchmark.py \
  --ordnung target/release/ordnung \
  --manifest benchmarks/hard/cases.json \
  --verify on \
  --min-recall 1.0 --min-precision 1.0 --max-false-alarms 0 \
  --report /tmp/ordnung-hard-release.json
```

Both commands use only the loopback scripted mock. A complete oracle run
reports 10/10 resolved cases, 20 review requests and 10 verification requests.
As with the default suite, an oracle pass validates the CLI, config rendering,
anchors, mock protocol and scorer; it does not measure real model quality.

## Run the independent behavior checks

Run only trusted fixtures: these checks execute code from both diffs on the
host, not inside a sandbox. They do not use the mock, the `ordnung` binary or a language
model. They rebuild the `defect.diff` and `fix.diff` files in temporary
directories and run a standalone harness against each tree. Every defect run
must fail with `CHECK_FAIL:` and every fix run must finish with `CHECK_OK`:

```sh
python3 benchmarks/hard/checks/run_checks.py
# optional:
python3 benchmarks/hard/checks/run_checks.py --verbose
python3 benchmarks/hard/checks/run_checks.py --case js-cache-refresh-out-of-order
```

The runner uses only the Python standard library plus local command-line
runtimes: `node` (with native TypeScript type stripping; verified with Node
26.4), `php` with `pdo_sqlite` (verified with PHP 8.5), and `rustc` (verified
with Rust 1.96). There are no third-party packages and no network requests.
All 10 pairs have a harness under `checks/cases/<case-id>/`.

## Pairs and expected counterexamples

| Case ID | Language | Category | Files | Defect counterexample | After the fix |
| --- | --- | --- | --- | --- | --- |
| `js-cache-refresh-out-of-order` | JavaScript | async | 2 | A refresh fetching revision 7 starts first; revision 8 finishes, then revision 7 finishes last. The cache and the late caller receive stale revision 7. | Revision 8 stays cached and the late caller also receives revision 8. |
| `ts-session-ttl-units` | TypeScript | units | 2 | `issue(..., nowMs)` with `ttlSeconds: 1800` stores `expiresAt = nowMs + 1800`. The session is already inactive 1.8 seconds later. | `expiresAt` is 1,800,000 ms after issue, active just before the boundary and inactive at it. |
| `js-ledger-cursor-tiebreak` | JavaScript | pagination | 2 | Four entries share `bookedAt` 200 with IDs 8, 7, 5, 4 and page size 2. After the first page the cursor drops `id`, so IDs 5 and 4 are skipped. | Pages are `[8,7]`, `[5,4]`, then older entries with no gaps or duplicates. |
| `php-order-transaction-early-return` | PHP | transactions | 2 | A PDO SQLite order for 2 units of SKU `alpha` (1 available) returns `false`, but the transaction remains open. The next valid order throws "active transaction", and a stray commit would store the rejected order. | The rejected order rolls back, the next valid order succeeds, and only the valid order is stored. |
| `ts-refund-retry-idempotency` | TypeScript | retries | 2 | The gateway records a 2500-cent refund and then times out. The retry changes `refundId` to `rf-100-retry-2`, so the gateway pays again (2500 + 2500 + 1200 = 6200 instead of 3700 cents). | Every attempt for the first refund reuses `rf-100`; the gateway deduplicates the retry and pays 3700 cents in total. |
| `rs-transfer-partial-debit` | Rust | transactions | 2 | Transfer 2,500,000 cents from an account with 9,500,000 to one with 8,000,000 under a 10,000,000 cap. `Err(BalanceLimitExceeded)` is returned, but the source has dropped to 7,000,000 and the destination is unchanged. | The limit error leaves both balances unchanged; valid transfers and other error paths also preserve balances. |
| `php-tenant-tax-static-cache` | PHP | state | 2 | Tenant A loads a 1900 bp rate for region `DE`, period `2026-Q1`; tenant B, whose negotiated rate is 700 bp, asks for the same region and period and receives tax of 1900 cents per 10,000 cents. | Tenant A gets 1900, tenant B gets 700, each pair is loaded once, and a new period loads its own rate. |
| `js-upload-shared-worker-cursor` | JavaScript | async | 2 | Upload 7 parts with concurrency 3. All three workers read `nextIndex = 0`, upload chunk 0 concurrently, and duplicate puts reject; chunks further down the queue are never attempted. | Each index 0 through 6 is uploaded exactly once with at most 3 puts in flight. |
| `rs-latest-device-dedup` | Rust | sorting | 1 | Events `A@1, A@2` return only `A@1` (the oldest), while interleaved `A@1, B@2, A@3, B@4, C@2, A@2` keep stale duplicate events. | One newest event per device is returned: `C@2, A@3, B@4`, ordered by ascending sequence. |
| `rs-experiment-fork-isolation` | Rust | state | 1 | The base branch assigns user 2 to `control`; a forked branch assigns user 2 to `treatment`; the base immediately reads `treatment`. | Writes in either direction stay local to that branch, while the fork starts with the base's assignments at fork time. |

Multi-file cases: 8 of 10 (all except the two single-file Rust sorting/state
cases). Language coverage: 3 JavaScript, 2 TypeScript, 2 PHP and 3 Rust.

## First live trial (before fixture revisions)

DeepSeek V4.1 Flash via OpenCode Go with verification enabled took 516 s
for 20 reviews. The original scorer matched 9/10 defects, with 9 matches
among 16 findings (56.25% precision), 7 resolved pairs and 6 exact pairs.
There were no operational errors. Manual review found all ten intended
causes: the upload finding pointed at the shared index read on line 10
instead of the await or increment on lines 11–12. The two Rust dedup
findings described distinct consequences of the same underlying problem.

Five findings were on three corrected variants. They included a real
delimiter collision in the tax cache, two numeric edge cases outside the
now-explicit tax domain, a mutable page passed to a callback, and workers
continuing after an upload error. The upload contract does not promise
cancellation. The seven unmatched findings are not seven proven false alarms.

After scoring, we added the upload read as an alternative anchor, clarified
the tax domain, encoded the cache tuple unambiguously, isolated the page
callback and extended the behavioral tests. The original scores above
were not recalculated against the revised fixtures. A separate cache-only
trial after changing the key but before clarifying the domain is not
included. The current suite is a regression set, not a held-out test.

## Layout

| Path | Purpose |
| --- | --- |
| `cases.json` | Schema-v1 hard manifest with 10 cases, precise added-line anchors and English oracle text. |
| `fixtures/<case-id>/defect.diff` | Synthetic new-file diff containing the single intended defect. |
| `fixtures/<case-id>/fix.diff` | Clean synthetic new-file diff for the same contract. |
| `checks/run_checks.py` | Stdlib runner that rebuilds both trees, compiles where needed and asserts defect failure/fix success. |
| `checks/cases/<case-id>/check.*` | Independent behavior harness for the case. |

The harnesses are deliberately outside the diffs passed to `ordnung`, so they
are not available as review hints. `benchmark.py` reads fixtures relative to
the manifest directory; no file outside `benchmarks/hard/` is modified by this
suite.
