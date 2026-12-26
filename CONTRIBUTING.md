# Contributing to Ordnung

For a false positive or missed finding, please include a **minimal, redacted Git diff**, the rule ID, expected result, `ordnung --version`, `git --version` and your OS. For a CI-only issue, mention the provider, event type and checkout depth. Do not post private source, tokens or sensitive reports. Use [private reporting](SECURITY.md) for security issues.

## Local setup

Install current stable Rust with rustfmt and Clippy, a C toolchain, recent Git with `--no-lazy-fetch`, Python 3, Bash, and either Ruby or PyYAML. From the repository root:

```sh
cargo build --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tools -p 'test_*.py'
python3 tests/ci/test_ci_pipelines.py
python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung --verify on
```

When modifying the [production scenarios](benchmarks/production/), run
`python3 benchmarks/production/tools/build_suite.py --check`,
`python3 benchmarks/production/checks/run_checks.py` and
`python3 benchmarks/production/tools/check_isolation.py` on a trusted
checkout. These commands exercise synthetic code on the host. A two-bug
scenario should have a targeted check for each bug that still passes when
only the other bug is present. CI uses Node 24, PHP with PDO SQLite and stable Rust.

The pipeline tests run the shell steps from the example workflows in temporary local repositories. They use a loopback model double, check revisions before and after a fix, and never publish comments or contact GitHub or GitLab. Set `CHROME_BIN` to a Chrome/Chromium executable for the HTML report test if it is not detected. Use the separate [model benchmark](benchmarks/) to measure the quality of actual AI findings. Never use private diffs as benchmark fixtures.

An optional Docker smoke test requires an isolated runner with a preloaded Node image:

```sh
export ORDNUNG_NODE_IMAGE="$(docker image inspect node:22-bookworm --format '{{index .RepoDigests 0}}')"
cargo test --locked --test repro real_docker_smoke -- --ignored --exact
cargo test --locked --test repro real_docker_api_e2e -- --ignored --exact
```

## Pull requests

Keep changes focused. For a new rule, include a real finding, a clean counterexample and tests that check the reported file and line. For a CI change, check both failing and fixed revisions. Preserve the exit-code contract and keep offline review independent of the network. Update the examples and documentation when behavior changes.
