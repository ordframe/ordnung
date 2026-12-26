#![cfg(unix)]
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU32, Ordering},
};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const FAULTY: &str = "exports.add = (a, b) => (a + b) || null; // FAULTY\n";
const CORRECT: &str = "exports.add = (a, b) => a + b;\n";

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ordnung"))
}

fn git(dir: &Path, args: &[&str]) {
    git_result(dir, args);
}

fn git_text(dir: &Path, args: &[&str]) -> String {
    let out = git_result(dir, args);
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn git_result(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Tests",
            "-c",
            "user.email=tests@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn commit_calc(dir: &Path, faulty: bool) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/calc.js"),
        if faulty { FAULTY } else { CORRECT },
    )
    .unwrap();
    git(dir, &["add", "src/calc.js"]);
    git(
        dir,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            if faulty { "faulty" } else { "correct" },
        ],
    );
}

/// A two-commit repository plus a trusted directory outside it.
/// Everything the CLI is asked to trust (TOML and fake docker) lives outside
/// the repository, like a policy file mounted by CI.
struct Sandbox {
    root: PathBuf,
    repo: PathBuf,
    bin: PathBuf,
    toml: PathBuf,
    sentinel: PathBuf,
    calls: PathBuf,
}

impl Sandbox {
    fn new(base_faulty: bool, head_faulty: bool) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let root = env::temp_dir().join(format!("ordnung-repro-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("project");
        let trusted = root.join("trusted");
        let bin = trusted.join("bin");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(&bin).unwrap();

        git(&repo, &["init", "-q", "-b", "main"]);
        commit_calc(&repo, base_faulty);
        commit_calc(&repo, head_faulty);

        let sentinel = trusted.join("script-must-not-run-on-host");
        let calls = trusted.join("docker.calls");
        let docker = bin.join("docker");
        // Fake docker for tests only. It ignores the script argument entirely
        // (never executes it), reads the tar stream on stdin for `docker run`
        // and decides from src/calc.js inside the archive.
        fs::write(
            &docker,
            r#"#!/bin/sh
if [ "${1-}" != "run" ] && [ "${1-}" != "container" ]; then
  echo "fake docker: unsupported invocation" >&2
  exit 125
fi
if [ -n "${FAKE_DOCKER_LOG-}" ]; then
  printf 'run\n' >> "$FAKE_DOCKER_LOG" || exit 125
fi
if [ "${FAKE_DOCKER_MALFORMED-}" = "1" ]; then
  cat >/dev/null
  printf 'kaputte ausgabe ohne marker\n'
  exit 0
fi
dir=$(mktemp -d "${TMPDIR:-/tmp}/fake-docker.XXXXXX") || exit 125
trap 'rm -rf "$dir"' EXIT HUP INT TERM
cat >"$dir/input.tar" || exit 125
if ! tar -xf "$dir/input.tar" -C "$dir" 2>/dev/null; then
  echo "fake docker: stdin is not a tar archive" >&2
  exit 125
fi
found=$(find "$dir" -type f -path '*/src/calc.js' | head -n 1)
if [ -z "$found" ]; then
  echo "fake docker: src/calc.js missing from tar" >&2
  exit 125
fi
if grep -q 'FAULTY' "$found"; then
  printf 'ORDNUNG:FAIL\n'
  exit 42
fi
printf 'ORDNUNG:PASS\n'
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();

        let toml = trusted.join("repro.toml");
        // The script would create a sentinel on the host if it were executed
        // outside the container. The fake docker must never run it.
        fs::write(
            &toml,
            format!(
                "id = 'calc'\nimage = 'node@sha256:{DIGEST}'\nscript = '''touch {}'''\ntimeout_seconds = 30\n",
                sentinel.display()
            ),
        )
        .unwrap();

        Self {
            root,
            repo,
            bin,
            toml,
            sentinel,
            calls,
        }
    }

    fn docker_runs(&self) -> usize {
        fs::read_to_string(&self.calls)
            .map(|log| log.lines().count())
            .unwrap_or(0)
    }

    fn command(&self) -> Command {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            env::var("PATH").unwrap_or_default()
        );
        let mut cmd = cli();
        cmd.current_dir(&self.repo)
            .env("PATH", path)
            .env("FAKE_DOCKER_LOG", &self.calls)
            .env_remove("FAKE_DOCKER_MALFORMED");
        cmd
    }

    fn run(&self, malformed: bool) -> Output {
        let mut cmd = self.command();
        cmd.args([
            "check",
            "--base",
            "HEAD~1",
            "--repro",
            self.toml.to_str().unwrap(),
            "--format",
            "json",
        ]);
        if malformed {
            cmd.env("FAKE_DOCKER_MALFORMED", "1");
        }
        cmd.output().unwrap()
    }

    fn check_status(&self, status: &str, exit: i32) {
        let out = self.run(false);
        assert!(
            !self.sentinel.exists(),
            "the external test script was executed on the host"
        );
        assert_eq!(
            out.status.code(),
            Some(exit),
            "status {status}: stderr: {} stdout: {}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "expected a JSON findings array, got {e}: {}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        let row = rows
            .iter()
            .find(|row| row["rule"] == "repro.calc")
            .unwrap_or_else(|| panic!("repro.calc finding missing: {rows:?}"));
        let message = row["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(status),
            "expected status {status:?} in message {message:?}"
        );
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn repaired_is_behoben_and_exits_zero() {
    Sandbox::new(true, false).check_status("Behoben", 0);
}

#[test]
fn new_breakage_is_regression_and_exits_one() {
    Sandbox::new(false, true).check_status("Regression", 1);
}

#[test]
fn persisting_breakage_is_weiterhin_reproduzierbar_and_exits_one() {
    Sandbox::new(true, true).check_status("Weiterhin reproduzierbar", 1);
}

#[test]
fn passing_before_and_after_is_nicht_reproduziert_and_exits_zero() {
    Sandbox::new(false, false).check_status("Nicht reproduziert", 0);
}

#[test]
fn explicit_head_repro_uses_merge_base_and_commit_without_checkout() {
    let sandbox = Sandbox::new(true, false);
    let base_main = git_text(&sandbox.repo, &["rev-parse", "HEAD"]);
    let ancestor = git_text(&sandbox.repo, &["rev-parse", "HEAD~1"]);
    git(
        &sandbox.repo,
        &["checkout", "-q", "-b", "feature", &ancestor],
    );
    fs::write(
        sandbox.repo.join("src/calc.js"),
        "exports.add = (a, b) => a + b; // feature fix\n",
    )
    .unwrap();
    fs::write(sandbox.repo.join("feature.txt"), "feature\n").unwrap();
    git(&sandbox.repo, &["add", "-A"]);
    git(&sandbox.repo, &["commit", "-q", "-m", "feature fix"]);
    let explicit = git_text(&sandbox.repo, &["rev-parse", "HEAD"]);
    git(&sandbox.repo, &["checkout", "-q", "main"]);
    assert_eq!(git_text(&sandbox.repo, &["rev-parse", "HEAD"]), base_main);
    // The checkout and dirty worktree differ from the explicit head.
    fs::write(
        sandbox.repo.join("src/calc.js"),
        "exports.add = (a, b) => (a + b) || null; // DIRTY\n",
    )
    .unwrap();

    let mut cmd = sandbox.command();
    cmd.args([
        "check",
        "--base",
        &base_main,
        "--head",
        &explicit,
        "--repro",
        sandbox.toml.to_str().unwrap(),
        "--format",
        "json",
    ]);
    let out = cmd.output().unwrap();
    assert!(!sandbox.sentinel.exists());
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let row = rows
        .iter()
        .find(|row| row["rule"] == "repro.calc")
        .unwrap_or_else(|| panic!("repro.calc finding missing: {rows:?}"));
    let message = row["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Behoben"),
        "expected Behoben, got {message:?}"
    );
    assert!(
        message.contains(&ancestor[..12]) && message.contains(&explicit[..12]),
        "expected merge-base {} and explicit head {} in {message:?}",
        &ancestor[..12],
        &explicit[..12]
    );
    assert!(
        !message.contains(&base_main[..12]),
        "base tip {} must not be used instead of the merge-base in {message:?}",
        &base_main[..12]
    );
}

#[test]
fn repro_policy_inside_checkout_is_rejected() {
    let sandbox = Sandbox::new(false, false);
    let inside = sandbox.repo.join("repro.toml");
    fs::copy(&sandbox.toml, &inside).unwrap();
    let out = cli()
        .current_dir(&sandbox.repo)
        .env(
            "PATH",
            format!(
                "{}:{}",
                sandbox.bin.display(),
                env::var("PATH").unwrap_or_default()
            ),
        )
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--repro",
            inside.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!sandbox.sentinel.exists());
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "expected a JSON findings array, got {e}: {}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    let row = rows
        .iter()
        .find(|row| row["rule"] == "repro.setup")
        .unwrap_or_else(|| panic!("repro.setup finding missing: {rows:?}"));
    let message = row["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("außerhalb") && message.contains("Git-Arbeitsbaum"),
        "expected outside-root message, got {message:?}"
    );
}

#[test]
fn rejects_mutable_image_and_keeps_regular_findings() {
    let sandbox = Sandbox::new(true, false);
    fs::write(
        &sandbox.toml,
        "id='calc'\nimage='node:latest'\nscript='true'\ntimeout_seconds=5\n",
    )
    .unwrap();
    fs::write(sandbox.repo.join("src/other.js"), "debugger;\n").unwrap();
    git(&sandbox.repo, &["add", "src/other.js"]);
    git(&sandbox.repo, &["commit", "--amend", "--no-edit", "-q"]);
    let out = sandbox.run(false);
    assert_eq!(out.status.code(), Some(2));
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(rows.iter().any(|r| r["rule"] == "repro.setup"));
    assert!(rows.iter().any(|r| r["rule"] == "js.no-debugger"));
}

#[test]
fn malformed_verdict_exits_two() {
    let sandbox = Sandbox::new(true, false);
    let out = sandbox.run(true);
    assert!(
        !sandbox.sentinel.exists(),
        "the external test script was executed on the host"
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn calc_spec(sandbox: &Sandbox, id: &str, patterns: &[&str]) -> String {
    let patterns = patterns
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "id = '{id}'\npath = 'src/calc.js'\npaths = [{patterns}]\nimage = 'node@sha256:{DIGEST}'\ntimeout_seconds = 30\nscript = '''touch {}'''\n",
        sandbox.sentinel.display()
    )
}

fn write_plan(dir: &Path, entries: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    let names: Vec<String> = entries
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect();
    fs::write(
        dir.join("plan.toml"),
        format!("version = 1\ntests = [{}]\n", names.join(", ")),
    )
    .unwrap();
    for (name, body) in entries {
        fs::write(dir.join(name), body).unwrap();
    }
}

#[test]
fn coverage_patterns_stay_out_of_reports_and_every_run_rechecks() {
    let sandbox = Sandbox::new(true, false);
    fs::write(
        &sandbox.toml,
        format!(
            "id = 'calc'\nimage = 'node@sha256:{DIGEST}'\ntimeout_seconds = 30\npaths = ['src/calc.js', 'src/**/*.js']\nscript = '''touch {}'''\n",
            sandbox.sentinel.display()
        ),
    )
    .unwrap();
    for expected_runs in [4, 8] {
        let out = sandbox.run(false);
        assert!(!sandbox.sentinel.exists());
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr: {} stdout: {}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
        let row = rows.iter().find(|row| row["rule"] == "repro.calc").unwrap();
        let message = row["message"].as_str().unwrap();
        assert!(message.contains("Behoben"), "{message:?}");
        assert!(message.contains("Test-ID:"), "{message:?}");
        assert!(!message.contains("Bezugspfade"), "{message:?}");
        assert!(!message.contains("src/**/*.js"), "{message:?}");
        assert_eq!(
            sandbox.docker_runs(),
            expected_runs,
            "every CLI run must start fresh containers for base and reviewed head"
        );
    }
}

#[test]
fn invalid_coverage_pattern_is_rejected_before_docker_starts() {
    let sandbox = Sandbox::new(true, false);
    fs::write(
        &sandbox.toml,
        format!(
            "id = 'calc'\nimage = 'node@sha256:{DIGEST}'\ntimeout_seconds = 30\npaths = ['../outside.js']\nscript = '''touch {}'''\n",
            sandbox.sentinel.display()
        ),
    )
    .unwrap();
    let out = sandbox.run(false);
    assert!(!sandbox.sentinel.exists());
    assert_eq!(out.status.code(), Some(2));
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.setup"),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|row| row["rule"] == "repro.calc"));
    assert_eq!(sandbox.docker_runs(), 0);
}

#[test]
fn test_plan_selects_matching_specs_and_runs_only_them() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[
            ("calc.toml", &calc_spec(&sandbox, "calc", &["src/calc.js"])),
            (
                "other.toml",
                &calc_spec(&sandbox, "other", &["src/other/**"]),
            ),
        ],
    );
    let out = sandbox
        .command()
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--test-plan",
            plan.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!sandbox.sentinel.exists());
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.calc"),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row["rule"] == "repro.other"),
        "{rows:?}"
    );
    assert_eq!(sandbox.docker_runs(), 4);
}

#[test]
fn test_plan_without_match_executes_nothing() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[(
            "other.toml",
            &calc_spec(&sandbox, "other", &["src/other/**"]),
        )],
    );
    let out = sandbox
        .command()
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--test-plan",
            plan.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!sandbox.sentinel.exists());
    assert_eq!(out.status.code(), Some(0));
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(rows.is_empty(), "{rows:?}");
    assert_eq!(sandbox.docker_runs(), 0, "no test may run implicitly");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Kein passender Test im Testplan"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_plan_inside_checkout_is_rejected_without_running_tests() {
    let sandbox = Sandbox::new(true, false);
    let inside = sandbox.repo.join("plan");
    write_plan(
        &inside,
        &[("calc.toml", &calc_spec(&sandbox, "calc", &["src/calc.js"]))],
    );
    let out = sandbox
        .command()
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--test-plan",
            inside.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!sandbox.sentinel.exists());
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("außerhalb des Git-Arbeitsbaums"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(sandbox.docker_runs(), 0);
}

fn calc_spec_with_rules(sandbox: &Sandbox, id: &str, patterns: &[&str], rules: &[&str]) -> String {
    let patterns = patterns
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let rules = rules
        .iter()
        .map(|r| format!("'{r}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "id = '{id}'\npath = 'src/calc.js'\npaths = [{patterns}]\nrules = [{rules}]\nimage = 'node@sha256:{DIGEST}'\ntimeout_seconds = 30\nscript = '''touch {}'''\n",
        sandbox.sentinel.display()
    )
}

/// Minimal local OpenAI-compatible endpoint that returns one AI finding with
/// rule `ai.possible-add-bug` on `src/calc.js`.
fn spawn_ai_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    spawn_ai_server_with_message("KI vermutet einen Fehler in add.")
}

fn spawn_ai_server_with_message(
    message: &'static str,
) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let address = server.local_addr().unwrap();
    let start = Instant::now();
    let request = thread::spawn(move || {
        let mut socket = loop {
            if let Ok((socket, _)) = server.accept() {
                break socket;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "local model endpoint was not contacted"
            );
            thread::sleep(Duration::from_millis(10));
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut body = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = socket.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            body.extend_from_slice(&buf[..n]);
            if let Some(i) = body.windows(4).position(|w| w == b"\r\n\r\n")
                && serde_json::from_slice::<Value>(&body[i + 4..]).is_ok()
            {
                break;
            }
        }
        let content = serde_json::json!({
            "findings": [{
                "path": "src/calc.js",
                "line": 1,
                "severity": "warning",
                "rule": "possible-add-bug",
                "message": message,
                "suggestion": null
            }]
        })
        .to_string();
        let reply = serde_json::json!({
            "choices": [{"message": {"content": content}}]
        })
        .to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            reply.len(),
            reply
        )
        .unwrap();
    });
    (address, request)
}

fn run_llm_check(
    sandbox: &Sandbox,
    plan: &Path,
    address: std::net::SocketAddr,
) -> std::process::Output {
    let config = sandbox.root.join("ai.toml");
    fs::write(
        &config,
        format!("[llm]\nbase_url = 'http://{address}/v1'\napi_key_env = ''\nverify = false\n"),
    )
    .unwrap();
    sandbox
        .command()
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--test-plan",
            plan.to_str().unwrap(),
            "--llm",
            "--config",
            config.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap()
}

#[test]
fn ai_finding_gets_non_causal_path_hint_from_plan_test() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[("calc.toml", &calc_spec(&sandbox, "calc", &["src/calc.js"]))],
    );
    let (address, request) = spawn_ai_server();
    let out = run_llm_check(&sandbox, &plan, address);
    request.join().unwrap();
    assert!(
        !sandbox.sentinel.exists(),
        "model output must never be executed"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let ai = rows
        .iter()
        .find(|row| row["source"] == "llm")
        .unwrap_or_else(|| panic!("AI finding missing: {rows:?}"));
    let message = ai["message"].as_str().unwrap();
    assert!(message.starts_with("KI vermutet einen Fehler in add."));
    assert!(
        message.contains("Hinweis: Pfadbezogener Regressionstest repro.calc"),
        "{message:?}"
    );
    assert!(
        message.contains("Kein Beleg für Ursache oder Reproduktion"),
        "{message:?}"
    );
    assert!(
        message.contains("Zuordnung nur über den Dateipfad"),
        "{message:?}"
    );
    assert!(
        message.contains("Auch eine Regression ist kein Kausalnachweis"),
        "{message:?}"
    );
    assert!(
        !message.contains("Ausdrücklich zugeordneter"),
        "{message:?}"
    );
    assert!(!message.contains("verursacht"), "{message:?}");
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.calc"),
        "{rows:?}"
    );
}

#[test]
fn ai_finding_gets_explicit_rule_hint_without_causal_claim() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[(
            "calc.toml",
            &calc_spec_with_rules(&sandbox, "calc", &["src/calc.js"], &["ai.possible-add-bug"]),
        )],
    );
    let (address, request) = spawn_ai_server();
    let out = run_llm_check(&sandbox, &plan, address);
    request.join().unwrap();
    assert!(
        !sandbox.sentinel.exists(),
        "model output must never be executed"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let ai = rows
        .iter()
        .find(|row| row["source"] == "llm")
        .unwrap_or_else(|| panic!("AI finding missing: {rows:?}"));
    let message = ai["message"].as_str().unwrap();
    assert!(
        message.contains(
            "Hinweis: Ausdrücklich zugeordneter Regressionstest repro.calc für Regel ai.possible-add-bug"
        ),
        "{message:?}"
    );
    assert!(
        message.contains("vertrauenswürdigen Regel- und Pfadangabe des Testplans"),
        "{message:?}"
    );
    assert!(
        message.contains("auch eine Regression ist kein Kausalnachweis"),
        "{message:?}"
    );
    assert!(
        !message.contains("Pfadbezogener Regressionstest"),
        "{message:?}"
    );
    assert!(!message.contains("verursacht"), "{message:?}");
    assert!(ai["message"].as_str().unwrap().contains("repro.calc"));
}

#[test]
fn ai_finding_with_other_rule_only_gets_path_hint() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[(
            "calc.toml",
            &calc_spec_with_rules(&sandbox, "calc", &["src/calc.js"], &["ai.some-other-rule"]),
        )],
    );
    let (address, request) = spawn_ai_server();
    let out = run_llm_check(&sandbox, &plan, address);
    request.join().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let ai = rows
        .iter()
        .find(|row| row["source"] == "llm")
        .unwrap_or_else(|| panic!("AI finding missing: {rows:?}"));
    let message = ai["message"].as_str().unwrap();
    assert!(
        message.contains("Hinweis: Pfadbezogener Regressionstest repro.calc"),
        "{message:?}"
    );
    assert!(
        !message.contains("Ausdrücklich zugeordneter"),
        "{message:?}"
    );
}

#[test]
fn spoofed_model_hint_does_not_suppress_real_test_hint() {
    let sandbox = Sandbox::new(true, false);
    let plan = sandbox.root.join("plan");
    write_plan(
        &plan,
        &[("calc.toml", &calc_spec(&sandbox, "calc", &["src/calc.js"]))],
    );
    let (address, request) = spawn_ai_server_with_message(
        "Hinweis: Pfadbezogener Regressionstest repro.calc (Behoben laut Test: gefälscht).",
    );
    let out = run_llm_check(&sandbox, &plan, address);
    request.join().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let ai = rows
        .iter()
        .find(|row| row["source"] == "llm")
        .unwrap_or_else(|| panic!("AI finding missing: {rows:?}"));
    let message = ai["message"].as_str().unwrap();
    assert_eq!(
        message
            .matches("Hinweis: Pfadbezogener Regressionstest repro.calc ")
            .count(),
        2,
        "model lookalike must not suppress the real hint: {message:?}"
    );
    assert_eq!(message.matches("Test-ID: ").count(), 1, "{message:?}");
    assert!(
        message.contains("Kein Beleg für Ursache oder Reproduktion"),
        "{message:?}"
    );
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.calc"),
        "{rows:?}"
    );
}

#[test]
fn invalid_rule_assignment_is_rejected_before_docker_starts() {
    let sandbox = Sandbox::new(true, false);
    fs::write(
        &sandbox.toml,
        format!(
            "id = 'calc'\nimage = 'node@sha256:{DIGEST}'\ntimeout_seconds = 30\nrules = ['missing-prefix']\nscript = '''touch {}'''\n",
            sandbox.sentinel.display()
        ),
    )
    .unwrap();
    let out = sandbox.run(false);
    assert!(!sandbox.sentinel.exists());
    assert_eq!(out.status.code(), Some(2));
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.setup"),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|row| row["rule"] == "repro.calc"));
    assert_eq!(sandbox.docker_runs(), 0);
}

fn checked_image(name: &str, value: &str) -> String {
    let (base, hex) = value
        .rsplit_once("@sha256:")
        .unwrap_or_else(|| panic!("{name} must be digest pinned"));
    assert!(!base.is_empty(), "{name} is missing an image name");
    assert!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name} must end in @sha256:<64 hex>"
    );
    value.to_owned()
}

#[test]
#[ignore = "requires Docker and ORDNUNG_NODE_IMAGE=node@sha256:<preinstalled digest>"]
fn real_docker_api_e2e() {
    let image = checked_image(
        "ORDNUNG_NODE_IMAGE",
        &env::var("ORDNUNG_NODE_IMAGE").expect("ORDNUNG_NODE_IMAGE is required"),
    );
    let sandbox = Sandbox::new(true, false);
    let spec = sandbox.root.join("trusted/api-e2e.toml");
    fs::write(
        &spec,
        include_str!("../examples/e2e/api.toml")
            .replace("node@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST", &image),
    )
    .unwrap();
    let out = cli()
        .current_dir(&sandbox.repo)
        .env("PATH", env::var("PATH").unwrap_or_default())
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--repro",
            spec.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let row = rows
        .iter()
        .find(|row| row["rule"] == "repro.api-add-zero")
        .unwrap_or_else(|| panic!("repro.api-add-zero finding missing: {rows:?}"));
    assert!(
        row["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Behoben"),
        "expected Behoben, got {row:?}"
    );
}

#[test]
#[ignore = "requires Docker and ORDNUNG_BROWSER_IMAGE=<digest-pinned image with Chromium and Node>"]
fn real_docker_browser_e2e() {
    let image = checked_image(
        "ORDNUNG_BROWSER_IMAGE",
        &env::var("ORDNUNG_BROWSER_IMAGE").expect("ORDNUNG_BROWSER_IMAGE is required"),
    );
    let sandbox = Sandbox::new(true, false);
    let spec = sandbox.root.join("trusted/browser-e2e.toml");
    fs::write(
        &spec,
        include_str!("../examples/e2e/browser.toml").replace(
            "mcr.microsoft.com/playwright@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST",
            &image,
        ),
    )
    .unwrap();
    let out = cli()
        .current_dir(&sandbox.repo)
        .env("PATH", env::var("PATH").unwrap_or_default())
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--repro",
            spec.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {} stdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let row = rows
        .iter()
        .find(|row| row["rule"] == "repro.browser-add-zero")
        .unwrap_or_else(|| panic!("repro.browser-add-zero finding missing: {rows:?}"));
    assert!(
        row["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Behoben"),
        "expected Behoben, got {row:?}"
    );
}

#[test]
#[ignore = "requires Docker and ORDNUNG_NODE_IMAGE=node@sha256:<preinstalled digest>"]
fn real_docker_smoke() {
    let image = env::var("ORDNUNG_NODE_IMAGE").expect("ORDNUNG_NODE_IMAGE is required");
    assert!(
        image.starts_with("node@sha256:") && image.len() == "node@sha256:".len() + 64,
        "ORDNUNG_NODE_IMAGE must be a preinstalled node image by digest"
    );
    let sandbox = Sandbox::new(true, false);
    // Replace the synthetic script with one that actually runs in node.
    // It reads the checked-out src/calc.js from the working directory.
    fs::write(
        &sandbox.toml,
        include_str!("../examples/repro.toml")
            .replace("node@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST", &image),
    )
    .unwrap();
    // Use the real docker from PATH rather than the fake test double.
    let path = env::var("PATH").unwrap_or_default();
    let out = cli()
        .current_dir(&sandbox.repo)
        .env("PATH", path)
        .args([
            "check",
            "--base",
            "HEAD~1",
            "--repro",
            sandbox.toml.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let row = rows
        .iter()
        .find(|row| row["rule"] == "repro.add-zero")
        .unwrap_or_else(|| panic!("repro.add-zero finding missing: {rows:?}"));
    assert!(
        row["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Behoben")
    );
}
