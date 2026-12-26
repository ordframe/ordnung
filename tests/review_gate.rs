use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

#[cfg(unix)]
#[test]
fn report_replaces_a_symlink_without_modifying_its_target() {
    let dir = std::env::temp_dir().join(format!("ordnung-output-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let target = dir.join("original");
    let link = dir.join("report.json");
    std::fs::write(&target, "unchanged").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ordnung"))
        .args([
            "check",
            "--diff",
            "examples/demo.diff",
            "--format",
            "gitlab",
            "-o",
        ])
        .arg(&link)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!link.is_symlink());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
    let findings: Vec<Value> = serde_json::from_slice(&std::fs::read(link).unwrap()).unwrap();
    assert!(!findings.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mandatory_ai_review_does_not_hide_local_findings_on_budget_failure() {
    let dir = std::env::temp_dir().join(format!("ordnung-strict-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let policy = dir.join("policy.toml");
    std::fs::write(
        &policy,
        "[llm]\nbase_url = 'http://127.0.0.1:1/v1'\napi_key_env = ''\nmax_input_bytes = 100\nrequire_complete = true\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ordnung"))
        .args([
            "check",
            "--diff",
            "examples/demo.diff",
            "--format",
            "json",
            "--llm",
            "--config",
        ])
        .arg(&policy)
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(out.status.code(), Some(2));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("keine Daten gesendet"), "{error}");
    let findings: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(findings.iter().any(|f| f["rule"] == "js.no-debugger"));
}

fn check(format: &str, code: &str, expected: i32) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ordnung"))
        .args([
            "check",
            "--diff",
            "-",
            "--format",
            format,
            "--fail-on",
            "info",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        "diff --git a/app.js b/app.js\n--- a/app.js\n+++ b/app.js\n@@ -0,0 +1,{} @@",
        code.lines().count()
    )
    .unwrap();
    for line in code.lines() {
        writeln!(input, "+{line}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{format}: {code}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn local_and_ci_agree_before_and_after_a_fix() {
    let before = "const options = { debugger: false };\nconst text = `${eval(input)}`;\nconsole\n  .log(text);";
    let after = "const options = { debugger: false };\nconst text = `${input}`;";
    let local: Vec<Value> = serde_json::from_str(&check("json", before, 1)).unwrap();
    let github = check("github", before, 1);
    let gitlab: Vec<Value> = serde_json::from_str(&check("gitlab", before, 1)).unwrap();
    assert_eq!(local.len(), 2);
    assert_eq!(github.lines().count(), 2);
    assert_eq!(gitlab.len(), 2);
    for (index, rule) in ["js.no-eval", "js.no-console"].iter().enumerate() {
        let line = &local[index]["line"];
        assert_eq!(local[index]["rule"], *rule);
        assert_eq!(gitlab[index]["check_name"], *rule);
        assert_eq!(gitlab[index]["location"]["lines"]["begin"], *line);
        assert!(github.contains(&format!("file=app.js,line={line},title={rule}::")));
    }
    assert_eq!(check("json", after, 0).trim(), "[]");
    assert_eq!(check("gitlab", after, 0).trim(), "[]");
    assert!(check("github", after, 0).trim().is_empty());
}
