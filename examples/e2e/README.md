# Test plans and isolated API/browser E2E examples

`--test-plan DIR` selects trusted regression tests for the files touched by a
review and runs each selected test against the **merge base** and the
**reviewed head** in fresh Docker containers. This directory is an example of a
complete external test plan with two real end-to-end tests:

| File | Purpose |
| --- | --- |
| `plan.toml` | Manifest listing the specs that belong to the plan. |
| `api.toml` | Starts a Node HTTP server on `127.0.0.1` inside the container and exercises it over HTTP. |
| `browser.toml` | Starts a local Node server and drives headless Chromium against it inside the container. |

Keep test plans **outside the Git checkout**, under the same trust as CI
configuration. Ordnung rejects plan directories inside the worktree, symlinked
plan files and relative paths that leave the plan directory.

> The examples contain image placeholders instead of real digests. Do not run
> them unchanged: copy the directory to a trusted location outside the
> repository and replace the placeholders with preloaded, digest-pinned images.

```sh
mkdir -p /trusted/e2e
cp examples/e2e/plan.toml examples/e2e/api.toml examples/e2e/browser.toml /trusted/e2e/
# edit the two `image = "...@sha256:..."` lines in /trusted/e2e/*.toml
ordnung check --base origin/main --test-plan /trusted/e2e
```

`--test-plan` can be combined with explicit `--repro FILE` specs and with
`--head SHA`; the same merge-base-to-reviewed-head comparison is used for
every test. The reviewed head is the explicit `--head` commit if given,
otherwise `HEAD`.

## Test plan format

`DIR/plan.toml`:

```toml
version = 1
tests = ["api.toml", "browser.toml"]
```

Each entry is a relative `.toml` path inside `DIR`. Every referenced file is a
normal reproduction spec (see `examples/repro.toml` for the plain form) with
two additions: a non-empty `paths` array of repository-relative glob patterns
that says which changed paths this regression test covers, and an optional
`rules` array for explicit AI-rule correlation.

```toml
id = "api-add-zero"          # unique, [A-Za-z0-9._-], max. 64 characters
path = "src/calc.js"         # optional report location of the result
paths = ["src/calc.js", "src/api/**"]   # required in a test plan
rules = ["ai.some-rule"]     # optional: explicit AI rule assignments (see below)
image = "node@sha256:<64 lowercase hex>" # digest-pinned, must already exist locally
timeout_seconds = 30         # 1..=300
script = '''...'''           # trusted shell script, run only inside the container
```

### Selection

A test is selected when at least one of its `paths` globs matches at least one
**changed path** between merge base and reviewed head, including deleted
files. Deletions have no reviewable diff entry, so callers pass the complete
changed-path list separately.

Selection is independent of the model: static findings, AI findings and
reproduction results never select tests and can never widen the changed-path
scope. Model messages, suggestions, `rules` and any code or commands in model
output are never interpreted, interpolated into a script or executed. Test
execution depends only on trusted specs and changed paths.

Glob rules:

* `*` and `?` never cross `/`; `**` matches whole directory levels.
  `src/*.ts` matches `src/a.ts` but not `src/deep/a.ts`; `src/**/*.ts` matches
  both.
* Patterns must be relative, non-empty, at most 256 bytes, use `/` as separator
  and must not contain `.`/`..` segments, backslashes, control characters, a
  leading `/` or a leading `!`. Syntax is validated with `globset`.
* Matching is case-sensitive and happens purely in memory. No repository file
  is opened to evaluate a pattern, and selection itself never starts Docker or
  runs a script.

The result is deterministic: selected specs are returned once each as
canonical paths, in manifest order. If nothing matches, no test runs. Passing
the same spec both via `--test-plan` and `--repro` runs it only once; two
different specs with the same `id` are rejected.

### Limits and trust boundary

| Limit | Value |
| --- | --- |
| Tests per plan | 64 |
| Patterns per test | 32 |
| Patterns across the plan | 512 |
| Explicit AI rules per test | 16 |
| Explicit AI rules across the plan | 256 |
| Explicit rule ID length | 128 bytes |
| Plan manifest / single spec size | 32 KiB each |
| Distinct affected paths considered | 4096 |
| Repository path length | 4096 bytes |
| Pattern length | 256 bytes |
| Spec timeout | 1–300 seconds |
| Global container time per `compare` call | 600 seconds |

The global budget bounds a whole test-plan run to ten minutes instead of
`tests × repeats × spec timeout`. Each individual container timeout is clamped
to the remaining whole seconds of that budget. Once the budget is exhausted,
no further container is started; affected tests are reported as
`Nicht überprüfbar: Gesamtzeitlimit ...` and the run exits with code `2`
together with the results that finished in time.

All listed specs are validated when the plan is loaded, even if they are not
selected; a broken trusted plan is a configuration error, not a silent skip.
Plan entries and `paths` must be regular files; symlinks anywhere in the plan
path, duplicate manifest entries, duplicate spec IDs, missing files and
oversized files are rejected with an explicit error.

### Every run is verified again

Nothing is cached between invocations. Each `ordnung check` run:

1. re-reads `plan.toml` and the specs,
2. re-selects tests from the current changed paths only,
3. re-archives the merge base and the reviewed commit from Git objects,
4. starts fresh containers for each selected test within the global 600-second
   budget (no checkout, no dirty worktree state), and
5. repeats both runs in fresh containers before reporting a fix or regression
   when the two results differ. Inconsistent repeats are an operational error.

Docker is run with `--pull=never`, `--network=none`, a read-only root
filesystem, user `65534:65534`, all capabilities dropped,
`no-new-privileges`, 512 MiB memory, one CPU, a 128 PID limit and only
`/work`, `/tmp` and `/dev/shm` as small writable tmpfs mounts. There are no
host mounts, no published ports and no environment injection. The repository
archive is fed over stdin and unpacked inside `/work`.

A test must end its stdout with `ORDNUNG:PASS` and exit `0`, or end with
`ORDNUNG:FAIL` and exit `42` for the specific failure under test. Anything else
is an operational error: a missing or non-executable `docker`, a missing local
image (Docker exit code `125`, hint included), a timeout, excessive output or
inconsistent reruns are reported as `Nicht überprüfbar: ...` with exit code
`2`, never as a pass or fail verdict.

## Real API and browser E2E examples

Both examples run **entirely inside one container**:

* API (`api.toml`): Node loads `src/calc.js`, starts an HTTP server on
  `127.0.0.1` with an ephemeral port and fetches `/add?a=0&b=0` with the
  built-in `fetch`. This exercises real TCP loopback and HTTP parsing, not a
  mocked function call.
* Browser (`browser.toml`): Node serves an HTML page plus a JSON endpoint on
  `127.0.0.1:18080`. Headless Chromium loads the page, executes its script,
  fetches the endpoint and updates the DOM. The DOM snapshot is inspected for
  `data-result="ok"` (pass), `data-result="null"` (the tested failure) or an
  unexpected result (operational error).

`--network=none` still provides a loopback interface in the container's own
network namespace. That is what these tests use; they cannot reach localhost
services on the host, other containers, the Docker network or the internet.
Nothing is published to the host.

Image requirements:

* API example: any Node.js 18+ image (`node:22-bookworm` works).
* Browser example: an image with Node.js 18+ and Chromium, for example a
  digest-pinned `mcr.microsoft.com/playwright` image. The script looks for
  `headless_shell`/`chrome` in the Playwright `/ms-playwright` layout and for
  `chromium`, `chromium-browser` or `google-chrome` in common system paths.
  Chromium runs with `--no-sandbox --disable-gpu --disable-dev-shm-usage` and a
  profile under `/tmp`, because the container root filesystem is read-only and
  the process runs unprivileged. Allow up to 120 seconds for the browser test
  on a cold runner.

The host needs Docker with both images already pulled. Prefer a disposable
runner without credentials; test scripts are trusted code and run with the
container's network namespace, but the container is still isolated from the
host and external network.

### Optional real-Docker tests

These tests are ignored by default and run the example scripts in real
containers against a deliberately broken base commit and a fixed head commit.
Each prints the usual `Behoben laut Test` result on success.

```sh
# API E2E (Node image)
export ORDNUNG_NODE_IMAGE="$(docker image inspect node:22-bookworm --format '{{index .RepoDigests 0}}')"
cargo test --locked --test repro real_docker_api_e2e -- --ignored --exact

# Browser E2E (Playwright or another Chromium + Node image, pinned by digest)
export ORDNUNG_BROWSER_IMAGE="mcr.microsoft.com/playwright@sha256:<preinstalled digest>"
cargo test --locked --test repro real_docker_browser_e2e -- --ignored --exact

# Existing plain Node smoke test
cargo test --locked --test repro real_docker_smoke -- --ignored --exact
```

Both variables must contain a full digest-pinned reference. The existing
`real_docker_smoke` test keeps using `ORDNUNG_NODE_IMAGE`.

## Assigning results to AI findings

Reproduction results stay separate `source = "repro"` findings with rules
`repro.<id>` and the usual unchanged verdict message plus the 12-character
`Test-ID` identifying image and script. Coverage patterns and `rules` are
**not** written into findings or reports: they stay in a structured internal
comparison result, so the default serialized `Finding` looks exactly as before
and no path globs or rule lists leak into user-facing output.

Before `compare` returns, each AI finding (`source = "llm"`) gets at most
**two** short hints. Two kinds are distinguished:

* **Explicit assignment** (`rules`): the trusted spec lists the finding's exact
  AI rule (for example `ai.missing-await`) in `rules` **and** its `paths` (or
  explicit result `path` for plain specs without `paths`) cover the finding's
  file path. The hint starts with
  `Hinweis: Ausdrücklich zugeordneter Regressionstest repro.<id> für Regel ai.<rule>`
  and states that the assignment comes from the trusted rule-and-path data in
  the test plan, that it proves neither cause nor reproduction of this AI
  finding, and that even a regression is not causal proof.
* **Path-only hint** (no explicit assignment): the path matches, but the rule
  is not listed (specs without `rules` keep their previous behavior). The hint
  starts with `Hinweis: Pfadbezogener Regressionstest repro.<id>` and states
  `Kein Beleg für Ursache oder Reproduktion genau dieses KI-Befunds; Zuordnung nur über den Dateipfad. Auch eine Regression ist kein Kausalnachweis.`

Explicit assignments are always mentioned before path-only hints, regardless
of spec order, and fill the two-hint budget first. Results whose rule and path
do not both match produce no explicit hint (a different rule with a matching
path can still produce a path-only hint). If more than two results match, the
message notes how many tests exist without listing them. Hints are
deduplicated only within one `correlate` call using local state; the model
finding's existing message is never searched for hint markers, so model text
that imitates a hint prefix or note cannot suppress real test hints. Static
findings and non-matching AI findings are left unchanged,
setup errors (`repro.setup`) are never linked, and the wording never claims
that a passing or failing test proves, causes or reproduces a specific AI
finding. Correlation is a navigation aid, not a causal claim. Each trusted
glob is compiled once per correlation, and the hint step is part of
`compare(paths, pair, &mut findings)`, which annotates the AI findings passed
by the caller before returning the reproduction findings.

### Rule assignment validation

`rules` is optional and may be empty. Each entry must start with `ai.`, be at
most 128 bytes, and continue with an ASCII letter or digit followed by ASCII
letters, digits, `.`, `_` or `-`, ending in a letter or digit. Entries must be
unique within a spec; at most 16 per test and 256 across a plan. Wrong types,
unknown fields, malformed or duplicate rules fail plan loading before any
container starts. Rules only affect hint wording; they never select, schedule
or skip a test.
