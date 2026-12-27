![ordnung — Code review in Rust](assets/hero.svg)

[![CI](https://github.com/ordframe/ordnung/actions/workflows/test.yml/badge.svg?branch=main)](https://github.com/ordframe/ordnung/actions/workflows/test.yml)
[![Release](https://img.shields.io/github/v/release/ordframe/ordnung)](https://github.com/ordframe/ordnung/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
· [Deutsch](README.de.md)

**Review the code you changed, not the backlog you inherited.** Ordnung checks added lines in Git diffs for TypeScript, JavaScript, Rust and PHP. Run the same checks before a commit, on a GitHub pull request or in a GitLab merge request.

The built-in checks run offline. No account, API key, Docker daemon or configuration file is required. Ordnung reports findings without editing your source files. Human-readable messages and the HTML report are currently in German; rule IDs and JSON fields are in English.

**Developing on this branch:** [two-pass AI review](#ai-review-and-verification), [automatic test selection](#verify-a-fix-with-a-regression-test) and the [model benchmark](benchmarks/) require a build of this checkout. Install it with `cargo install --locked --path .` from the repository root. The `v0.1.1` downloads below predate these features.

## Install

Download a binary from [GitHub Releases](https://github.com/ordframe/ordnung/releases), verify the archive against `SHA256SUMS`, extract it and put `ordnung` on your `PATH`. Use a recent Git with `--no-lazy-fetch` support for repository checks.

| Platform | Archive suffix |
| --- | --- |
| Linux x86-64 (glibc) | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin.tar.gz` |
| macOS Intel | `x86_64-apple-darwin.tar.gz` |
| Windows x86-64 | `x86_64-pc-windows-msvc.zip` |

For example, on **Linux x86-64** with the GitHub CLI installed:

```sh
gh release download v0.1.1 -R ordframe/ordnung -p '*x86_64-unknown-linux-gnu.tar.gz' -p SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS &&
  tar -xzf ordnung-0.1.1-x86_64-unknown-linux-gnu.tar.gz ordnung &&
  install -Dm755 ordnung "$HOME/.local/bin/ordnung"
"$HOME/.local/bin/ordnung" --version
```

Or build from the tagged source with Rust 1.96 or newer and a C toolchain:

```sh
cargo install --locked --git https://github.com/ordframe/ordnung.git --tag v0.1.1 ordnung
ordnung --version
```

## Your first review

From the root of your Git repository:

```sh
ordnung check                       # staged + unstaged changes against HEAD
ordnung check --staged              # only what the next commit would contain
ordnung check --base origin/main    # merge base of origin/main and HEAD → HEAD
ordnung check --format html -o review.html
```

Stage new files with `git add` first. Before the first commit, Ordnung compares tracked changes against an empty tree. For branch reviews, fetch the base and its history first.

**Try it without a repository.** This example intentionally reports `js.no-debugger` on line 1 of `demo.js` and exits with status **1**:

```sh
ordnung check --diff - --format json <<'PATCH'
diff --git a/demo.js b/demo.js
--- a/demo.js
+++ b/demo.js
@@ -0,0 +1 @@
+debugger;
PATCH
```

Remove `debugger;` in your code and rerun the same check. If you used `--staged`, stage the fix first. For a larger example, clone this repository and run `ordnung check --diff examples/demo.diff --format html -o review.html`. Open the self-contained report in a browser.

| Exit code | Meaning |
| --- | --- |
| `0` | No findings at or above the selected threshold. Lower-severity findings may still be present. |
| `1` | At least one finding meets the threshold. |
| `2` | The review could not complete. Check stderr; do not treat an empty report as a pass. |

Use `--fail-on info`, `--fail-on warning` or `--fail-on error` (default). Output formats are `text`, `json`, `html`, `github` and `gitlab`. Use `-o PATH` to write the report instead of printing it.

## What gets checked

| Language | Examples |
| --- | --- |
| JavaScript and TypeScript | `debugger` statements, console access, `var`, dynamic evaluation, loose equality |
| TypeScript | Explicit `any`, `@ts-ignore` and `@ts-nocheck` |
| Rust | `unwrap()`, `dbg!`, TODO markers, `unsafe`, panic macros |
| PHP | Debug calls, `eval`, loose equality, error suppression, `create_function` |

Run `ordnung rules` for the complete list of rule IDs. JavaScript and TypeScript checks use the Oxc parser, with a token-based fallback for incomplete diff fragments. For ambiguous template literals, Git reviews can consult the target file locally. Rust and PHP checks are heuristic. No mode replaces type checking, application tests or human review.

Supported extensions: `.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`, `.tsx`, `.mts`, `.cts`, `.rs`, `.php`. Deletion-only changes are not reviewed. `--diff` accepts UTF-8 Git unified patches with `diff --git` headers up to 32 MiB. A supplied patch cannot reveal files omitted by its producer.

## Team rules

Run `ordnung init` to create [`.ordnung.toml`](examples/ordnung.toml) and [`ORDNUNG.md`](examples/ORDNUNG.md) without overwriting existing files. The TOML file controls local checks; `ORDNUNG.md` supplies project guidance for optional AI review.

```toml
fail_on = "warning"

[rules]
"ts.no-explicit-any" = "error"
"js.no-console" = "off"
"rust.no-unwrap" = "warning"

[[custom]]
id = "team.no-direct-fetch"
files = "src/**/*.ts"
pattern = '\bfetch\s*\('
severity = "warning"
message = "Use the shared HTTP client."
suggestion = "The shared client applies the project timeout and retry policy."
```

Custom rules match raw added lines, including comments and strings, in supported files. Setting `exclude` replaces the default exclusions. The CLI threshold takes precedence over `fail_on`.

For a local pre-commit hook, add `ordnung check --staged --fail-on warning` to your existing hook. A hook is a convenience; enforce required checks in CI.

## GitHub Actions

Save this as `.github/workflows/ordnung.yml`. The composite action builds the reviewer from its own release, not from the pull request. For production, replace `v0.1.1` with the reviewed, full commit SHA.

```yaml
name: Ordnung
on: pull_request
permissions:
  contents: read
jobs:
  review:
    runs-on: ubuntu-latest
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          fetch-depth: 0
          persist-credentials: false
      - uses: ordframe/ordnung@v0.1.1
        with:
          base: ${{ github.event.pull_request.base.sha }}
          head: ${{ github.event.pull_request.head.sha }}
          fail-on: warning
```

The `head` input keeps synthetic merge commits out of the review. The action emits file and line annotations. If your isolated runner already has Ordnung installed, use the [preinstalled binary workflow](examples/github.yml) instead.

## GitLab CI

Copy the [GitLab jobs](examples/gitlab.yml) into `.gitlab-ci.yml`. Use an isolated Bash runner with a trusted, preinstalled `ordnung` binary and full Git history. The MR job uploads a GitLab Code Quality report even when findings fail the check.

- **Merged results and merge trains:** the job requires both branch SHAs. It checks the source branch, not the synthetic merge commit, using rules from the target branch.
- **Detached MRs:** policy comes from a trusted `ORDNUNG_POLICY_REF` if configured, then the target SHA if available, otherwise the merge base. The last fallback may lack recent policy updates.
- **Default branch:** the optional baseline job emits `[]`. Comparing a full-project baseline against added lines alone would make unrelated issues appear fixed.

For either provider, `--base` reads rules from the base commit, not the proposed changes. `--head` selects the exact revision to review. `--policy-ref` selects a separate trusted policy commit. Both require `--base`. An explicit `--config` takes precedence. Protect the workflow definition itself against untrusted changes.

**Want a single updated PR or MR comment?** The optional [comment publisher](tools/README.md) links findings to source lines and marks the review resolved after a clean rerun. It defaults to an offline preview. Publish only from a protected job that recomputes its own report for a verified head SHA. Never give a pull request a write token.

## AI review and verification

Run `ordnung check --staged --llm` to look for behavior changes that don't match a lint rule. For example, a calculation can type-check and still charge the wrong amount. Write the expected behavior in a trusted `ORDNUNG.md` and specify edge cases, units and rounding rules.

1. **Find candidates.** An OpenAI-compatible Chat Completions model reviews the added lines together, looking for logic errors, changed contracts and regressions.
2. **Challenge the findings.** If the first pass finds candidates, a fresh request checks them against the evidence. Only confirmed AI findings enter the report. This second opinion is not an executable proof. The same model can repeat its own mistakes.
3. **Run an independent check.** With `--base` and `--test-plan`, selected trusted tests exercise the base and head in separate containers. The model cannot supply shell commands. On a new commit, rerun with the new head; the previous result is not reused.

The [example configuration](examples/ordnung.toml) uses `ORDNUNG_API_KEY`. For a locally hosted model, replace its `[llm]` section, for example:

```toml
[llm]
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5-coder:7b"
api_key_env = ""
max_input_bytes = 24000
max_output_tokens = 1200
timeout_seconds = 60
require_complete = true
verify = true
context_bytes = 4096
```

Provision the model separately. Use `reasoning = true` for endpoints that require `max_completion_tokens` instead of `max_tokens` and no fixed temperature. The input budget is shared across files; it is not a spending limit. `require_complete = true` returns exit code 2 if the input would be shortened, the model does not finish normally or invalid findings are discarded. Local findings remain available.

**Privacy and cost:** AI review sends paths, added lines and guidance to the configured endpoint. With verification enabled (default), candidate findings can also be sent in a second request; set `verify = false` for one pass. Each request has its own budget. `context_bytes` defaults to `0`. A positive value also permits sending bounded excerpts of unchanged code, including relevant definitions, callers and tests from the Git target under review. This is a heuristic search, not a complete call graph. A supplied `--diff` never reads additional project source. Redaction is best effort; inspect the policy, exclusions, code and endpoint before sending.

**CI:** In a protected job, set the composite action's `llm-config` and `test-plan` inputs, or GitLab's `ORDNUNG_LLM_CONFIG` and `ORDNUNG_TEST_PLAN`, to trusted absolute paths outside the checkout. The config replaces the entire policy, not only the model settings. Pin the action to a commit that includes these inputs. Never give secrets to a PR-controlled workflow or endpoint. Keep credentialed review and untrusted code execution on separate runners. Empty inputs retain offline behavior.

```sh
ordnung check --base origin/main --head HEAD --llm --config /trusted/ordnung.toml
ordnung check --base origin/main --head HEAD --test-plan /trusted/checkout-tests
```

See the [AI benchmark](benchmarks/) to measure your chosen model on synthetic bug/fix pairs. A green mock-server test checks the integration, not the model's accuracy.

### Reviewing larger pull requests

Follow-up reports are limited to text or HTML. JSON, GitHub and GitLab require a complete scope so publishing an empty partial review cannot accidentally resolve old findings.

On Chat Completions providers that accept `reasoning_effort`, set the two
stages independently. For example, with [DeepSeek thinking mode](https://api-docs.deepseek.com/guides/thinking_mode):

```toml
[llm]
base_url = "https://api.deepseek.com"
model = "deepseek-flash"
api_key_env = "DEEPSEEK_API_KEY"
verify = true
review_effort = "high"
verify_effort = "max"
timeout_seconds = 180
max_output_tokens = 8192
require_complete = true
```

Each effort accepts `low`, `high` or `max`. Omitting either leaves that
stage at the provider default. These settings omit `temperature`; they do
not switch the output limit to `max_completion_tokens`. Reserve room for
reasoning tokens and monitor latency and cost. The API example is separate
from the [OpenCode Go benchmark](benchmarks/), which uses model variants.

For stricter verification set `[llm]` options `verify = true`,
`require_complete = true` and `require_evidence = true`. Each confirmed
primary finding then needs a structured `evidence` object describing the
trigger, contract, impact and counterargument. A missing required object
fails the review (exit 2). The fields are not published. This checks the
form of the model's justification, not its truth; use regression tests to
check the behavior. The evidence requirement is off by default.

Evidence needs more output space, especially with several findings. Set
`verify_max_output_tokens = 4800`, for example, to raise only the verifier's
limit. Otherwise it inherits `max_output_tokens`. A higher limit can
increase cost. With evidence required, a missing verdict fails the review
even if `require_complete` is off.

- **Second model:** Set `verify_model` in `[llm]` to use a different model served by the **same endpoint**, with the same credentials and request settings. For example, on a compatible DeepSeek endpoint use `model = "deepseek-flash"` and `verify_model = "deepseek-v4-pro"`. Omit the latter to reuse the first model. A verifier may reject speculation or mark duplicate explanations of a single failure. JSON labels AI findings with `verification: "confirmed"` or `"unverified"` (one pass). Neither value means a test reproduced the bug.
- **Fast follow-up:** `ordnung check --base origin/main --head HEAD --llm --llm-since "$PREVIOUS_HEAD"` limits AI review to PR files touched since a previously reviewed ancestor. It still examines all current PR additions in those files. Static checks and trusted tests retain the full scope. No previous results are loaded. Context may still include unchanged callers. After a rebase use a full review. **Never use a follow-up to replace a full PR comment, close findings, or approve a merge.**
- **Independent work:** `--llm-jobs 2` splits files in diff order into two concurrent groups (1–4, default 1). Each group has separate input and output limits; context and instructions may be repeated. Four groups can make eight requests. This can miss cross-group interactions, so keep one group for interdependent changes. Failure in any group returns exit 2 without dropping completed groups.
- **Project feedback:** Record a confirmed exception as a narrow contract with an example in a reviewed `ORDNUNG.md`, and keep a regression test for the counterexample. An AI response never edits the trusted policy.

For path-specific feedback add a `[[review_note]]` to the trusted TOML. It is included in both model passes for groups containing a matching file, subject to the normal redaction and input budget. Include the scope in the text, since a group may contain other files. This is guidance, not a suppression rule or model training.

```toml
[[review_note]]
files = "src/checkout/**"
contract = "Checkout shipping uses the subtotal after discounts. A 51 EUR cart with a 2 EUR coupon is below the 50 EUR threshold."
```

## Verify a fix with a regression test

Use `--test-plan /trusted/checkout-tests` with `--base` to select tests from a reviewed directory instead of naming each file. Selection considers Git changes including deletions, both sides of renames and non-code paths, independently of lint exclusions. See the [API and browser examples](examples/e2e/README.md).

Inside a trusted test definition, `rules = ["ai.missing-await"]` gives that result priority next to matching findings on the covered paths. Model output never selects a test or changes the command. Even a matching rule and a failing test do not establish that the finding caused the regression.

Add `--require-tests` to return exit code 2 if the plan selects no tests (`require-tests: 'true'` in the action or `ORDNUNG_REQUIRE_TESTS=true` in GitLab). This requires at least one match, not coverage of every changed path. A matching test on the same path does not prove that a particular AI finding caused the failure. A pass on both revisions does not establish that a bug was fixed.

`--repro` runs the same trusted test against the merge base and the reviewed commit using Docker. Use a disposable runner without credentials. Preload a reviewed, digest-pinned image, adapt [the example test](examples/repro.toml) and keep it **outside** the checkout.

```sh
ordnung check --base origin/main --repro /trusted/add-zero.toml
```

| Base → reviewed commit | Interpretation |
| --- | --- |
| Fail → pass | Fix confirmed by a repeat run |
| Pass → fail | Regression confirmed by a repeat run |
| Fail → fail | Still reproducible |
| Pass → pass | Not reproduced; no proof of a fix |

The test must end stdout with `ORDNUNG:PASS` and exit 0, or `ORDNUNG:FAIL` and exit 42 for the specific failure being tested. Unexpected results, timeouts and inconsistent reruns are operational errors. Reproduction uses the entire tracked tree, including excluded files, without network, host mounts or image pulls. Symlinks and submodules are unsupported. Limits per run: 64 MiB snapshot, 512 MiB RAM, one CPU and a 1–300 second timeout.

## Development

See [Contributing](CONTRIBUTING.md) for setup and tests. Report security issues [privately](SECURITY.md). Released under the [MIT License](LICENSE).
