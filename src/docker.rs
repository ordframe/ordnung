//! Sandboxed reproduction of a review finding inside a throwaway Docker
//! container.
//!
//! The image reference must already be pinned by digest, and the script is
//! trusted input supplied by Ordnung rather than by the repository under
//! review. The repository archive is untrusted: it is streamed over stdin,
//! extracted inside `/work`, and never interpreted on the host. Container
//! output is captured up to a fixed bound and is never echoed in errors.
//!
//! `--network=none` leaves only loopback inside the container's own network
//! namespace. Tests may therefore start a local API or browser target on
//! 127.0.0.1 and talk to it from the same container, but cannot reach the
//! host, the internet or the Docker network.

use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Maximum stdout retained for protocol evaluation. Anything larger is
/// rejected because its last line cannot be trusted to be complete.
const MAX_STDOUT_BYTES: usize = 1024 * 1024;
/// stderr is drained but never stored; the limit exists only to make the
/// discard buffer explicit and fixed-size.
const STDERR_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(2);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const PASS_LINE: &[u8] = b"ORDNUNG:PASS";
const FAIL_LINE: &[u8] = b"ORDNUNG:FAIL";

/// Fixed command executed as PID 1 inside the container. The trusted script is
/// deliberately *not* interpolated here: it is passed as `$1` (positional
/// argument) so shell metacharacters in it are never parsed by this wrapper.
const CONTAINER_COMMAND: &str = "set -eu\n\
cd /work\n\
tar -xf -\n\
exec sh -c \"$1\" ordnung";

/// Run `script` against the Git tree in `archive` inside a fresh, locked-down
/// container for `image`.
///
/// Returns `Ok(true)` only for exit code 0 with `ORDNUNG:PASS` as the final
/// stdout line, and `Ok(false)` only for exit code 42 with `ORDNUNG:FAIL` as
/// the final stdout line. Every other outcome (timeout, excessive output,
/// mismatched marker/exit code) is an error.
pub fn run(image: &str, script: &str, archive: &[u8], timeout_seconds: u64) -> Result<bool> {
    run_with_program("docker", image, script, archive, timeout_seconds)
}

fn run_with_program(
    docker_program: &str,
    image: &str,
    script: &str,
    archive: &[u8],
    timeout_seconds: u64,
) -> Result<bool> {
    validate_image(image)?;
    if timeout_seconds == 0 {
        bail!("container timeout must be at least one second");
    }

    let name = unique_container_name();
    let args = build_args(image, &name, script);

    let mut child = Command::new(docker_program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start container runtime `{docker_program}`"))?;

    // Armed as soon as the CLI exists: any early return or panic removes the
    // named container before this function unwinds.
    let mut cleanup = CleanupGuard {
        program: docker_program.to_owned(),
        name: name.clone(),
        armed: true,
    };

    let stdin = child.stdin.take().context("container stdin unavailable")?;
    let stdout = child
        .stdout
        .take()
        .context("container stdout unavailable")?;
    let stderr = child
        .stderr
        .take()
        .context("container stderr unavailable")?;

    // Feed the archive without letting a non-reading container block the
    // parent (the write happens on a helper thread and ends on EPIPE).
    let archive = std::sync::Arc::<[u8]>::from(archive);
    let _writer = thread::Builder::new()
        .name("ordnung-docker-stdin".into())
        .spawn(move || {
            let mut stdin = stdin;
            let _ = stdin.write_all(&archive);
            let _ = stdin.flush();
        })
        .context("failed to start container stdin writer")?;

    let (stdout_tx, stdout_rx) = mpsc::channel();
    let _stdout_reader = thread::Builder::new()
        .name("ordnung-docker-stdout".into())
        .spawn(move || {
            let capture = read_bounded(stdout, MAX_STDOUT_BYTES);
            let _ = stdout_tx.send(capture);
        })
        .context("failed to start container stdout reader")?;

    // stderr is untrusted and unused for the verdict; drain it into a fixed
    // buffer so the container can never block on a full pipe.
    let _stderr_reader = thread::Builder::new()
        .name("ordnung-docker-stderr".into())
        .spawn(move || {
            let mut stderr = stderr;
            let mut buf = [0u8; STDERR_CHUNK_BYTES];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .context("failed to start container stderr reader")?;

    let deadline = Instant::now().checked_add(Duration::from_secs(timeout_seconds));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    let _ = child.kill();
                    let _ = child.wait();
                    remove_container(docker_program, &name);
                    cleanup.armed = false;
                    bail!("container timed out after {timeout_seconds} seconds");
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                remove_container(docker_program, &name);
                cleanup.armed = false;
                return Err(anyhow!("failed to wait for container: {err}"));
            }
        }
    };

    // `docker run --rm` already removed the container on a normal exit.
    cleanup.armed = false;

    let capture = match stdout_rx.recv_timeout(OUTPUT_DRAIN_GRACE) {
        Ok(capture) => capture,
        Err(_) => bail!("container output was not closed after the container exited"),
    };
    if capture.exceeded {
        bail!("container stdout exceeded {MAX_STDOUT_BYTES} bytes");
    }

    interpret(&capture.data, status.code())
}

/// Build the complete `docker run` argument list (excluding the program name).
fn build_args(image: &str, name: &str, script: &str) -> Vec<String> {
    vec![
        "run".into(),
        "-i".into(),
        "--rm".into(),
        "--log-driver=none".into(),
        "--pull=never".into(),
        "--name".into(),
        name.into(),
        "--network=none".into(),
        "--read-only".into(),
        "--user=65534:65534".into(),
        "--cap-drop=ALL".into(),
        "--security-opt=no-new-privileges:true".into(),
        "--memory=512m".into(),
        "--memory-swap=512m".into(),
        "--cpus=1".into(),
        "--pids-limit=128".into(),
        "--tmpfs=/work:rw,nosuid,nodev,exec,size=64m,mode=1777".into(),
        "--tmpfs=/tmp:rw,nosuid,nodev,exec,size=32m,mode=1777".into(),
        // Browsers expect a writable shared-memory mount even when they also
        // run with --disable-dev-shm-usage; keep it small and non-executable.
        "--tmpfs=/dev/shm:rw,nosuid,nodev,noexec,size=64m,mode=1777".into(),
        "--workdir=/work".into(),
        "--entrypoint".into(),
        "sh".into(),
        image.into(),
        "-c".into(),
        CONTAINER_COMMAND.into(),
        "ordnung".into(),
        script.into(),
    ]
}

/// Accept only a digest-pinned image reference. Docker never receives an
/// image tag or another mutable reference from this module.
fn validate_image(image: &str) -> Result<()> {
    if image.is_empty() {
        bail!("container image reference is empty");
    }
    if image.starts_with('-') {
        bail!("container image reference must not start with '-'");
    }
    if image
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\0')
    {
        bail!("container image reference contains invalid characters");
    }
    let Some((name, digest)) = image.rsplit_once('@') else {
        bail!("container image must be pinned by digest (name@sha256:<hex>)");
    };
    if name.is_empty() || name.starts_with('-') || name.contains('@') {
        bail!("container image name before the digest is invalid");
    }
    let Some((algorithm, hex)) = digest.split_once(':') else {
        bail!("container image digest is malformed");
    };
    let expected_len = match algorithm {
        "sha256" => 64,
        "sha512" => 128,
        _ => bail!("unsupported container image digest algorithm"),
    };
    if hex.len() != expected_len
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bail!("container image digest is malformed");
    }
    Ok(())
}

/// Extract the final line of stdout as raw bytes, tolerating a trailing
/// newline and CRLF line endings. A trailing blank line is itself a line, so
/// it correctly hides an earlier marker.
fn last_line(stdout: &[u8]) -> Option<&[u8]> {
    if stdout.is_empty() {
        return None;
    }
    let mut end = stdout.len();
    if stdout[end - 1] == b'\n' {
        end -= 1;
    }
    let start = stdout[..end]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |idx| idx + 1);
    let mut line = &stdout[start..end];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    Some(line)
}

/// Map the process exit code and final stdout line to the verdict. Neither
/// stdout nor stderr is ever included in the error message.
fn interpret(stdout: &[u8], exit_code: Option<i32>) -> Result<bool> {
    let marker = last_line(stdout);
    match (exit_code, marker) {
        (Some(0), Some(line)) if line == PASS_LINE => Ok(true),
        (Some(42), Some(line)) if line == FAIL_LINE => Ok(false),
        // Docker reserves 125 for failures of `docker run` itself, such as a
        // missing daemon connection, a missing local image with --pull=never
        // or an invalid mount/flag. Give the operator that hint without
        // echoing any untrusted output.
        (Some(125), _) => Err(anyhow!(
            "container runtime could not start the container (exit code 125); is the image preloaded by digest and the Docker daemon reachable?"
        )),
        (Some(code), _) => Err(anyhow!(
            "container reported no accepted verdict (exit code {code})"
        )),
        (None, _) => Err(anyhow!(
            "container terminated by signal without an accepted verdict"
        )),
    }
}

struct Capture {
    data: Vec<u8>,
    exceeded: bool,
}

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> Capture {
    let mut data = Vec::new();
    let mut exceeded = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if data.len() < limit {
                    let take = (limit - data.len()).min(n);
                    data.extend_from_slice(&buf[..take]);
                    if take < n {
                        exceeded = true;
                    }
                } else {
                    exceeded = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    Capture { data, exceeded }
}

static NEXT_NAME: AtomicU64 = AtomicU64::new(0);

fn unique_container_name() -> String {
    let seq = NEXT_NAME.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("ordnung-{}-{}-{}", std::process::id(), seq, nanos)
}

struct CleanupGuard {
    program: String,
    name: String,
    armed: bool,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            remove_container(&self.program, &self.name);
        }
    }
}

/// Best-effort forced removal of a named container, itself bounded in time so
/// a wedged daemon cannot hold up the caller forever.
fn remove_container(program: &str, name: &str) {
    let Ok(mut child) = Command::new(program)
        .args(["rm", "-f", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if !wait_up_to(&mut child, CLEANUP_TIMEOUT) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn wait_up_to(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const IMAGE: &str = "ghcr.io/example/ordnung-runner@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct FakeDocker {
        dir: PathBuf,
        program: PathBuf,
        log: PathBuf,
    }

    impl FakeDocker {
        fn new(script: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "ordnung-docker-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            let log = dir.join("calls.log");
            let body = format!(
                "#!/bin/sh\nLOG='{}'\nlog_args() {{ for a in \"$@\"; do printf '<%s>' \"$a\" | tr '\\n' ' '; done; printf '\\n'; }}\n{}\n",
                log.display(),
                script
            );
            let program = dir.join("docker");
            fs::write(&program, body).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            Self { dir, program, log }
        }

        fn program(&self) -> &str {
            self.program.to_str().unwrap()
        }

        fn log(&self) -> String {
            fs::read_to_string(&self.log).unwrap_or_default()
        }
    }

    impl Drop for FakeDocker {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn accepts_digest_pinned_images() {
        validate_image(IMAGE).unwrap();
        validate_image(&format!("registry:5000/team/app@{DIGEST}")).unwrap();
        validate_image(&format!("app@sha512:{}", "a".repeat(128))).unwrap();
    }

    #[test]
    fn rejects_mutable_or_malformed_images() {
        for bad in [
            "",
            "alpine",
            "alpine:latest",
            "alpine@sha256:",
            "alpine@sha256:abc",
            "alpine@sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
            "alpine@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg",
            "alpine@sha1:0123456789abcdef0123456789abcdef01234567",
            "@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "-alpine@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "alpine latest@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "alpine@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
            "alpine@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(validate_image(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn args_lock_down_the_container() {
        let script = "echo hi; printf 'ORDNUNG:PASS\\n'";
        let args = build_args(IMAGE, "ordnung-1-2-3", script);

        assert_eq!(args[0], "run");
        for required in [
            "-i",
            "--rm",
            "--log-driver=none",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges:true",
            "--memory=512m",
            "--memory-swap=512m",
            "--cpus=1",
            "--pids-limit=128",
            "--workdir=/work",
        ] {
            assert!(args.iter().any(|a| a == required), "missing {required}");
        }
        assert!(args.iter().any(|a| a.starts_with("--user=65534:")));
        assert!(args.iter().any(|a| a == "--name"));
        assert!(
            args.iter()
                .any(|a| a.starts_with("--tmpfs=/work:rw,") && a.contains("size="))
        );
        assert!(args.iter().any(|a| a.starts_with("--tmpfs=/tmp:rw,")
            && a.contains("size=")
            && a.contains("mode=1777")));
        assert!(args.iter().any(|a| a.starts_with("--tmpfs=/dev/shm:rw,")
            && a.contains("size=")
            && a.contains("noexec")
            && a.contains("mode=1777")));

        // No host mounts, environment injection, device access or extra caps.
        for arg in &args {
            assert!(!arg.starts_with("--volume"), "volume flag: {arg}");
            assert!(!arg.starts_with("--mount"), "mount flag: {arg}");
            assert!(
                !arg.starts_with('-') || !arg.starts_with("-v"),
                "volume flag: {arg}"
            );
            assert!(!arg.starts_with("--env"), "env flag: {arg}");
            assert!(arg != "-e", "env flag: {arg}");
            assert!(!arg.starts_with("--privileged"), "privileged: {arg}");
            assert!(!arg.starts_with("--device"), "device: {arg}");
            assert!(!arg.starts_with("--cap-add"), "cap-add: {arg}");
            assert!(!arg.starts_with("--network=host"));
        }

        // Entrypoint is forced to sh and the trusted script is only a
        // positional argument, never part of the wrapper command string.
        let image_pos = args.iter().position(|a| a == IMAGE).unwrap();
        assert_eq!(args[image_pos - 2], "--entrypoint");
        assert_eq!(args[image_pos - 1], "sh");
        assert_eq!(args[image_pos + 1], "-c");
        assert_eq!(args[image_pos + 2], CONTAINER_COMMAND);
        assert_eq!(args[image_pos + 3], "ordnung");
        assert_eq!(args[image_pos + 4], script);
        assert_eq!(args.len(), image_pos + 5);
        assert!(!CONTAINER_COMMAND.contains(script));
        assert!(CONTAINER_COMMAND.contains("cd /work"));
        assert!(CONTAINER_COMMAND.contains("tar -xf -"));
    }

    #[test]
    fn last_line_is_strict() {
        assert_eq!(last_line(b"ORDNUNG:PASS"), Some(&b"ORDNUNG:PASS"[..]));
        assert_eq!(last_line(b"ORDNUNG:PASS\n"), Some(&b"ORDNUNG:PASS"[..]));
        assert_eq!(last_line(b"ORDNUNG:PASS\r\n"), Some(&b"ORDNUNG:PASS"[..]));
        assert_eq!(
            last_line(b"noise\nORDNUNG:FAIL\n"),
            Some(&b"ORDNUNG:FAIL"[..])
        );
        assert_eq!(last_line(b"ORDNUNG:PASS\n\n"), Some(&b""[..]));
        assert_eq!(last_line(b"ORDNUNG:PASS "), Some(&b"ORDNUNG:PASS "[..]));
        assert_eq!(last_line(b"ORDNUNG:pass"), Some(&b"ORDNUNG:pass"[..]));
        assert_eq!(last_line(b""), None);
        assert_eq!(last_line(b"ORDNUNG:PASS\0"), Some(&b"ORDNUNG:PASS\0"[..]));
    }

    #[test]
    fn verdict_requires_matching_marker_and_exit_code() {
        assert!(interpret(b"ORDNUNG:PASS\n", Some(0)).unwrap());
        assert!(interpret(b"log\nORDNUNG:PASS\r\n", Some(0)).unwrap());
        assert!(!interpret(b"ORDNUNG:FAIL\n", Some(42)).unwrap());
        assert!(!interpret(b"log\nORDNUNG:FAIL", Some(42)).unwrap());

        for (stdout, code) in [
            (&b"ORDNUNG:PASS\n"[..], Some(1)),
            (&b"ORDNUNG:PASS\n"[..], Some(42)),
            (&b"ORDNUNG:PASS\n"[..], None),
            (&b"ORDNUNG:FAIL\n"[..], Some(0)),
            (&b"ORDNUNG:FAIL\n"[..], Some(1)),
            (&b"ORDNUNG:FAIL\n"[..], None),
            (&b"ORDNUNG:PASS\n\n"[..], Some(0)),
            (&b"ORDNUNG:PASS\npassed\n"[..], Some(0)),
            (&b""[..], Some(0)),
            (&b"ORDNUNG:PASS\0\n"[..], Some(0)),
            (&b"ORDNUNG:FAIL"[..], Some(0)),
        ] {
            assert!(
                interpret(stdout, code).is_err(),
                "should reject {:?} / {:?}",
                String::from_utf8_lossy(stdout),
                code
            );
        }
    }

    #[test]
    fn runtime_start_failure_hint_does_not_echo_output() {
        let err = interpret(b"pull access denied for secret-image\n", Some(125)).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("exit code 125"));
        assert!(text.contains("preloaded by digest"));
        assert!(!text.contains("secret-image"));
    }

    #[test]
    fn errors_do_not_echo_untrusted_output() {
        let err = interpret(b"UNTRUSTED_SECRET_TOKEN\nORDNUNG:FAIL\n", Some(0)).unwrap_err();
        let text = err.to_string();
        assert!(!text.contains("UNTRUSTED"));
        assert!(!text.contains("ORDNUNG"));
    }

    #[test]
    fn bounded_reader_caps_and_flags_overflow() {
        let exact = read_bounded(&b"x".repeat(32)[..], 32);
        assert!(!exact.exceeded);
        assert_eq!(exact.data.len(), 32);

        let over = read_bounded(&b"x".repeat(33)[..], 32);
        assert!(over.exceeded);
        assert_eq!(over.data.len(), 32);

        let empty = read_bounded(&b""[..], 32);
        assert!(!empty.exceeded);
        assert!(empty.data.is_empty());
    }

    #[test]
    fn unique_names_are_prefixed_and_distinct() {
        let a = unique_container_name();
        let b = unique_container_name();
        assert!(a.starts_with("ordnung-"));
        assert_ne!(a, b);
    }

    #[test]
    fn timeout_is_rejected_without_spawning() {
        assert!(run("alpine", "true", b"", 5).is_err());
        assert!(run(IMAGE, "true", b"", 0).is_err());
    }

    #[test]
    fn run_accepts_explicit_pass_and_feeds_archive() {
        let fake = FakeDocker::new(
            r#"if [ "$1" = "rm" ]; then printf 'rm -f %s\n' "$3" >> "$LOG"; exit 0; fi
log_args "$@" >> "$LOG"
cat >/dev/null
printf 'noise\nORDNUNG:PASS\n'"#,
        );
        let archive = vec![7u8; 256 * 1024];
        let verdict =
            run_with_program(fake.program(), IMAGE, "trusted script", &archive, 5).unwrap();
        assert!(verdict);
        let log = fake.log();
        assert!(
            log.starts_with("<run><-i><--rm><--log-driver=none><--pull=never><--name><ordnung-"),
            "unexpected docker invocation: {log:?}"
        );
        assert!(
            log.contains(&format!("<--entrypoint><sh><{IMAGE}><-c><")),
            "unexpected docker invocation: {log:?}"
        );
        assert!(
            log.contains("<ordnung><trusted script>"),
            "unexpected docker invocation: {log:?}"
        );
        // --rm handled cleanup; no extra rm call was needed.
        assert_eq!(log.lines().count(), 1);
    }

    #[test]
    fn run_accepts_explicit_fail() {
        let fake = FakeDocker::new(
            r#"cat >/dev/null
printf 'failure detail\nORDNUNG:FAIL\n'
exit 42"#,
        );
        let verdict = run_with_program(fake.program(), IMAGE, "trusted", b"tar", 5).unwrap();
        assert!(!verdict);
    }

    #[test]
    fn run_rejects_marker_with_wrong_exit_code_and_hides_output() {
        let fake = FakeDocker::new(
            r#"cat >/dev/null
printf 'UNTRUSTED_MARKER_TEXT\nORDNUNG:PASS\n'
exit 42"#,
        );
        let err = run_with_program(fake.program(), IMAGE, "trusted", b"tar", 5).unwrap_err();
        let text = err.to_string();
        assert!(!text.contains("UNTRUSTED"));
        assert!(!text.contains("ORDNUNG"));
    }

    #[test]
    fn run_rejects_marker_not_on_last_line() {
        let fake = FakeDocker::new(
            r#"cat >/dev/null
printf 'ORDNUNG:PASS\nextra\n'
exit 0"#,
        );
        assert!(run_with_program(fake.program(), IMAGE, "trusted", b"tar", 5).is_err());
    }

    #[test]
    fn run_rejects_excessive_stdout() {
        let chunk = "x".repeat(8192);
        let fake = FakeDocker::new(&format!(
            r#"cat >/dev/null
i=0
while [ "$i" -lt 140 ]; do
  printf '%s' '{chunk}'
  i=$((i + 1))
done
printf '\nORDNUNG:PASS\n'"#
        ));
        assert!(run_with_program(fake.program(), IMAGE, "trusted", b"tar", 15).is_err());
    }

    #[test]
    fn timeout_kills_and_removes_named_container() {
        let fake = FakeDocker::new(
            r#"if [ "$1" = "rm" ]; then printf 'rm -f %s\n' "$3" >> "$LOG"; exit 0; fi
name=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--name" ]; then name="$a"; fi
  prev="$a"
done
: > "$LOG.started.$name"
exec sleep 10"#,
        );
        let started = Instant::now();
        let err = run_with_program(fake.program(), IMAGE, "trusted", b"tar", 5).unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(15));
        let marker_prefix = "calls.log.started.";
        let names: Vec<String> = fs::read_dir(&fake.dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter_map(|name| name.strip_prefix(marker_prefix).map(str::to_owned))
            .collect();
        assert_eq!(names.len(), 1, "run invocation was not recorded");
        let name = &names[0];
        assert!(name.starts_with("ordnung-"));
        assert_eq!(fake.log(), format!("rm -f {name}\n"));
    }

    #[test]
    fn run_reports_missing_runtime_without_panicking() {
        let fake = FakeDocker::new("exit 0");
        let missing = fake.dir.join("does-not-exist");
        let err =
            run_with_program(missing.to_str().unwrap(), IMAGE, "trusted", b"", 1).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to start container runtime")
        );
    }
}
