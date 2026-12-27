# Production-scenario AI-review benchmark suite

See the [paired Flash effort trial](effort-trial.md) for measured results,
timeouts and differences from the current webhook fixture.

This directory is a separate, optional 16-pair benchmark for
`ordnung check --llm`. It is independent of the 12-pair baseline in
`benchmarks/cases.json` and the 10-pair suite in `benchmarks/hard/`; all case
IDs and fixtures are new and disjoint.

A pair is two independent reviews: one synthetic PR containing one or two
independent defects, and one deliberately tricky but correct control PR for the
same business contract. The 16 pairs therefore produce 32 review inputs and 24
expected findings:

- 16 faulty PRs: 8 contain two independent defects, 8 contain one defect.
- 16 clean controls that must not produce any LLM finding.
- All 16 pairs span multiple files (2 or 3 files per PR).
- Languages: 5 JavaScript, 5 TypeScript, 3 PHP and 3 Rust.

The defects are realistic business-logic mistakes: concurrent webhook
redelivery, an outbox row marked published before acknowledgement, a payroll
overtime tier cliff, double rounding in salary proration, inclusive stay
overlap, the wrong late-cancellation fee, coinsurance calculated before a
deductible, an annual benefit cap overwritten per claim, a budget boundary and
a status mismatch in encumbrance release, idempotency keys not namespaced by
merchant, cumulative partial refunds ignored, an exclusive expiry boundary in
FEFO picking, a confirmed reservation counted twice, largest-remainder
discount drift, VAT on a pre-discount base, month-end date overflow, calendar
days used for a business-day lead time, store credit consumed by issue date,
line-by-line VAT rounding, an inclusive rate-limit boundary, deny rules
bypassed by an early allow, split payments duplicating revenue, and moving
average COGS drift.

The controls are not padded trivial passes. They contain the complete,
contract-following implementation around the same realistic complexity:
half-open date and time windows, inclusive expiry days, single-rounding money
rules, deterministic tie-breaks, per-merchant isolation, deny precedence,
status transitions, SQLite transactions, wildcard matching, and explicit
negative-input checks. Contract expectations are written as ordinary module
documentation in the fixtures; there are no comments that reveal a defect.

## Manifest extension and anchors

`cases.json` uses schema version 1 with the same top-level and case fields as
the hard suite, plus one explicit extension:

- `case.defect` is the primary expected defect.
- `case.additional_defects` is a list of further expected defects with the same
  shape: `summary`, `locations` and `oracle`. It is `[]` for single-defect
  cases and has one entry for each of the eight two-defect cases.
- `locations` are **alternative anchors for the same defect**. Each entry is
  `{path, line, code}` and `code` is the exact added line at that location in
  `defect.diff`. The first location is the primary anchor; later locations are
  useful alternatives (for example, the reading and writing lines of the same
  atomicity or ordering mistake).
- Anchor sets of different defects in one case are disjoint: no `(path, line)`
  appears in two defects. An anchor is never shared between `defect` and
  `additional_defects`.

Scoring is owned by the shared benchmark code, not by this directory. The
manifest's `match_policy` describes the intended localization-only rule: each
expected defect is a separate slot, at most one LLM finding can match a slot,
every unmatched or duplicate LLM finding is extra output, and any LLM finding
on a control run is a false alarm. A case is not resolved by finding only one
of its two defects.

Cases are generated as new-file diffs only, so every source line is an added
line and a defect follows from the added code alone. There are no removed
lines, cross-file renames or pre-existing context to reconstruct.

## Run the offline benchmark

The shared runner drives the real `ordnung` binary against the loopback-only
scripted model. This is offline; it does **not** call a live model.

```sh
# From the repository root; write the JSON report to a temporary path:
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --manifest benchmarks/production/cases.json \
  --verify on --report /tmp/ordnung-production-oracle.json

# Release binary, if built:
python3 benchmarks/benchmark.py --ordnung target/release/ordnung \
  --manifest benchmarks/production/cases.json \
  --verify on --report /tmp/ordnung-production-oracle-release.json
```

Verified locally with the debug binary: exit 0, 16 cases / 32 runs, 24/24
expected defects matched by the oracle script, 16/16 resolved cases, 16/16
exact pairs, zero false alarms and zero operational/protocol/policy errors.
That result validates fixture parsing, manifest validation, anchor matching,
config rendering and the multi-defect scorer path. It says nothing about real
model quality. A real evaluation must be a separate, explicit `--live` run and
should be reported separately from the baseline and hard suites.

## Run the independent behavior counterexamples

Every defect has an executable counterexample, and every control has a complete
behavior suite. The runner executes code from both diffs on the host in fresh
temporary directories. It uses no dependencies, no network, no `ordnung`
binary and no model.

```sh
python3 benchmarks/production/checks/run_checks.py
python3 benchmarks/production/checks/run_checks.py --verbose
python3 benchmarks/production/checks/run_checks.py --case js-webhook-inbox-outbox
```

For each case the runner:

1. Rebuilds the tree from `fixtures/<id>/defect.diff` and checks that its files
   match `case.files` and that every anchor code line matches the defect diff.
2. Runs the harness once per expected defect with
   `ORDNUNG_CHECK_RULE=<oracle.rule>` set. That targeted probe must finish
   with exit code 1 and print a non-empty `CHECK_FAIL: <rule>: ...` assertion
   line on stdout, with no `CHECK_ERROR` line. This proves that **each** defect
   in a two-defect PR has its own failing scenario.
3. Rebuilds the tree from `fixtures/<id>/fix.diff` and runs the full harness
   with no rule filter. It must exit 0 and print an exact `CHECK_OK` line,
   with no `CHECK_FAIL`, `CHECK_ERROR` or `CHECK_NO_FAILURE` line. The full
   harness includes the valid business cases plus negative inputs and boundary
   cases.

The harness protocol separates domain assertions from harness failures:

| Output line | Exit code | Meaning |
| --- | ---: | --- |
| `CHECK_FAIL: <rule>: <message>` | 1 | A domain assertion failed; the only accepted evidence for rejecting a defect probe. |
| `CHECK_ERROR: <rule>: <message>` | 2 | A harness or protocol error (unexpected exception, panic, or `no such probe`). Always rejected by `run_checks.py` and `check_isolation.py`; never counts as a defect catch. |
| `CHECK_NO_FAILURE: <rule>` | 0 | A targeted probe completed without an assertion failure. Never counts as a defect catch. |
| `CHECK_OK` | 0 | The complete harness passed on the clean fix tree. |

The runner checks both the exit code and line-anchored markers; a substring
inside arbitrary error output is not enough. Probes convert a domain result
that should have succeeded (for example a back-to-back booking wrongly
rejected with `ROOM_UNAVAILABLE`, or an exact-budget PO wrongly rejected with
`BudgetExceeded`) into an explicit `CHECK_FAIL` assertion. Any other exception
or panic propagates to `CHECK_ERROR`.

The final runner line is:

```text
16 case(s) passed independent behavior checks (24/24 defects rejected by targeted probes, 16/16 fixes accepted)
```

The harness files live outside the diffs passed to `ordnung`, so they are not
available as review hints. Each harness exits on the first failed assertion or
harness error.

### Prove probe isolation for two-defect PRs

`run_checks.py` probes the combined defect tree. A separate authoring check
builds one temporary tree per *single* defect for each two-defect case and runs
every probe against it:

```sh
python3 benchmarks/production/tools/check_isolation.py
```

For each of the 8 two-defect cases and each of their 2 defects, the probe for
the applied defect must exit 1 with its own non-empty `CHECK_FAIL` assertion
line and no `CHECK_ERROR`; the other defect's probe must exit 0 with
`CHECK_NO_FAILURE` and no `CHECK_FAIL` or `CHECK_ERROR`. The verified result is:

```text
32 isolation checks passed across multi-defect cases
```

This demonstrates that the two defects in a PR are independent and that a
probe for one does not merely trip over the other.

## Reproduce or edit the suite

The authoring sources are `tools/suite_js.py`, `tools/suite_ts.py`,
`tools/suite_php.py` and `tools/suite_rs.py`. Each case defines one clean fix
tree and one or more defects; a defect is a list of exact, single-occurrence
edits applied to the fix tree. `tools/build_suite.py` renders:

- `fixtures/<id>/defect.diff` and `fixtures/<id>/fix.diff` in new-file
  ordnung/Git unified-diff format;
- `sources/<id>/fix/...` and `sources/<id>/defect/...` as readable trees;
- `cases.json`, with line anchors resolved against the generated defect tree and
  uniqueness/disjointness checks enforced.

```sh
python3 benchmarks/production/tools/build_suite.py
python3 benchmarks/production/tools/build_suite.py --check
```

`--check` compares all 32 diffs, all generated source files and `cases.json`
with the authoring modules without writing anything. Verified output:

```text
suite is up to date: 16 cases, 24 defects, 32 diffs
```

`checks/` is hand-written and is never overwritten by the generator. The
generated `sources/` trees exist for review and tooling; the `.diff` files are
the canonical fixtures consumed by the benchmark.

## Pairs and counterexamples

Each row lists the defect rule names in parentheses. Two rules in one row mean
two independent expected findings in that PR.

| Case ID | Lang | Files | Defect review counterexamples | Clean control after the fix |
| --- | --- | ---: | --- | --- |
| `js-webhook-inbox-outbox` | JS | 3 | (`concurrent-webhook-duplicate`) two concurrent deliveries of `evt-100` both run the handler; (`outbox-marks-published-before-ack`) a publish that throws is already marked published and never retried. | In-flight events are reserved before awaiting; failures clear the reservation and remain retryable. Outbox rows are reserved before awaiting the publisher, so two overlapping relays publish each row once. A relay releases all of its reservations together in its finally block: a failed row stays reserved while that relay publishes later rows, then stays un-published and retries with attempts 2. |
| `js-payroll-overtime-proration` | JS | 3 | (`overtime-highest-tier-cliff`) a 50-hour week at 24.00/h pays 1320.00 instead of 1260.00; (`proration-rounded-daily-rate`) 18 of 21 days on a 5000.01 salary pays 4285.80 instead of 4285.72. | Progressive 125%/150% overtime with one half-up rounding; salary is prorated from the full base and rounded once. |
| `js-membership-pause-month-end` | JS | 2 | (`pause-month-end-overflow`) a January 31 pause resumes on March 3 instead of February 28. | Calendar-month movement clamps to the target month's last day, including leap-year February 29, negative months, and pause status auto-resume on the new billing day. |
| `js-reorder-lead-time-business-days` | JS | 2 | (`lead-time-uses-calendar-days`) Friday plus a two-business-day lead delivers on Sunday, counts one demand day, and fails to reorder at 130 on hand / 40 daily demand / 60 safety stock. | Delivery uses business days, demand counts business days in `[today, deliveryDay)`, and a Saturday order with a one-day lead correctly sees an empty demand window before Monday delivery. |
| `js-store-credit-tender-expiry` | JS | 2 | (`store-credit-consumes-by-issue-date`) a 95.00 purchase consumes 95.00 from a grant valid through March instead of the grants expiring in February (starting with the 10.00 grant expiring February 10), which then expire unused. | Consumption is ordered by expiry then issue date then id; grants expiring exactly today remain usable; expired grants are never consumed; ties and insufficient credit are covered. |
| `ts-booking-stay-cancellation` | TS | 3 | (`stay-overlap-includes-checkout`) a May 13 arrival conflicts with a May 10-13 stay; (`late-cancellation-charges-total-stay`) cancelling a three-night booking 47 hours before arrival charges 450.00 instead of one night at 150.00. | Strict half-open overlap allows checkout-day arrivals; cancellations are free at exactly 48 hours, one night after the deadline and before check-in, and the full stay at/after check-in. Invalid requests do not mutate inventory. |
| `ts-insurance-deductible-benefit-cap` | TS | 3 | (`coinsurance-before-deductible`) a 2000.00 claim with a 500.00 deductible at 80% pays 1100.00 instead of 1200.00; (`annual-cap-overwritten-not-accumulated`) after a 1000.00 annual cap is reached, the paid-to-date total resets and a third claim is paid, totalling 1300.00. | Deductible is removed before coinsurance; cumulative paid benefits are accumulated and capped; a third claim pays zero; member share and remaining deductible/limit are checked. |
| `ts-vat-group-rounding` | TS | 2 | (`vat-rounded-per-line`) three 1.00 lines at 7% produce 0.21 VAT and wrong group net instead of 0.20 on the pooled 3.00; five 0.33 lines at 19% produce 0.25 instead of 0.26. | VAT is rounded half-up once per rate group; mixed rates, ascending group order, zero-rated lines, exact half-up ties, empty invoices and invalid inputs are covered. |
| `ts-checkout-rate-limit-boundary` | TS | 2 | (`sliding-window-retains-cutoff`) with limit 2 / 1000 ms, requests at t=0 and t=500 cause a valid t=1000 request to be denied with a zero retry delay. | The half-open window `(now-1000, now]` evicts t=0 at t=1000 and t=500 at t=1500; retry delay, per-merchant overrides, independent windows and invalid input are checked. |
| `ts-document-acl-deny-precedence` | TS | 2 | (`allow-short-circuits-before-deny`) an editor wildcard allow returns true before explicit denies on delete, HR offers, and locked documents are evaluated. | Explicit deny wins regardless of rule order; role/action/resource wildcards are scoped (`documents:*` does not match `documents2:`); rules expire at `expiresAtMs`; no matching rule denies. |
| `php-procurement-budget-encumbrance` | PHP | 2 | (`budget-boundary-rejects-exact-remaining`) a PO for exactly the remaining 1000.00 is rejected; (`encumbrance-release-status-mismatch`) after cancelling a 500.00 PO, remaining budget still reports 500.00 instead of 1000.00 because release writes `released` and the query excludes `cancelled`. | Exact remaining budget is allowed, over-budget POs fail without side effects, cancellation releases only that PO and is idempotent, and SQLite transactions keep POs and encumbrances consistent. |
| `php-payment-capture-refunds` | PHP | 3 | (`capture-idempotency-key-not-merchant-scoped`) merchant m-200 using key `cap-1` gets m-100's result and its own charge is never captured; (`refund-ignores-previous-partial-refunds`) on a 10.00 capture, a 5.00 refund after a 6.00 refund is accepted, reaching 11.00. | Idempotency is scoped by `(merchantId, key)`; repeated keys are stable per merchant; captures stay within authorization; refunds accumulate and reject the cent above the refundable balance. |
| `php-revenue-report-split-payments` | PHP | 2 | (`split-payments-duplicate-revenue`) an April order with two lines totalling 125.00 and two settled split payments is reported as 250.00, making April revenue 410.00 instead of 245.00. | Report aggregates paid order lines in the UTC half-open month without joining payments; failed attempts, pending/cancelled orders, month boundaries and invalid month formats are covered. |
| `rs-warehouse-fefo-reservation` | Rust | 2 | (`expired-today-lot-excluded`) a lot expiring today is skipped, so 4 units are picked from tomorrow's lot and a request for 8 usable units fails; (`confirm-leaves-reservation-reserved`) after shipping 4 of 10, available stock is 2 instead of 6 and the same order can be confirmed twice. | FEFO treats `expires_on == today` as sellable, excludes expired lots, breaks ties by lot id, and is all-or-nothing on shortage. Confirm marks the reservation closed; second confirm/release are no-ops; release restores availability. |
| `rs-invoice-discount-vat` | Rust | 3 | (`discount-remainder-to-last-line`) three equal 19.99 lines with a 1.00 discount allocate `[33,33,34]` instead of `[34,33,33]`; (`vat-ignores-line-discount`) a 100.00 line at 19% with a 10.00 discount is taxed at 19.00 instead of 17.10. | Discounts use largest remainder with lower-index tie-breaks and sum exactly; VAT uses taxable subtotal minus allocated discount, rounds half-up once per line, and respects zero/full discount and full-discount negatives. |
| `rs-moving-average-cogs-drift` | Rust | 2 | (`average-cost-drifts-from-pool`) issuing all 3 units from a 1.00 cost pool recognises only 0.99 COGS and leaves 0.01 in the pool with zero units; issuing 2 of 5 units from 10.02 recognises 4.00 instead of 4.01. | COGS is round-half-up(pool * quantity / on-hand); partial issues, full clearing, half-up ties, zero-cost receipts, failed issue guards, and a zero pool after the final unit are checked. |

## Layout and local tooling

| Path | Purpose |
| --- | --- |
| `cases.json` | Schema-v1 manifest with 16 cases, primary and additional defect objects, resolved anchors and English oracle text. |
| `fixtures/<case-id>/defect.diff` | Synthetic new-file diff containing the case's intended defect(s). |
| `fixtures/<case-id>/fix.diff` | Clean new-file control diff for the same contract. |
| `sources/<case-id>/{fix,defect}/...` | Generated, readable source trees corresponding to the two diffs. |
| `checks/run_checks.py` | Stdlib runner: rebuilds diffs, validates anchors/files, runs targeted defect probes and full fix suites. |
| `checks/cases/<case-id>/check.mjs` | Harness for JavaScript and TypeScript cases (Node strips TS types natively). |
| `checks/cases/<case-id>/check.php` | Harness for PHP cases (PDO SQLite in memory where persistence is relevant). |
| `checks/cases/<case-id>/check.rs` | Harness for Rust cases (compiled with `rustc --edition 2021`). |
| `tools/suite_*.py` | Authoring source: clean files, exact edits for each defect, anchor needles and oracle metadata. |
| `tools/build_suite.py` | Deterministic generator for diffs, generated source trees and `cases.json`; `--check` detects drift. |
| `tools/check_isolation.py` | Reproducible single-defect probe isolation proof for the eight two-defect cases. |

## Verified tooling and limits

Verified locally on macOS with Node v26.4.0, PHP 8.5.7 (`pdo_sqlite`), rustc
1.96.0 and Python 3.9.6. Only standard libraries and those local runtimes are
required; there are no third-party packages, lockfiles or network calls. No
live model endpoint was called and no commit was created.

Important limits:

- Harnesses execute trusted fixture code from the diffs on the host. They are
  not a sandbox; do not run them on untrusted manifests or diffs.
- The offline oracle result exercises the harness and scorer plumbing only. It
  is not a measurement of model quality; a real trial must be run separately
  with explicit live approval and reported as such.
- The scenarios are deterministic unit-level simulations. The async webhook
  case uses a deferred promise to force an interleaving; database cases use
  in-memory SQLite or in-memory ledgers. Real race scheduling, transaction
  isolation levels, DST/time-zone transitions, performance and security
  fuzzing are outside this suite's scope.
- The suite is a fixed synthetic regression set whose oracle is in this
  directory. It must not be presented as a held-out or independently sampled
  evaluation after prompt tuning.
