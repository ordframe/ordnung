# ordnung AI-review quality benchmark

This directory contains a reproducible, CLI-level quality benchmark for the
optional AI review of `ordnung check --llm`. It drives the real `ordnung`
binary with `ordnung check --llm --config ... --format json` on supplied
synthetic Git diffs and scores the JSON findings.

The default run is fully offline. It uses a loopback-only, deterministic
OpenAI-compatible mock model, so no external network request is made. The
optional live mode runs the same fixtures against a real custom model endpoint
and requires explicit runtime approval.

The benchmark uses only the Python standard library (Python 3.9 or newer) and
never writes to files outside its report/temp paths. It does not edit the
`ordnung` source tree.

## Choose a suite

| Suite | Pairs | What it measures |
| --- | ---: | --- |
| [Baseline](cases.json) | 12 | Common implementation mistakes, including missed awaits and boundary errors. |
| [Hard](hard/) | 10 | Bugs that require tracing a sequence of operations or reconciling contracts across files. |
| [Production scenarios](production/) | 16 | Synthetic PRs with independent defects and tricky correct versions. Finding just one bug in a multi-defect PR is partial credit, not a resolved case. |

Keep the scores separate. Each pair is two independent reviews, not a
before/after comparison shown to the model. The expected answers live in the
manifest, not in the model request. Do not tune the prompt on a suite and
then present a rerun on that suite as an independent test.

Run the hard suite offline with:

```sh
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --manifest benchmarks/hard/cases.json --verify on \
  --report benchmarks/results/hard-offline.json
```

For live runs, first check whether the finding describes the expected
failure, not just the right line. Then inspect the corrected variant for
unrelated warnings. Report **both** how many defects were found and how many
of those pairs had no warnings on the fix. Extra findings can be duplicates,
real secondary bugs, or false alarms. Inspect them before changing the test
oracle. A timeout is not a clean review.

`metrics.exact_pairs` is stricter than `resolved_cases`: it requires one
match per expected defect, **no additional findings** on the defect PR and a clean fix.
It still measures localization, not whether the explanation is correct.

### Optional: DeepSeek V4.1 Flash through OpenCode Go

Only run this on a trusted checkout with reviewed synthetic fixtures and a
configured OpenCode Go account. This is a **live**, quota-consuming test:
each pair can use up to four model calls. The wrapper starts a temporary
loopback adapter and invokes `opencode run --standalone --archived` in a fresh
directory for each request. Use an up-to-date OpenCode V2 (2.2.6 or newer)
with a stored login, not an environment-only API key. Requests are archived
sessions, not deleted sessions. The adapter configures a dedicated agent
with tools denied and rejects tool events. This is not an OS sandbox.
Do not pass private code or untrusted manifests.

```sh
cargo build --locked --release
python3 benchmarks/opencode_flash.py --approve-opencode-go \
  --ordnung target/release/ordnung --manifest benchmarks/hard/cases.json \
  --report benchmarks/results/hard-flash.json
```

Use the same adapter when comparing scores. OpenCode adds its own system
instructions, and the adapter combines Ordnung's instructions and input in
one prompt. This is not a direct DeepSeek API test. CI runs only offline
tests with a fake CLI or a scripted model.

For a paired effort comparison, keep the binary, manifest, fixtures and
account unchanged. Use separate report paths and run the two commands
sequentially. The default arm **does not** mean low effort. It leaves
both model variants unspecified.

```sh
python3 benchmarks/opencode_flash.py --approve-opencode-go \
  --ordnung target/release/ordnung --manifest benchmarks/production/cases.json \
  --report benchmarks/results/production-flash.json
python3 benchmarks/opencode_flash.py --approve-opencode-go \
  --ordnung target/release/ordnung --manifest benchmarks/production/cases.json \
  --review-effort high --verify-effort max \
  --report benchmarks/results/production-flash-high-max.json
```

Each run can use up to 64 model calls. Compare the location match rate,
additional findings, exact pairs and latency. Review changed findings by
hand; one run per setting cannot isolate run-to-run variance.

## Quick start

Build or install `ordnung`, then run the offline benchmark and the offline
tests from the repository root:

```sh
cargo build --locked

python3 benchmarks/benchmark.py \
  --ordnung target/debug/ordnung \
  --report benchmarks/results/offline.json

python3 -m unittest discover -s benchmarks -p 'test_*.py'
```

`--ordnung` is optional. Without it, the runner uses `ORDNUNG_BIN`, then
`ordnung` from `PATH`, then `target/release/ordnung`, then
`target/debug/ordnung`. With `--report PATH`, the JSON report is written to
`PATH` and a short human summary goes to stdout. With `--report -` (or no
`--report`), the JSON report goes to stdout and the summary goes to stderr.
For a real model result, see the [local Qwen3-4B trial](local-qwen3.md).
It located only one of twelve defects, despite the offline oracle passing.

The command above generates `results/offline.json` locally. Reports can include
absolute paths and model output. `benchmarks/results/` is ignored by Git;
inspect reports before sharing them.

Useful offline probes:

```sh
# Show that stage two removes scripted false positives; the same run with
# --verify off keeps them and lowers precision.
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --script noisy --verify on --report benchmarks/results/noisy-verify-on.json
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --script noisy --verify off --report benchmarks/results/noisy-verify-off.json

# A clean "no findings" model: recall is 0 and precision is null (not 1.0).
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --script empty --case ts-refund-missing-await --report -

# An upstream HTTP 503: the report is invalid, the exit code is 2, and a fix
# run is never counted as clean.
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --script http-error --case ts-refund-missing-await --report -
```

## What the offline numbers mean

Offline mode is an end-to-end **CLI and scoring self-test**, not a measurement
of a language model's review ability. The loopback mock model is scripted from
the manifest and returns findings at known anchors. The default `oracle` script
therefore produces perfect scores when the real CLI, config rendering, JSON
validation, two-stage verification, source separation and scorer all work.
The report states this explicitly:

- `mode.kind = "offline"`
- `mode.model_quality_measured = false`
- `mode.offline_script = "oracle" | "noisy" | "empty" | "http-error" | "malformed"`

For real model quality, use the live mode described below. Live results carry
`mode.kind = "live"` and `mode.model_quality_measured = true`.

### Offline scripts

| Script | Stage-one behavior | Stage-two behavior | Purpose |
| --- | --- | --- | --- |
| `oracle` (default) | Defect diff: expected finding at the primary anchor. Fix diff: no findings. | Confirms candidates at acceptable anchors. | Happy-path CLI/scoring self-test. |
| `noisy` | Every run gets one unrelated candidate at a valid added line in addition to the expected finding on defect runs. | Confirms only candidates at acceptable defect anchors; refutes the noise. | With verification enabled, noise disappears. With `verify = false`, noise survives as 12 spurious defect findings plus 12 fix false alarms (precision 1/3, zero resolved cases). |
| `empty` | No findings from any run. | No verify request is made. | Missed-defect probe: recall 0, precision `null`. |
| `http-error` | Returns HTTP 503 for every request. | Not reached. | Operational-error probe; ordnung exits 2. |
| `malformed` | Returns 200 with non-JSON message content. | Not reached. | Invalid model-output probe; ordnung exits 2. |

The mock only binds `127.0.0.1` and records every request (stage, candidate
ids, payload keys, verdicts) for the report's `verification` section.

## Fixtures

[`cases.json`](cases.json) defines 12 synthetic defect/fix pairs (24 delivered
diffs), exceeding the required minimum of 10. Each case stores its defect diff
and its clean fix diff under [`fixtures/<id>/`](fixtures). Diffs are checked in
as real synthetic Git unified diffs; multi-file cases contain multiple file
sections in one supplied diff. No fixture is generated from local source files
at run time.

Every fix diff is the correct negative case for its pair: it must produce zero
LLM findings. Any LLM finding on a fix run is a **false alarm** and prevents
the case from being counted as resolved.

| Case ID | Language | Category | Files | Defect in `defect.diff` |
| --- | --- | --- | --- | --- |
| `ts-refund-missing-await` | TypeScript | async | 1 | `refundOrder` starts `gateway.refund(...)` without `await`; it resolves before capture and does not propagate rejection. |
| `ts-unit-contract-caller` | TypeScript | callers | 2 | `quoteTotal` returns a `Money` object; `chargeCheckout` still compares/adds it as a number. |
| `ts-shared-empty-cart` | TypeScript | state | 1 | `newCart()` returns one module-level object, leaking items between carts. |
| `js-profile-missing-await` | JavaScript | async | 2 | The handler does not await `loadProfile`; it reads fields from a Promise and bypasses its own `catch`. |
| `js-expire-holds-splice` | JavaScript | state | 1 | `splice` during a forward loop skips the next adjacent expired hold. |
| `js-free-shipping-boundary` | JavaScript | boundary | 1 | `>` instead of `>=` charges shipping at exactly the documented 50.00 EUR threshold. |
| `php-negative-refund` | PHP | boundary | 1 | `RefundService` checks only the upper bound; a negative amount reaches `credit()`. |
| `php-nullable-order-caller` | PHP | callers | 2 | `InvoiceService` indexes `$order[...]` although `OrderRepository::find()` returns `?array`. |
| `php-stale-coupon-discount` | PHP | state | 1 | The discount is computed once; items added later are not discounted. |
| `rs-reservation-overflow` | Rust | boundary | 1 | Unchecked `u32` multiplication wraps in release builds and panics in debug builds. |
| `rs-mutex-guard-across-await` | Rust | state | 1 | A `std::sync::MutexGuard` is held across `.await`; the future is not `Send` and failed appends leave mutated state. |
| `rs-ignored-ledger-result` | Rust | callers | 2 | `BillingService::settle` discards `Ledger::post(...)`'s `Result` and reports success. |

Coverage: TypeScript, JavaScript, PHP and Rust (3 cases each); async, callers,
shared/stale state, and boundary/business-logic defects; four multi-file diffs;
several cases list alternative acceptable line anchors.

Each manifest case records `defect.locations` (acceptable anchors with the
expected added source line), a scripted oracle rule/message for the offline
mock, and `negative_expectation: "no_llm_findings"` for its fix. The offline
oracle always emits its finding at the first listed location.

## How runs and configs are made

For each of the 12 cases the runner performs two real CLI invocations, in
order: the defect diff and the fix diff. The exact command shape is:

```sh
<ordnung> check --llm --config <temp-config.toml> --format json \
  --fail-on info --diff <fixture.diff>
```

The checked-in [`configs/benchmark.toml`](configs/benchmark.toml) is the base
policy. Before running, the benchmark writes a temporary copy in a temp
directory, with `configs/ORDNUNG.md` beside it (generic review guidance, not
case answers), and:

- disables every rule reported by `ordnung rules` (including rules added after
  this directory was written) in `[rules]`;
- replaces `[llm]` endpoint/model/auth placeholders with the loopback mock in
  offline mode or the approved custom endpoint in live mode;
- omits `verify` for `--verify default`, or emits exactly one
  `verify = true` / `verify = false` for `--verify on` / `--verify off`;
- never emits or permits `context_bytes`. `context_bytes` is a Git-review
  feature; this benchmark uses synthetic `--diff` input, so no Git repository,
  context excerpts or `context_bytes` setting is part of the benchmark. The
  runner rejects a template or override containing `context_bytes`.

No custom rules are defined. No `--repro` test is run.

### Two-stage AI review and `verify`

The benchmark targets the two-stage review flow: stage one searches for
candidates, and stage two independently verifies or refutes each candidate in
a fresh request. The mock classifies a request as stage two when the user
payload contains `candidates` (and answers with `{"verdicts": [...]}`);
otherwise it is stage one and receives `{"findings": [...]}`.

- `--verify default`: no `verify` key is written, so the binary's default
  applies (two-stage with `verify = true` in the current code base).
- `--verify on`: writes `verify = true`; this is a useful explicit choice when
  comparing configurations.
- `--verify off`: writes `verify = false`; only stage one runs.

`--verify on` and `--verify off` first probe the installed binary with a
config-only diff touching an unsupported file type. If the binary does not
accept the setting, the runner stops with a setup error and exit 2 rather than
silently running a different mode. In offline mode the `verification` section
reports exact stage-one and stage-two request counts from the loopback mock;
in live mode those counts are `null` because the CLI JSON report does not
expose transport calls and the benchmark does not guess.

## Metrics and matching policy

The report is machine-readable JSON (schema version 1). Headline fields live under
`metrics`:

- `expected_defects`: one expected defect per case.
- `true_positives`: expected defects matched by an LLM finding.
- `false_negatives`: `expected_defects - true_positives`.
- `spurious_llm_findings_on_defects`: extra LLM findings in defect runs.
- `false_alarms_on_fixes`: LLM findings in clean fix runs.
- `false_positives_total`: spurious defect findings plus fix false alarms.
- `precision`: `TP / (TP + FP)`, or `null` when there are no predictions at
  all. Undefined precision is never reported as 1.0.
- `recall`: `TP / expected_defects`.
- `f1`: harmonic mean when precision and recall are both defined.
- `defect_cases_caught`, `fix_cases_clean`, `resolved_cases`: a case is
  **resolved** only when its defect run was valid and caught the defect and its
  fix run was valid and produced no finding at all.
- `cases_with_false_alarms`, `unresolved_cases`: identify which clean fixes
  were flagged.
- `operational_errors`, `protocol_errors`, `policy_violations`, `runs_valid`:
  completeness counters; see below.
- `static_findings_seen`, `repro_findings_seen`, `llm_findings_seen`,
  `llm_findings_scored`: source accounting.

### One match per defect, localization only

Scoring is deliberately conservative and transparent:

1. Only findings with `source == "llm"` are AI claims.
2. A finding matches a defect only when `(path, line)` equals one of its
   acceptable anchors in `defect.locations` or `additional_defects[].locations`.
3. **At most one matching finding per defect.** Alternative anchors for the
   same defect cannot earn extra credit. A PR counts as resolved only when
   all independent defects match and its fix is clean. See the [schema and
   examples](multi-scoring.md).
4. Matching checks **position only** (`path_line_localization_only`). It does
   **not** check whether the finding text describes the intended defect:
   `semantic_agreement_checked` is `false`. A finding with unrelated text at
   the right anchor still counts as a match, and the report says so.
5. To make manual review possible, every case has a `manual_review` list and
   the report has `scoring.manual_review_entries_by_type`. Entries preserve the
   expected defect summary, oracle rule and message, observed rule, severity,
   message and suggestion, anchor kind (`primary` or `alternative`), match
   basis, and a reason such as `extra_finding_for_already_matched_defect`,
   `position_not_an_expected_anchor`, or `false_alarm_on_clean_fix`.

This means precision and recall are **localization-level** metrics. Treat
unusual matches as candidates for manual inspection using the preserved
texts; do not read a location match as proof of semantic agreement.

### Separation from static findings

- The rendered config sets every static rule to `off`; custom rules are not
  used.
- Only `source == "llm"` enters recall, precision, false alarms and resolved
  cases. Static and `repro` findings are reported under separate counters and
  never become true positives, even if they land on an expected anchor.
- In a real run, any static or `repro` finding is a `policy_violation` and
  invalidates that run and the whole report (exit 2); it is not quietly
  scored or dropped.
- Unit tests inject a static finding at an expected anchor to prove it is not
  a true positive. An integration test runs all 24 fixture diffs through the
  real CLI with the checked-in config and no `--llm`, expecting `[]`.

## Operational errors are not hidden

Exit codes of `ordnung check` are interpreted strictly under `--fail-on info`:
0 means an empty JSON finding array, 1 means one or more findings, and 2 is an
operational failure. For each run the benchmark also checks that stdout is
valid JSON, every finding has a valid schema and known `source`, the exit code
matches the finding count, and no static/repro finding appeared.

Any violation makes the run invalid and makes the whole report invalid:

- exit 2, timeout, or launch failure -> `operational_error`;
- invalid JSON/schema or exit/finding-count mismatch -> `protocol_error`;
- static or `repro` finding -> `policy_violation`.

For invalid reports, `status` is not `complete`, `metrics.valid` and
`metrics.complete` are `false`, the top-level `errors` array lists every failed
run with its exit code and message, and the process exits 2. Failed defect runs
do not count as caught; failed fix runs do not count as clean or resolved. The
benchmark does not require a nonzero exit code from a clean fix or a passing
exit code from a broken invocation. `--script http-error` and
`--script malformed` exercise these paths offline.

Quality gates are separate: `--min-recall RATE`, `--min-precision RATE` and
`--max-false-alarms N` only affect a complete report. A complete report that
misses a threshold exits 1 with `quality_gate.passed = false`; an invalid
report still exits 2, even if thresholds would otherwise be met.

### Benchmark exit codes

| Code | Meaning |
| --- | --- |
| `0` | Report complete and either no quality gate was requested or all requested thresholds passed. |
| `1` | Report complete, but at least one requested quality threshold failed. |
| `2` | Setup problem before runs, or an incomplete/invalid report (`operational_error`, `protocol_error`, or `policy_violation`). |

## Report contents and runtime

Top-level report sections:

| Key | Contents |
| --- | --- |
| `mode` | `offline`/`live`, whether model quality is actually measured, script/transport, interpretation note. |
| `ordnung` | Binary path, `--version` output, and the static rule IDs disabled in the rendered config. |
| `config` | Template path, public model settings (never the API key), `context_bytes_configured: false`, verify mode. |
| `verification` | Verify mode, binary support probe, stage observability, review/verify request counts or `null`, stage sequence counts. |
| `scoring` | Match basis (`path_line_localization_only`), `semantic_agreement_checked: false`, one-match-per-defect policy, manual-review entry counts. |
| `source_separation` | LLM-only scoring policy, disabled static rules, static/repro/LLM finding counts. |
| `metrics` | Validity/completeness flags, recall, precision, F1, false positives, false alarms, resolved cases, error counters. |
| `runtime` | Measured CLI wall-clock totals, median, p95 and max in seconds/milliseconds, plus total benchmark elapsed time. |
| `quality_gate` | Requested thresholds, pass/fail, failure reasons. |
| `breakdown` | The same counts grouped `by_language` and `by_category`. |
| `errors` | Every run error with case, variant, kind, exit code and message. |
| `cases` | Per-case expected anchors, both raw run records, outcome, and `manual_review` entries. |

Per-run timing wraps the real `ordnung` subprocess with a monotonic clock and
includes process startup and all model requests for that run. Mock-server
startup and report writing are excluded. Each run record contains `runtime_ms`,
`exit_code`, `findings`, `source_counts`, `stderr`, validity/error fields, and
(in offline mode) the loopback HTTP request records and stage sequence.

## Live benchmarks and local models

Offline mode never makes an external request. To evaluate a real model, pass
`--live` and explicit runtime approval. Without `--approve-external-api`, live
mode refuses to start before any fixture is sent:

```sh
python3 benchmarks/benchmark.py \
  --ordnung "$(command -v ordnung)" \
  --live --approve-external-api \
  --base-url https://model.example/v1 \
  --model my-review-model \
  --api-key-env MY_MODEL_API_KEY \
  --verify on \
  --report benchmarks/results/live.json
```

Requirements and safeguards:

- `--live` and `--approve-external-api` are both required. In an interactive
  terminal the runner also asks for the word `APPROVE` before starting.
- `--base-url` must be `https://`, or plain `http://` only for
  `localhost`/`127.0.0.1`/`[::1]`. Embedded credentials, query strings and
  fragments are rejected. `--model` is required.
- `--api-key-env` names the environment variable that `ordnung` reads. It
  defaults to `ORDNUNG_API_KEY`. For a loopback endpoint without auth, pass
  `--api-key-env ""`. The benchmark checks that the named variable is set but
  never prints or stores its value.
- The model must be an OpenAI-compatible Chat Completions endpoint. Provision
  and start it separately. Live mode keeps `require_complete = true` from the
  benchmark policy so truncated input, incomplete responses or invalid
  findings become operational errors. Optional `--max-input-bytes`,
  `--max-output-tokens` and `--timeout-seconds` override the template limits.
- `--verify on|off` works as in offline mode. In live mode, request counts and
  stage sequences are reported as `null` because the CLI does not expose them.
- `--script` is offline-only. `--context-bytes` is intentionally not available:
  `context_bytes` is Git-only and all fixtures are synthetic diffs.

### Local model benchmark invocation

For a model served locally on an OpenAI-compatible port (for example Ollama,
vLLM, llama.cpp server or LM Studio), run:

```sh
python3 benchmarks/benchmark.py \
  --ordnung "$(command -v ordnung)" \
  --live --approve-external-api \
  --base-url http://127.0.0.1:11434/v1 \
  --model qwen2.5-coder:7b \
  --api-key-env "" \
  --verify on \
  --report benchmarks/results/local-model.json
```

This contacts only the loopback model endpoint you name, and only after the
explicit approval flag (and the interactive `APPROVE` confirmation when stdin
is a TTY). Adjust the URL, model name and verify mode to your local server.
For a first smoke test, add `--case ts-refund-missing-await` and use
`--report -` to print JSON. Inspect `metrics`, `verification`, `runtime` and
each case's `manual_review` entries; remember that matches are localization
only and do not by themselves prove the finding text is semantically correct.

## CI usage

The benchmark is deterministic offline. A typical CI step builds the binary
and runs:

```sh
python3 benchmarks/benchmark.py \
  --ordnung target/debug/ordnung \
  --verify on \
  --min-recall 1.0 \
  --min-precision 1.0 \
  --max-false-alarms 0 \
  --report benchmarks/results/offline.json

python3 -m unittest discover -s benchmarks -p 'test_*.py'
```

The oracle run is expected to pass those gates; it proves the CLI path and
harness, not model quality. Keep live model benchmarks out of untrusted pull
request jobs: they send fixture contents to the configured endpoint and
require explicit approval. For live CI runs, provide the endpoint, model and
key environment variable in a protected job that passes
`--approve-external-api` deliberately, and choose thresholds from the report
rather than from the offline oracle.

## Adding a fixture or changing the schema

1. Add `fixtures/<case-id>/defect.diff` and `fix.diff` as synthetic unified
   diffs with added lines only where needed for the review.
2. Add the case to `cases.json`: `id`, `title`, `language`, `category`,
   `tags`, `multi_file`, `files`, both diff paths, `defect.summary`,
   `defect.locations` (each with `path`, `line`, and the expected added `code`
   line as a substring), `defect.oracle` (`severity`, `rule`, `message`,
   optional `suggestion`), `fix_summary`, and
   `negative_expectation: "no_llm_findings"`.
3. Ensure the fix diff is actually clean under the benchmark's generic review
   standards.
4. Run the unit tests. Manifest validation fails if an anchor is not an added
   line in `defect.diff`, if `code` does not occur on that line, if fewer than
   10 pairs exist, or if defect/fix diffs are identical. If `ordnung rules`
   gains a new rule, the runner disables it automatically in the rendered
   config; update `configs/benchmark.toml` too so the checked-in static test
   stays in sync.

## Files

| Path | Purpose |
| --- | --- |
| `benchmark.py` | CLI runner: manifest validation, config rendering, real `ordnung` execution, scoring, report, live approval gate. |
| `scoring.py` | Pure scoring/matching/aggregation/runtime helpers, stdlib only. |
| `mock_api.py` | Loopback-only scripted OpenAI-compatible endpoint for review and verify stages. |
| `cases.json` | Machine-readable manifest and ground truth for 12 defect/fix pairs. |
| `fixtures/` | 24 delivered synthetic unified diffs (defect and fix per case). |
| `configs/benchmark.toml` | Base benchmark policy with static rules off and placeholder `[llm]` settings. |
| `configs/ORDNUNG.md` | Generic review standards passed to the model. |
| `test_benchmark.py` | Offline unit tests, loopback mock tests and real-CLI integration tests. |
| `results/offline.json` | Locally generated output of the offline oracle run. |
