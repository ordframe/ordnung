use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ordnung"))
}

#[test]
fn four_languages_and_exit_codes() {
    let output = cli()
        .args(["check", "--diff", "examples/demo.diff", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    for (path, line, rule) in [
        ("web/cart.js", 22, "js.no-debugger"),
        ("src/users.ts", 14, "ts.no-explicit-any"),
        ("app/Order.php", 42, "php.no-debug"),
        ("src/import.rs", 9, "rust.no-unwrap"),
    ] {
        assert!(
            rows.iter()
                .any(|r| r["path"] == path && r["line"] == line && r["rule"] == rule),
            "{rows:?}"
        );
    }
    let missing = cli()
        .args(["check", "--diff", "absent.patch"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let mut child = cli()
        .args(["check", "--diff", "-"])
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"--- old.js\n+++ new.js\n@@ -0,0 +1 @@\n+debugger;\n")
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(2));
}

#[test]
fn git_staging_and_custom_policies() {
    let dir = std::env::temp_dir().join(format!("ordnung-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    let run = |args: &[&str], code: i32| {
        let out = cli().current_dir(&dir).args(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Tests",
        "-c",
        "user.email=test@example.org",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "init",
    ]);
    run(&["init"], 0);
    run(&["init"], 2);
    fs::write(dir.join("test.ts"), "console.log(1);\n").unwrap();
    git(&["add", "test.ts"]);
    fs::write(dir.join("test.ts"), "debugger;\n").unwrap();
    run(&["check", "--staged"], 0);
    run(&["check", "--staged", "--fail-on", "warning"], 1);
    run(&["check"], 1);
    fs::write(
        dir.join(".ordnung.toml"),
        r#"
        [rules]
        "js.no-debugger" = "off"
        [[custom]]
        id = "team.test"
        files = "**/*.ts"
        pattern = "debugger"
        message = "</script><script>window.BAD=true</script>"
        severity = "info"
    "#,
    )
    .unwrap();
    let html = run(&["check", "--format", "html"], 0);
    assert!(html.contains("team.test") && !html.contains("<script>window.BAD"));
    let json = run(&["check", "--format", "json"], 0);
    assert!(!json.contains("no-debugger"));
    git(&[
        "-c",
        "user.name=Tests",
        "-c",
        "user.email=test@example.org",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        "staged console",
    ]);
    fs::write(dir.join(".ordnung.toml"), "exclude = ['**/*.ts']").unwrap();
    let annotations = run(&["check", "--base", "HEAD~1", "--format", "github"], 0);
    assert!(annotations.contains("::warning file=test.ts,line=1"));
    let gitlab = run(&["check", "--base", "HEAD~1", "--format", "gitlab"], 0);
    let report: Value = serde_json::from_str(&gitlab).unwrap();
    assert_eq!(report[0]["check_name"], "js.no-console");
    assert_eq!(run(&["check", "--format", "json"], 0).trim(), "[]");
    fs::write(
        dir.join(".ordnung.toml"),
        "[llm]\nbase_url = 'invalid'\napi_key_env = 'ORDNUNG_TEST_MISSING_KEY'",
    )
    .unwrap();
    let local = run(&["check", "--llm", "--format", "json"], 2);
    assert!(local.contains("js.no-debugger"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_ai_ignores_proxy_and_redacts_key_blocks() {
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
                start.elapsed() < Duration::from_secs(5),
                "Lokaler Server nicht kontaktiert"
            );
            thread::sleep(Duration::from_millis(10));
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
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
        let reply = r#"{"choices":[{"message":{"content":"{\"findings\":[]}"}}]}"#;
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
        String::from_utf8(body).unwrap()
    });
    let dir = std::env::temp_dir().join(format!("ordnung-proxy-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join(".ordnung.toml"),
        format!("[llm]\nbase_url = 'http://{address}/v1'\napi_key_env = ''"),
    )
    .unwrap();
    fs::write(dir.join("test.diff"),"diff --git a/file.ts b/file.ts\n--- a/file.ts\n+++ b/file.ts\n@@ -0,0 +1,4 @@\n+const pem = `-----BEGIN PRIVATE KEY-----\n+SENSITIVE_MULTILINE_BODY\n+-----END PRIVATE KEY-----`;\n+consume(pem);\n").unwrap();
    let out = cli()
        .current_dir(&dir)
        .args(["check", "--diff", "test.diff", "--llm"])
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("http_proxy", "http://127.0.0.1:1")
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = request.join().unwrap();
    assert!(raw.contains("consume(pem)") && !raw.contains("SENSITIVE_MULTILINE_BODY"));
}

struct Repo {
    dir: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ordnung-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let repo = Self { dir };
        repo.git(&["init", "-q"]);
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        nil_device(&repo, &["config", "core.excludesFile"]);
        nil_device(&repo, &["config", "core.attributesFile"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.git_command(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn git_command(&self, args: &[&str]) -> Command {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let mut command = Command::new("git");
        command
            .current_dir(&self.dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_ATTR_SOURCE")
            .env_remove("GIT_EXTERNAL_DIFF")
            .args([
                "-c",
                "user.name=Tests",
                "-c",
                "user.email=tests@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                &format!("core.hooksPath={null}"),
            ])
            .args(args);
        command
    }

    fn write(&self, rel: &str, data: impl AsRef<[u8]>) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"]).trim().to_string()
    }

    fn output(&self, args: &[&str]) -> Output {
        self.output_in(&self.dir, args)
    }

    fn output_in(&self, dir: &Path, args: &[&str]) -> Output {
        cli().current_dir(dir).args(args).output().unwrap()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn nil_device(repo: &Repo, args: &[&str]) {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut full = args.to_vec();
    full.push(null);
    repo.git(&full);
}

fn json_rows(output: &Output, expected_code: i32, context: &str) -> Vec<Value> {
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "{context}: stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{context}: expected JSON, got {error}: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn finding_keys(rows: &[Value]) -> Vec<(&str, u64, &str)> {
    rows.iter()
        .map(|row| {
            (
                row["path"].as_str().unwrap(),
                row["line"].as_u64().unwrap(),
                row["rule"].as_str().unwrap(),
            )
        })
        .collect()
}

#[test]
fn git_diff_ignores_attributes_and_config_traps() {
    let repo = Repo::new("attrs");
    let attributes = repo.dir.join("global-attributes");
    fs::write(&attributes, "* -diff\n*.ts binary\n").unwrap();
    repo.git(&[
        "config",
        "core.attributesFile",
        attributes.to_str().unwrap(),
    ]);
    repo.write(".git/info/attributes", "*.js binary\n");
    repo.write(
        ".gitattributes",
        "*.ts -diff\n*.js binary\n*.png binary\n*.txt -diff\n",
    );
    repo.write(
        "src/a.ts",
        "const a = 1;\nconst b = 2;\nconst c = 3;\nconst d = 4;\nconst e = 5;\nconst f = 6;\n",
    );
    repo.write("web/app.js", "const x = 1;\n");
    repo.write("assets/logo.png", b"\x89PNG\r\n\x1a\n\0\xff\xfe binary");
    repo.write(
        "old file.txt",
        "debugger;\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n",
    );
    repo.commit("init");
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.relative", "true"),
        ("diff.renames", "false"),
        ("diff.renameLimit", "1"),
        ("diff.external", "/bin/false"),
        ("diff.context", "0"),
        ("diff.interHunkContext", "5"),
        ("diff.submodule", "log"),
        ("diff.srcPrefix", "x/"),
        ("diff.dstPrefix", "y/"),
        ("diff.orderFile", "/nonexistent/ordnung-order-file"),
        ("pager.diff", "/bin/false"),
        ("core.pager", "/bin/false"),
        ("color.ui", "always"),
        ("core.quotePath", "true"),
    ] {
        repo.git(&["config", key, value]);
    }
    repo.git(&["mv", "old file.txt", "new name.ts"]);
    repo.write(
        "new name.ts",
        "debugger;\nline2\nline3\nline4\nline5\nline6\nline7\nline8\ndebugger;\n",
    );
    repo.write(
        "src/a.ts",
        "const a = 1;\nconst b = 2;\nconst c = 3;\nconst d = 4;\nconst e = 5;\nconst f = 6;\ndebugger;\n",
    );
    repo.write("web/app.js", "const x = 1;\ndebugger;\n");
    repo.write(
        "assets/logo.png",
        b"\x89PNG\r\n\x1a\n\0\xff\xfe changed binary",
    );

    let out = repo.output(&["check", "--format", "json"]);
    let rows = json_rows(&out, 1, "worktree with hostile attributes/config");
    assert_eq!(
        finding_keys(&rows),
        vec![
            ("new name.ts", 1, "js.no-debugger"),
            ("new name.ts", 9, "js.no-debugger"),
            ("src/a.ts", 7, "js.no-debugger"),
            ("web/app.js", 2, "js.no-debugger"),
        ]
    );

    let sub = repo.output_in(&repo.dir.join("src"), &["check", "--format", "json"]);
    let sub_rows = json_rows(&sub, 1, "check from repository subdirectory");
    assert_eq!(finding_keys(&sub_rows), finding_keys(&rows));

    let staged = repo.output(&["check", "--staged", "--format", "json"]);
    let staged_rows = json_rows(
        &staged,
        1,
        "rename from unsupported type checks the full target",
    );
    assert_eq!(
        finding_keys(&staged_rows),
        vec![("new name.ts", 1, "js.no-debugger")]
    );
}

#[test]
fn rename_checks_full_target_only_when_language_changes() {
    let repo = Repo::new("rename-language");
    let lines = "debugger;\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
    repo.write("same/old.ts", lines);
    repo.write("src/old.js", lines);
    repo.commit("init");
    repo.git(&["mv", "same/old.ts", "same/new.ts"]);
    repo.git(&["mv", "src/old.js", "src/typed.ts"]);
    repo.write(
        "same/new.ts",
        "debugger;\nline2\nline3\nline4\nline5\nline6\nline7\nline8\ndebugger;\n",
    );
    repo.write(
        "src/typed.ts",
        "debugger;\nline2\nline3\nline4\nline5\nline6\nline7\nline8\ndebugger;\n",
    );

    let out = repo.output(&["check", "--format", "json"]);
    let rows = json_rows(&out, 1, "same-language rename versus changed language");
    assert_eq!(
        finding_keys(&rows),
        vec![
            ("same/new.ts", 9, "js.no-debugger"),
            ("src/typed.ts", 1, "js.no-debugger"),
            ("src/typed.ts", 9, "js.no-debugger"),
        ]
    );

    let staged = repo.output(&["check", "--staged", "--format", "json"]);
    let staged_rows = json_rows(&staged, 1, "staged renames before worktree edits");
    assert_eq!(
        finding_keys(&staged_rows),
        vec![("src/typed.ts", 1, "js.no-debugger")]
    );
}

#[test]
fn binary_assets_stay_skipped_with_binary_attributes() {
    let repo = Repo::new("binary-assets");
    repo.write(".gitattributes", "* binary\n");
    repo.write(
        "assets/logo.png",
        b"\x89PNG\r\n\x1a\n\0\xff\xfe binary data",
    );
    repo.write("fonts/font.woff2", b"wOF2\0\xff\xfe\xfd binary data");
    repo.commit("init");
    repo.write(
        "assets/logo.png",
        b"\x89PNG\r\n\x1a\n\0\xff\xfe changed data",
    );
    repo.write("fonts/font.woff2", b"wOF2\0\xff\xfe\xfd changed data");
    let out = repo.output(&["check", "--format", "json"]);
    assert!(json_rows(&out, 0, "unstaged binary assets").is_empty());
    repo.git(&["add", "-A"]);
    let out = repo.output(&["check", "--format", "json"]);
    assert!(json_rows(&out, 0, "staged binary assets").is_empty());
    let out = repo.output(&["check", "--staged", "--format", "json"]);
    assert!(json_rows(&out, 0, "staged view of binary assets").is_empty());
}

#[test]
fn local_check_works_before_first_commit() {
    let repo = Repo::new("unborn");
    repo.write(".gitattributes", "*.ts -diff\n*.png binary\n");
    repo.write("src/new.ts", "const a = 1;\n");
    repo.write("src/staged.ts", "debugger;\n");
    repo.write("assets/logo.png", b"\x89PNG\r\n\x1a\n\0\xff\xfe binary");
    repo.git(&[
        "add",
        ".gitattributes",
        "src/new.ts",
        "src/staged.ts",
        "assets/logo.png",
    ]);
    repo.write("src/new.ts", "const a = 1;\ndebugger;\n");
    repo.write("src/untracked.ts", "debugger;\n");

    let out = repo.output(&["check", "--format", "json"]);
    let rows = json_rows(&out, 1, "unborn worktree plus staged files");
    assert_eq!(
        finding_keys(&rows),
        vec![
            ("src/new.ts", 2, "js.no-debugger"),
            ("src/staged.ts", 1, "js.no-debugger"),
        ]
    );

    let staged = repo.output(&["check", "--staged", "--format", "json"]);
    let staged_rows = json_rows(&staged, 1, "unborn staged files only");
    assert_eq!(
        finding_keys(&staged_rows),
        vec![("src/staged.ts", 1, "js.no-debugger")]
    );
}

#[test]
fn policy_ref_loads_rules_independently_of_comparison_state() {
    let repo = Repo::new("policy-ref");
    let policy_cfg = r#"
fail_on = "error"
[rules]
"js.no-debugger" = "off"
[[custom]]
id = "team.policy"
files = "**/*.ts"
pattern = "POLICY_OK"
severity = "error"
message = "policy finding"
"#;
    let base_cfg = r#"
[rules]
"js.no-debugger" = "error"
"#;
    let head_cfg = r#"
[rules]
"js.no-debugger" = "off"
"#;
    repo.write(".ordnung.toml", policy_cfg);
    repo.write("src/a.ts", "const a = 1;\n");
    let policy = repo.commit("policy");
    repo.write(".ordnung.toml", base_cfg);
    repo.write("src/base.ts", "export const base = 1;\n");
    let base = repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write(".ordnung.toml", head_cfg);
    repo.write("src/a.ts", "const a = 1;\ndebugger;\n// POLICY_OK\n");
    let feature = repo.commit("feature");
    repo.git(&["checkout", "-q", "main"]);

    let out = repo.output(&[
        "check", "--base", &base, "--head", &feature, "--format", "json",
    ]);
    let rows = json_rows(&out, 1, "rules from comparison base");
    assert_eq!(finding_keys(&rows), vec![("src/a.ts", 2, "js.no-debugger")]);

    let out = repo.output(&[
        "check",
        "--base",
        &base,
        "--head",
        &feature,
        "--policy-ref",
        &policy,
        "--format",
        "json",
    ]);
    let rows = json_rows(&out, 1, "rules from policy ref");
    assert_eq!(finding_keys(&rows), vec![("src/a.ts", 3, "team.policy")]);

    repo.git(&["checkout", "-q", "feature"]);
    let out = repo.output(&[
        "check",
        "--base",
        &base,
        "--policy-ref",
        &policy,
        "--format",
        "json",
    ]);
    let rows = json_rows(&out, 1, "policy ref with implicit current HEAD");
    assert_eq!(finding_keys(&rows), vec![("src/a.ts", 3, "team.policy")]);
}

#[test]
fn explicit_head_selects_commit_and_reaches_repro() {
    let repo = Repo::new("explicit-head");
    repo.write("src/app.ts", "const a = 1;\n");
    let base = repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("src/app.ts", "const a = 1;\ndebugger;\n");
    let first = repo.commit("first");
    repo.write("src/app.ts", "const a = 1;\ndebugger;\nconsole.log('x');\n");
    let second = repo.commit("second");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("src/app.ts", "const a = 1;\nconsole.log('dirty');\n");

    let out = repo.output(&[
        "check", "--base", &base, "--head", &first, "--format", "json",
    ]);
    let rows = json_rows(&out, 1, "explicit first feature commit");
    assert_eq!(
        finding_keys(&rows),
        vec![("src/app.ts", 2, "js.no-debugger")]
    );

    let out = repo.output(&[
        "check", "--base", &base, "--head", &second, "--format", "json",
    ]);
    let rows = json_rows(&out, 1, "explicit second feature commit");
    let keys = finding_keys(&rows);
    assert!(
        keys.contains(&("src/app.ts", 2, "js.no-debugger"))
            && keys.contains(&("src/app.ts", 3, "js.no-console")),
        "{rows:?}"
    );

    let repro =
        std::env::temp_dir().join(format!("ordnung-head-repro-{}.toml", std::process::id()));
    let _ = fs::remove_file(&repro);
    let out = repo.output(&[
        "check",
        "--base",
        &base,
        "--head",
        &second,
        "--repro",
        repro.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Repro-Datei fehlt") && !stderr.contains("abweichend"),
        "{stderr}"
    );
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        rows.iter().any(|row| row["rule"] == "repro.setup"),
        "{rows:?}"
    );
    let keys = finding_keys(&rows);
    assert!(
        keys.contains(&("src/app.ts", 2, "js.no-debugger"))
            && keys.contains(&("src/app.ts", 3, "js.no-console")),
        "{rows:?}"
    );
}

#[test]
fn invalid_revision_arguments_are_rejected() {
    let repo = Repo::new("invalid-revs");
    repo.write("src/a.ts", "const a = 1;\n");
    let head = repo.commit("init");
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string();
    let blob = repo.git(&["rev-parse", "HEAD:src/a.ts"]).trim().to_string();
    let invalid = [
        "",
        "-x",
        "--all",
        "a..b",
        "HEAD main",
        "does-not-exist",
        tree.as_str(),
        blob.as_str(),
    ];

    for value in invalid {
        for flag in ["--base", "--head", "--policy-ref"] {
            let arg = format!("--base={value}");
            let mut args = vec!["check", arg.as_str(), "--format", "json"];
            let own;
            if flag != "--base" {
                own = format!("{flag}={value}");
                args.push(own.as_str());
            }
            let out = repo.output(&args);
            assert_eq!(
                out.status.code(),
                Some(2),
                "{flag} accepted {value:?}: stdout {} stderr {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.stdout.is_empty(),
                "{flag} with {value:?} rendered a report"
            );
        }
    }

    for args in [
        vec!["check", "--head", head.as_str()],
        vec!["check", "--policy-ref", head.as_str()],
        vec!["check", "--base", head.as_str(), "--staged"],
        vec!["check", "--base", head.as_str(), "--diff", "x.diff"],
        vec![
            "check",
            "--base",
            head.as_str(),
            "--head",
            head.as_str(),
            "--staged",
        ],
    ] {
        let out = repo.output(&args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args {args:?}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let config = repo.dir.join("external.toml");
    fs::write(&config, "").unwrap();
    let out = repo.output(&[
        "check",
        "--base",
        &head,
        "--policy-ref=does-not-exist",
        "--config",
        config.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
