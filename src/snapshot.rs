//! Immutable Git snapshots for base/HEAD commits used by reproducibility checks.

use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LS_TREE_BYTES: usize = 64 * 1024 * 1024;
const MAX_GIT_LINE_BYTES: usize = 4096;

/// Returns the full merge-base commit and the full HEAD commit for `base`.
pub fn resolve(base: &str) -> Result<(String, String)> {
    resolve_in(None, base)
}

/// Returns the merge-base of `base` and `head` plus the explicit `head` commit.
pub fn resolve_with_head(base: &str, head: &str) -> Result<(String, String)> {
    resolve_with_head_in(None, base, head)
}

fn resolve_in(dir: Option<&Path>, base: &str) -> Result<(String, String)> {
    resolve_with_head_in(dir, base, "HEAD")
}

fn resolve_with_head_in(dir: Option<&Path>, base: &str, head: &str) -> Result<(String, String)> {
    validate_rev(base, "base")?;
    validate_rev(head, "head")?;

    let head = resolve_commit(dir, head)?;
    let base_commit = resolve_commit(dir, base)?;
    let merge_base = git_line(dir, &["merge-base", "--", &base_commit, &head])?;
    ensure!(
        is_full_oid(&merge_base),
        "git returned an invalid merge-base id"
    );
    let merge_base = merge_base.to_ascii_lowercase();
    ensure!(
        resolve_commit(dir, &merge_base)? == merge_base,
        "merge-base is not a local commit"
    );
    Ok((merge_base, head))
}

fn validate_rev(rev: &str, label: &str) -> Result<()> {
    ensure!(!rev.is_empty(), "invalid {label}: must not be empty");
    ensure!(rev.len() <= 4096, "invalid {label}: too long");
    ensure!(
        !rev.starts_with('-'),
        "invalid {label}: must not start with '-'"
    );
    ensure!(
        !rev.contains(".."),
        "invalid {label}: must not contain '..'"
    );
    ensure!(
        !rev.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid {label}: contains whitespace or control characters"
    );
    Ok(())
}

/// Archives the tracked files of commit `sha` as a bounded, uncompressed tar.
pub fn archive(sha: &str) -> Result<Vec<u8>> {
    archive_in(None, sha)
}

fn archive_in(dir: Option<&Path>, sha: &str) -> Result<Vec<u8>> {
    archive_with_limit(dir, sha, MAX_ARCHIVE_BYTES)
}

fn archive_with_limit(dir: Option<&Path>, sha: &str, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        is_full_oid(sha),
        "expected full commit SHA (40 or 64 hex characters)"
    );
    let sha = sha.to_ascii_lowercase();
    let limit = usize::try_from(limit).context("archive limit too large")?;
    ensure!(resolve_commit(dir, &sha)? == sha, "expected a commit SHA");

    let listing = run_git_bounded(
        dir,
        &["ls-tree", "-r", "-z", "--full-tree", &sha],
        MAX_LS_TREE_BYTES,
    )?;
    let entries = parse_ls_tree(&listing)?;
    let max_entries = (limit as u64).saturating_sub(1024) / 512;
    ensure!(
        entries.len() as u64 <= max_entries,
        "snapshot archive exceeds {limit} byte limit"
    );

    let mut child = git_command(dir)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start git cat-file")?;
    let result = write_archive(&mut child, &entries, limit);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("failed to wait for git cat-file")?;
    let bytes = result?;
    ensure!(
        status.success(),
        "git cat-file --batch failed with {status}"
    );
    Ok(bytes)
}

fn resolve_commit(dir: Option<&Path>, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    let oid = git_line(dir, &["rev-parse", "--verify", "--end-of-options", &spec])?;
    ensure!(is_full_oid(&oid), "git returned an invalid commit id");
    Ok(oid.to_ascii_lowercase())
}

fn is_full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_command(dir: Option<&Path>) -> Command {
    let hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new("git");
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    cmd.arg("--no-lazy-fetch")
        .arg("--no-replace-objects")
        .arg("-c")
        .arg(format!("core.hooksPath={hooks}"))
        .arg("-c")
        .arg("protocol.allow=never");
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn read_limited(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(output);
        }
        if output.len().checked_add(read).is_none_or(|len| len > limit) {
            return Err(io::Error::other(format!(
                "git output exceeds {limit} byte limit"
            )));
        }
        output.extend_from_slice(&buffer[..read]);
    }
}

fn run_git_bounded(dir: Option<&Path>, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    let mut child = git_command(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start git")?;
    let stdout = child.stdout.take().context("git stdout unavailable")?;
    let stderr = child.stderr.take().context("git stderr unavailable")?;
    let stderr_reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stderr.take(64 * 1024).read_to_end(&mut output);
        output
    });

    let output = read_limited(stdout, limit);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("failed to wait for git")?;
    let stderr = stderr_reader.join().unwrap_or_default();
    let output = output?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        let command = args.first().copied().unwrap_or("git");
        if detail.is_empty() {
            bail!("git {command} failed with {status}");
        }
        bail!("git {command} failed with {status}: {detail}");
    }
    Ok(output)
}

fn git_line(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let output = run_git_bounded(dir, args, MAX_GIT_LINE_BYTES)?;
    let text = std::str::from_utf8(&output).context("git output is not UTF-8")?;
    let line = text.trim();
    ensure!(
        !line.is_empty(),
        "git {} returned no output",
        args.first().copied().unwrap_or("git")
    );
    ensure!(
        !line.contains(['\n', '\r']),
        "git {} returned unexpected output",
        args.first().copied().unwrap_or("git")
    );
    Ok(line.to_string())
}

struct Entry {
    oid: String,
    mode: u32,
    path: String,
}

fn parse_ls_tree(data: &[u8]) -> Result<Vec<Entry>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(
        data.last() == Some(&0),
        "malformed ls-tree output: missing terminator"
    );
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for record in data[..data.len() - 1].split(|&b| b == 0) {
        let tab = record
            .iter()
            .position(|&b| b == b'\t')
            .context("malformed ls-tree entry")?;
        let meta = std::str::from_utf8(&record[..tab]).context("malformed ls-tree metadata")?;
        let fields: Vec<&str> = meta.split(' ').collect();
        ensure!(
            fields.len() == 3 && fields.iter().all(|field| !field.is_empty()),
            "malformed ls-tree metadata"
        );
        let mode = u32::from_str_radix(fields[0], 8).context("invalid ls-tree mode")?;
        let kind = fields[1];
        let oid = fields[2];
        ensure!(is_full_oid(oid), "invalid object id in ls-tree");

        let path = std::str::from_utf8(&record[tab + 1..])
            .map_err(|_| anyhow!("unsafe path in snapshot: path is not valid UTF-8"))?;
        validate_path(path)?;
        if mode == 0o120000 {
            bail!("symlink not allowed in snapshot: {path:?}");
        }
        if mode == 0o160000 || kind == "commit" {
            bail!("submodule not allowed in snapshot: {path:?}");
        }
        ensure!(
            kind == "blob",
            "unsupported entry type {kind} in snapshot: {path:?}"
        );
        ensure!(
            matches!(mode, 0o100644 | 0o100755),
            "unsupported entry mode {mode:o} in snapshot: {path:?}"
        );
        ensure!(
            seen.insert(path.to_string()),
            "duplicate path in snapshot: {path:?}"
        );
        entries.push(Entry {
            oid: oid.to_string(),
            mode: mode & 0o777,
            path: path.to_string(),
        });
    }
    Ok(entries)
}

fn validate_path(path: &str) -> Result<()> {
    let reject = || anyhow!("unsafe path in snapshot: {path:?}");
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(|c| c.is_control())
    {
        return Err(reject());
    }
    for component in path.split('/') {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.eq_ignore_ascii_case(".git")
            || component.ends_with('.')
            || component.ends_with(' ')
        {
            return Err(reject());
        }
    }
    Ok(())
}

struct BoundedVec {
    data: Vec<u8>,
    limit: usize,
}

impl BoundedVec {
    fn into_inner(self) -> Vec<u8> {
        self.data
    }
}

impl Write for BoundedVec {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let available = self.limit.saturating_sub(self.data.len());
        if buf.len() > available {
            return Err(io::Error::other(format!(
                "snapshot archive exceeds {} byte limit",
                self.limit
            )));
        }
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_archive(child: &mut Child, entries: &[Entry], limit: usize) -> Result<Vec<u8>> {
    let mut stdin = child
        .stdin
        .take()
        .context("git cat-file stdin unavailable")?;
    let stdout = child
        .stdout
        .take()
        .context("git cat-file stdout unavailable")?;
    let mut stdout = BufReader::new(stdout);
    let mut builder = tar::Builder::new(BoundedVec {
        data: Vec::new(),
        limit,
    });

    for entry in entries {
        stdin
            .write_all(entry.oid.as_bytes())
            .context("failed to write to git cat-file")?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;

        let mut line = String::new();
        let read = stdout
            .read_line(&mut line)
            .context("failed to read from git cat-file")?;
        ensure!(read > 0, "git cat-file --batch closed unexpectedly");
        let line = line
            .strip_suffix('\n')
            .context("malformed git cat-file header")?;
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut fields = line.split(' ');
        let got_oid = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        if got_oid.eq_ignore_ascii_case(&entry.oid) && kind == "missing" && fields.next().is_none()
        {
            bail!(
                "object {} is missing locally (lazy fetch disabled)",
                entry.oid
            );
        }
        let size_text = fields.next().context("malformed git cat-file header")?;
        ensure!(fields.next().is_none(), "malformed git cat-file header");
        ensure!(
            got_oid.eq_ignore_ascii_case(&entry.oid),
            "git cat-file returned unexpected object {got_oid}"
        );
        ensure!(
            kind == "blob",
            "object {} has type {kind}, expected blob",
            entry.oid
        );
        let size: u64 = size_text.parse().context("malformed git cat-file size")?;
        let padded = size.checked_add(511).context("blob too large")? / 512 * 512;
        let required = 512u64
            .checked_add(padded)
            .and_then(|n| n.checked_add(1024))
            .context("blob too large")?;
        let remaining = (limit as u64).saturating_sub(builder.get_ref().data.len() as u64);
        ensure!(
            required <= remaining,
            "snapshot archive exceeds {limit} byte limit"
        );
        let size = usize::try_from(size).context("blob too large")?;
        let mut data = vec![0u8; size];
        stdout
            .read_exact(&mut data)
            .context("failed to read blob from git cat-file")?;
        let mut terminator = [0u8; 1];
        stdout
            .read_exact(&mut terminator)
            .context("failed to read blob terminator from git cat-file")?;
        ensure!(
            terminator == *b"\n",
            "malformed git cat-file blob terminator"
        );

        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(entry.mode);
        header.set_size(size as u64);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        builder
            .append_data(&mut header, Path::new(&entry.path), data.as_slice())
            .map_err(|error| {
                anyhow!(
                    "failed to append {:?} to snapshot archive: {error}",
                    entry.path
                )
            })?;
    }
    drop(stdin);
    let writer = builder
        .into_inner()
        .map_err(|error| anyhow!("failed to finish snapshot archive: {error}"))?;
    Ok(writer.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct Repo {
        path: PathBuf,
    }

    impl Repo {
        fn new() -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ordnung-snapshot-{}-{}-{}-{}",
                std::process::id(),
                id,
                nanos,
                std::env::var("USER").unwrap_or_default()
            ));
            fs::create_dir_all(&path).unwrap();
            let repo = Self { path };
            repo.git(&["init", "-q"]);
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
            repo.git(&["config", "core.autocrlf", "false"]);
            repo.git(&["config", "core.excludesFile", "/dev/null"]);
            repo.git(&["config", "core.attributesFile", "/dev/null"]);
            repo
        }

        fn git_command(&self, args: &[&str]) -> Command {
            let mut command = Command::new("git");
            command
                .current_dir(&self.path)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .args([
                    "-c",
                    "user.name=Snapshot Test",
                    "-c",
                    "user.email=snapshot@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args);
            command
        }

        fn git(&self, args: &[&str]) -> String {
            let output = self.git_command(args).output().unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn git_input(&self, args: &[&str], input: &[u8]) -> String {
            let mut child = self
                .git_command(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn write(&self, rel: &str, data: &[u8]) {
            let path = self.path.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, data).unwrap();
        }

        fn commit_all(&self, message: &str) -> String {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
            self.head()
        }

        fn head(&self) -> String {
            self.git(&["rev-parse", "HEAD"]).trim().to_string()
        }

        fn hash_blob(&self, data: &[u8]) -> String {
            self.git_input(&["hash-object", "-w", "--stdin"], data)
                .trim()
                .to_string()
        }

        fn raw_tree(&self, entries: &[(u32, &[u8], String)]) -> String {
            let mut entries = entries.to_vec();
            entries.sort_by(|a, b| a.1.cmp(b.1));
            let mut body = Vec::new();
            for (mode, name, oid) in entries {
                body.extend_from_slice(format!("{mode:o} ").as_bytes());
                body.extend_from_slice(name);
                body.push(0);
                body.extend_from_slice(&decode_hex(&oid));
            }
            self.git_input(
                &["hash-object", "--literally", "-t", "tree", "-w", "--stdin"],
                &body,
            )
            .trim()
            .to_string()
        }

        fn commit_tree(&self, tree: &str, parent: &str) -> String {
            self.git(&["commit-tree", tree, "-p", parent, "-m", "snapshot test"])
                .trim()
                .to_string()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn decode_hex(value: &str) -> Vec<u8> {
        value
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn tar_entries(bytes: &[u8]) -> Vec<(String, u32, u64, u64, u64, Vec<u8>)> {
        let mut archive = tar::Archive::new(io::Cursor::new(bytes));
        archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                assert!(entry.header().entry_type().is_file());
                let path = entry.path().unwrap().to_string_lossy().into_owned();
                let mode = entry.header().mode().unwrap();
                let uid = entry.header().uid().unwrap();
                let gid = entry.header().gid().unwrap();
                let mtime = entry.header().mtime().unwrap();
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                (path, mode, uid, gid, mtime, data)
            })
            .collect()
    }

    fn entry_map(
        bytes: &[u8],
    ) -> std::collections::BTreeMap<String, (u32, u64, u64, u64, Vec<u8>)> {
        tar_entries(bytes)
            .into_iter()
            .map(|(path, mode, uid, gid, mtime, data)| (path, (mode, uid, gid, mtime, data)))
            .collect()
    }

    #[test]
    fn git_helper_disables_lazy_fetch_and_hooks() {
        let command = git_command(None);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--no-lazy-fetch"));
        assert!(args.iter().any(|arg| arg == "--no-replace-objects"));
        assert!(args.iter().any(|arg| arg == "protocol.allow=never"));
        let hooks = args
            .iter()
            .find(|arg| arg.starts_with("core.hooksPath="))
            .unwrap();
        assert!(hooks.ends_with("/dev/null") || hooks.ends_with("NUL"));
        let env: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(
            env.iter()
                .any(|(key, value)| key == "GIT_NO_LAZY_FETCH" && value.as_deref() == Some("1"))
        );
        assert!(
            env.iter()
                .any(|(key, value)| key == "GIT_TERMINAL_PROMPT" && value.as_deref() == Some("0"))
        );
    }

    #[test]
    fn resolve_returns_full_merge_base_and_head() {
        let repo = Repo::new();
        repo.write("base.txt", b"base\n");
        let base = repo.commit_all("base");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write("feature.txt", b"feature\n");
        let feature = repo.commit_all("feature");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("main.txt", b"main\n");
        let main_tip = repo.commit_all("main moves on");
        repo.git(&["checkout", "-q", "feature"]);

        let (merge_base, head) = resolve_in(Some(&repo.path), "main").unwrap();
        assert_eq!(merge_base, base);
        assert_eq!(head, feature);
        assert_ne!(merge_base, main_tip);
        assert!(is_full_oid(&merge_base));
        assert!(is_full_oid(&head));
        assert_eq!(merge_base, merge_base.to_ascii_lowercase());
        assert_eq!(head, head.to_ascii_lowercase());

        assert_eq!(
            resolve_in(Some(&repo.path), "HEAD").unwrap(),
            (feature.clone(), feature.clone())
        );
        assert_eq!(
            resolve_in(Some(&repo.path), &base).unwrap(),
            (base.clone(), feature.clone())
        );
        assert_eq!(
            resolve_in(Some(&repo.path), "feature").unwrap(),
            (feature.clone(), feature.clone())
        );
    }

    #[test]
    fn resolve_with_head_uses_explicit_head_and_its_merge_base() {
        let repo = Repo::new();
        repo.write("base.txt", b"base\n");
        let base = repo.commit_all("base");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write("feature.txt", b"feature\n");
        let feature = repo.commit_all("feature");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("main.txt", b"main\n");
        let main_tip = repo.commit_all("main moves on");
        repo.git(&["checkout", "-q", "feature"]);

        assert_eq!(
            resolve_with_head_in(Some(&repo.path), &feature, &main_tip).unwrap(),
            (base.clone(), main_tip.clone())
        );
        assert_eq!(
            resolve_with_head_in(Some(&repo.path), "main", "feature").unwrap(),
            (base.clone(), feature.clone())
        );
        assert_eq!(
            resolve_with_head_in(Some(&repo.path), &main_tip, "feature").unwrap(),
            (base.clone(), feature.clone())
        );

        let tree = repo.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string();
        let blob = repo
            .git(&["rev-parse", "HEAD:feature.txt"])
            .trim()
            .to_string();
        for bad in [
            "",
            "-x",
            "--all",
            "main..feature",
            "main feature",
            "does-not-exist",
            tree.as_str(),
            blob.as_str(),
            &"a".repeat(4097),
        ] {
            assert!(
                resolve_with_head_in(Some(&repo.path), &main_tip, bad).is_err(),
                "accepted head {bad:?}"
            );
        }
    }

    #[test]
    fn resolve_rejects_invalid_bases_and_unborn_head() {
        let repo = Repo::new();
        assert!(resolve_in(Some(&repo.path), "HEAD").is_err());
        repo.write("a.txt", b"a\n");
        repo.commit_all("init");

        for bad in [
            "",
            "-x",
            "--all",
            "main..HEAD",
            "main...feature",
            "main feature",
            "main\nHEAD",
            "main\0HEAD",
        ] {
            assert!(
                resolve_in(Some(&repo.path), bad).is_err(),
                "accepted base {bad:?}"
            );
        }
        assert!(resolve_in(Some(&repo.path), &"a".repeat(4097)).is_err());
        assert!(resolve_in(Some(&repo.path), "does-not-exist").is_err());
        assert!(resolve_in(Some(&repo.path), "HEAD:a.txt").is_err());
    }

    #[test]
    fn archive_contains_only_root_tracked_raw_files() {
        let repo = Repo::new();
        repo.write(".gitignore", b"ignored.txt\n");
        repo.write("src/a.txt", b"hello\n");
        repo.write("run.sh", b"#!/bin/sh\necho hi\n");
        repo.write("docs/with space.txt", b"space\n");
        repo.git(&["add", "-A"]);
        repo.git(&["update-index", "--chmod=+x", "run.sh"]);
        repo.git(&["commit", "-q", "-m", "files"]);
        let head = repo.head();

        repo.write("untracked.txt", b"untracked\n");
        repo.write("ignored.txt", b"ignored\n");
        repo.write("src/a.txt", b"changed in worktree\n");
        fs::remove_file(repo.path.join("run.sh")).unwrap();

        let bytes = archive_in(Some(&repo.path), &head).unwrap();
        assert!(bytes.len() <= MAX_ARCHIVE_BYTES as usize);
        let entries = tar_entries(&bytes);
        let paths: Vec<&str> = entries.iter().map(|entry| entry.0.as_str()).collect();
        assert_eq!(
            paths,
            [".gitignore", "docs/with space.txt", "run.sh", "src/a.txt"]
        );
        for (path, mode, uid, gid, mtime, data) in &entries {
            assert_eq!(*uid, 0);
            assert_eq!(*gid, 0);
            assert_eq!(*mtime, 0);
            match path.as_str() {
                ".gitignore" => {
                    assert_eq!(*mode, 0o644);
                    assert_eq!(data, b"ignored.txt\n");
                }
                "docs/with space.txt" => {
                    assert_eq!(*mode, 0o644);
                    assert_eq!(data, b"space\n");
                }
                "run.sh" => {
                    assert_eq!(*mode, 0o755);
                    assert_eq!(data, b"#!/bin/sh\necho hi\n");
                }
                "src/a.txt" => {
                    assert_eq!(*mode, 0o644);
                    assert_eq!(data, b"hello\n");
                }
                other => panic!("unexpected archive entry {other}"),
            }
        }

        // Archive paths stay root-relative when invoked from a subdirectory.
        let nested = repo.path.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let from_subdir = archive_in(Some(&nested), &head).unwrap();
        assert_eq!(from_subdir, bytes);
        assert_eq!(
            archive_in(Some(&repo.path), &head.to_ascii_uppercase()).unwrap(),
            bytes
        );
    }

    #[cfg(unix)]
    #[test]
    fn archive_uses_raw_blobs_and_does_not_run_filters() {
        let repo = Repo::new();
        let marker = repo.path.join("filter-ran");
        repo.write(
            ".gitattributes",
            b"*.txt text eol=crlf filter=evil\nsecret.txt export-ignore\nsubst.txt export-subst\n",
        );
        repo.write("raw.txt", b"line1\nline2\n");
        repo.write("secret.txt", b"secret\n");
        repo.write("subst.txt", b"$Format:%H$\n");
        let head = repo.commit_all("attributes");

        let command = format!("sh -c 'touch \"{}\"; cat'", marker.display());
        repo.git(&["config", "filter.evil.clean", &command]);
        repo.git(&["config", "filter.evil.smudge", &command]);
        repo.git(&["config", "filter.evil.required", "true"]);
        repo.git(&["config", "core.autocrlf", "true"]);
        repo.write("raw.txt", b"working tree with CRLF\r\n");

        let bytes = archive_in(Some(&repo.path), &head).unwrap();
        assert!(!marker.exists(), "filter command was executed");
        let entries = entry_map(&bytes);
        assert_eq!(
            entries["raw.txt"].4,
            b"line1\nline2\n".to_vec(),
            "raw blob, not worktree content or CRLF conversion"
        );
        assert_eq!(entries["secret.txt"].4, b"secret\n".to_vec());
        assert_eq!(
            entries["subst.txt"].4,
            b"$Format:%H$\n".to_vec(),
            "export-subst must not be applied"
        );
        assert!(entries.contains_key(".gitattributes"));
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn archive_rejects_invalid_ids_and_non_commits() {
        let repo = Repo::new();
        repo.write("a.txt", b"a\n");
        let head = repo.commit_all("init");
        let tree = repo.git(&["rev-parse", "HEAD^{tree}"]).trim().to_string();
        let blob = repo.git(&["rev-parse", "HEAD:a.txt"]).trim().to_string();

        for bad in [
            "",
            "-x",
            "HEAD",
            "main",
            &head[..12],
            &format!(
                "{}{}",
                &head[..39],
                if head.ends_with('0') { '1' } else { '0' }
            ),
            &"g".repeat(40),
            &tree,
            &blob,
            &"0".repeat(40),
        ] {
            assert!(
                archive_in(Some(&repo.path), bad).is_err(),
                "accepted id {bad:?}"
            );
        }
    }

    #[test]
    fn archive_rejects_symlinks_submodules_and_unsafe_paths() {
        let repo = Repo::new();
        repo.write("good.txt", b"good\n");
        let parent = repo.commit_all("init");
        let blob = repo.hash_blob(b"target");

        let link_tree = repo.raw_tree(&[(0o120000, b"link", blob.clone())]);
        let link_commit = repo.commit_tree(&link_tree, &parent);
        let error = archive_in(Some(&repo.path), &link_commit)
            .unwrap_err()
            .to_string();
        assert!(error.to_lowercase().contains("symlink"), "{error}");

        let sub_tree = repo.raw_tree(&[(0o160000, b"sub", parent.clone())]);
        let sub_commit = repo.commit_tree(&sub_tree, &parent);
        let error = archive_in(Some(&repo.path), &sub_commit)
            .unwrap_err()
            .to_string();
        assert!(error.to_lowercase().contains("submodule"), "{error}");

        let unsafe_names: [&[u8]; 13] = [
            b"../escape",
            b"/absolute",
            b"a/../b",
            b"a/./b",
            b"a//b",
            b"dir/",
            b"back\\slash",
            b"C:/drive",
            b"stream:name",
            b"bad\nname",
            b"trail.",
            b"trail ",
            b".git/config",
        ];
        for name in unsafe_names {
            let tree = repo.raw_tree(&[(0o100644, name, blob.clone())]);
            let commit = repo.commit_tree(&tree, &parent);
            let error = archive_in(Some(&repo.path), &commit)
                .expect_err(&format!("accepted unsafe path {name:?}"))
                .to_string();
            assert!(error.contains("unsafe path"), "{name:?}: {error}");
        }

        let non_utf8 = repo.raw_tree(&[(0o100644, b"bad\xffname", blob.clone())]);
        let non_utf8_commit = repo.commit_tree(&non_utf8, &parent);
        let error = archive_in(Some(&repo.path), &non_utf8_commit)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsafe path"), "{error}");
    }

    #[test]
    fn archive_enforces_the_byte_limit_exactly() {
        assert_eq!(MAX_ARCHIVE_BYTES, 64 * 1024 * 1024);

        let repo = Repo::new();
        repo.git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
        let empty = repo.head();
        let bytes = archive_in(Some(&repo.path), &empty).unwrap();
        assert_eq!(bytes, vec![0u8; 1024]);
        assert_eq!(
            archive_with_limit(Some(&repo.path), &empty, 1024)
                .unwrap()
                .len(),
            1024
        );
        let error = archive_with_limit(Some(&repo.path), &empty, 1023)
            .unwrap_err()
            .to_string();
        assert!(error.contains("limit"), "{error}");

        repo.write("a.txt", b"abc");
        let head = repo.commit_all("one file");
        // 512 header + 512 padded data + 1024 trailer
        let needed = 2048;
        assert_eq!(
            archive_with_limit(Some(&repo.path), &head, needed)
                .unwrap()
                .len(),
            needed as usize
        );
        let error = archive_with_limit(Some(&repo.path), &head, needed - 1)
            .unwrap_err()
            .to_string();
        assert!(error.contains("limit"), "{error}");
        assert_eq!(
            tar_entries(&archive_in(Some(&repo.path), &head).unwrap()).len(),
            1
        );
    }
}
