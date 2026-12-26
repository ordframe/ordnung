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
```

The pipeline tests run the shell steps from the example workflows in temporary local repositories. They do not publish comments or contact GitHub or GitLab. An optional Docker smoke test requires an isolated runner with a preloaded Node image:

```sh
export ORDNUNG_NODE_IMAGE="$(docker image inspect node:22-bookworm --format '{{index .RepoDigests 0}}')"
cargo test --locked --test repro real_docker_smoke -- --ignored --exact
```

## Pull requests

Keep changes focused. For a new rule, include a real finding, a clean counterexample and tests that check the reported file and line. For a CI change, check both failing and fixed revisions. Preserve the exit-code contract and keep offline review independent of the network. Update the examples and documentation when behavior changes.
