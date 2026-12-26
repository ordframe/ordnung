//! Hardened Git helpers for diff generation and revision checks.

use crate::diff;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

const MAX_DIFF_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_BATCH_ARG_BYTES: usize = 64 * 1024;
const MAX_REV_BYTES: usize = 4096;

pub enum DiffRequest<'a> {
    /// Index and working tree against `head`, or against the empty tree if unborn.
    Worktree { head: Option<&'a str> },
    /// Only the index against `head`, or against the empty tree if unborn.
    Staged { head: Option<&'a str> },
    /// Two local commits, already resolved to full object IDs.
    Commits { from: &'a str, to: &'a str },
}

/// Validates a revision argument and resolves it to a local full commit ID.
pub fn resolve_commit(rev: &str, label: &str) -> Result<String> {
    resolve_commit_in(None, rev, label)
}

fn resolve_commit_in(dir: Option<&Path>, rev: &str, label: &str) -> Result<String> {
    validate_rev(rev, label)?;
    let mut command = git_command_in(dir);
    command
        .args(["rev-parse", "--verify", "--end-of-options"])
        .arg(format!("{rev}^{{commit}}"));
    let output = run_git(command, MAX_METADATA_BYTES)
        .with_context(|| format!("{label} ist kein lokaler Commit"))?;
    let oid = String::from_utf8(output).context("Git lieferte ungültige Commit-ID")?;
    let oid = oid.trim().to_ascii_lowercase();
    ensure!(is_full_oid(&oid), "Git lieferte ungültige Commit-ID");
    Ok(oid)
}

/// Returns the current HEAD commit, or `None` for an unborn branch.
pub fn head_commit() -> Result<Option<String>> {
    let output = git_command()
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            "HEAD^{commit}",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("Git nicht verfügbar")?;
    if output.status.success() {
        let oid = String::from_utf8(output.stdout).context("Git lieferte ungültige HEAD-ID")?;
        let oid = oid.trim().to_ascii_lowercase();
        ensure!(is_full_oid(&oid), "Git lieferte ungültige HEAD-ID");
        return Ok(Some(oid));
    }
    let reference = git_command()
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("Git nicht verfügbar")?;
    if !reference.status.success() {
        bail!("HEAD ist nicht lesbar");
    }
    let reference =
        String::from_utf8(reference.stdout).context("Git lieferte ungültige HEAD-Referenz")?;
    let reference = reference.trim();
    ensure!(
        reference.starts_with("refs/"),
        "Git lieferte ungültige HEAD-Referenz"
    );
    let exists = git_command()
        .args(["show-ref", "--verify", "--quiet", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Git nicht verfügbar")?;
    ensure!(!exists.success(), "HEAD ist nicht lesbar");
    Ok(None)
}

/// Computes the merge base of two resolved local commits.
pub fn merge_base(base: &str, head: &str) -> Result<String> {
    ensure!(
        is_full_oid(base) && is_full_oid(head),
        "Ungültige Commit-ID"
    );
    let mut command = git_command();
    command.args(["merge-base", "--", base, head]);
    let output = run_git(command, MAX_METADATA_BYTES)
        .context("Kein gemeinsamer Vorfahr von Basis und Head")?;
    let oid = String::from_utf8(output).context("Git lieferte ungültige Merge-Base")?;
    let oid = oid.trim().to_ascii_lowercase();
    ensure!(is_full_oid(&oid), "Git lieferte ungültige Merge-Base");
    Ok(oid)
}

/// Generates a text diff for supported source files, ignoring diff attributes.
pub fn diff(request: DiffRequest<'_>) -> Result<String> {
    diff_with_paths(request, None)
}

/// Return paths touched since a previously reviewed commit on this PR.
/// Rebases and unrelated checkpoints require a fresh full review instead.
pub fn followup_paths(
    base: &str,
    previous: &str,
    head: &str,
) -> Result<std::collections::HashSet<String>> {
    let previous = resolve_commit(previous, "Vorheriger Review-Stand")?;
    let start = merge_base(base, head)?;
    ensure!(
        merge_base(&previous, head)? == previous && merge_base(&start, &previous)? == start,
        "Vorheriger Review-Stand liegt nicht auf diesem PR. Vollständiges Review ohne --llm-since ausführen"
    );
    Ok(raw_changes(false, &[&previous, head])?
        .into_iter()
        .flat_map(|change| change.old.into_iter().chain(change.new))
        .collect())
}

/// Keep raw paths for test selection before the source filter discards
/// deletions, old rename paths, configuration files and other non-code changes.
pub fn diff_with_paths(
    request: DiffRequest<'_>,
    paths: Option<&mut Vec<String>>,
) -> Result<String> {
    let empty_tree = match request {
        DiffRequest::Worktree { head: None } | DiffRequest::Staged { head: None } => {
            Some(empty_tree()?)
        }
        _ => None,
    };
    let (cached, revisions): (bool, Vec<&str>) = match request {
        DiffRequest::Worktree { head: Some(head) } => (false, vec![head]),
        DiffRequest::Worktree { head: None } => (
            false,
            vec![empty_tree.as_deref().context("Leerer Baum fehlt")?],
        ),
        DiffRequest::Staged { head: Some(head) } => (true, vec![head]),
        DiffRequest::Staged { head: None } => (
            true,
            vec![empty_tree.as_deref().context("Leerer Baum fehlt")?],
        ),
        DiffRequest::Commits { from, to } => {
            ensure!(is_full_oid(from) && is_full_oid(to), "Ungültige Commit-ID");
            (false, vec![from, to])
        }
    };

    let changes = raw_changes(cached, &revisions)?;
    let groups = relevant_path_groups(&changes);
    if let Some(paths) = paths {
        paths.extend(
            changes
                .into_iter()
                .flat_map(|change| change.old.into_iter().chain(change.new)),
        );
    }
    if groups.is_empty() {
        return Ok(String::new());
    }

    let mut bytes = Vec::new();
    let mut start = 0;
    while start < groups.len() {
        let mut end = start;
        let mut size = 0usize;
        while end < groups.len() {
            let next: usize = groups[end].iter().map(|path| path.len() + 1).sum();
            if end > start && size + next > MAX_BATCH_ARG_BYTES {
                break;
            }
            size += next;
            end += 1;
        }
        let remaining = MAX_DIFF_BYTES - bytes.len() as u64;
        let remaining = usize::try_from(remaining).context("Diff-Limit zu groß")?;
        let mut command = diff_command();
        command.args([
            "-a",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--ignore-submodules=all",
            "--find-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--inter-hunk-context=0",
            "--unified=3",
        ]);
        if cached {
            command.arg("--cached");
        }
        command.args(&revisions).arg("--");
        for group in &groups[start..end] {
            command.args(group);
        }
        let output = run_git(command, remaining)?;
        bytes.extend_from_slice(&output);
        start = end;
    }
    String::from_utf8(bytes).context("Diff als UTF-8 lesen")
}

fn validate_rev(rev: &str, label: &str) -> Result<()> {
    ensure!(!rev.is_empty(), "Ungültige {label}: leer");
    ensure!(rev.len() <= MAX_REV_BYTES, "Ungültige {label}: zu lang");
    ensure!(!rev.starts_with('-'), "Ungültige {label}");
    ensure!(!rev.contains(".."), "Ungültige {label}");
    ensure!(
        !rev.chars().any(|c| c.is_control() || c.is_whitespace()),
        "Ungültige {label}: enthält Leerraum oder Steuerzeichen"
    );
    Ok(())
}

fn is_full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn git_command() -> Command {
    git_command_in(None)
}

fn git_command_in(dir: Option<&Path>) -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command
        .arg("--no-pager")
        .arg("--no-lazy-fetch")
        .arg("--no-replace-objects")
        .arg("-c")
        .arg(format!("core.hooksPath={null}"))
        .arg("-c")
        .arg("protocol.allow=never");
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_ATTR_SOURCE")
        .env_remove("GIT_DIFF_OPTS");
    command
}

fn diff_command() -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = git_command();
    command.args([
        "-c",
        "core.quotePath=false",
        "-c",
        "diff.renames=true",
        "-c",
        "diff.renameLimit=1000",
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "-c",
        "diff.relative=false",
        "-c",
        "diff.context=3",
        "-c",
        "diff.interHunkContext=0",
        "-c",
        "diff.srcPrefix=a/",
        "-c",
        "diff.dstPrefix=b/",
        "-c",
        "diff.submodule=short",
        "-c",
        "diff.ignoreSubmodules=all",
        "diff",
    ]);
    command.arg(format!("-O{null}"));
    command
}

fn empty_tree() -> Result<String> {
    let mut command = git_command();
    command.arg("mktree");
    let output = run_git(command, MAX_METADATA_BYTES)
        .context("Leerer Git-Baum konnte nicht erzeugt werden")?;
    let oid = String::from_utf8(output).context("Git lieferte ungültige Baum-ID")?;
    let oid = oid.trim().to_ascii_lowercase();
    ensure!(is_full_oid(&oid), "Git lieferte ungültige Baum-ID");
    Ok(oid)
}

fn run_git(mut command: Command, limit: usize) -> Result<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("Git nicht verfügbar")?;
    let stdout = child.stdout.take().context("Git-Ausgabe fehlt")?;
    let stderr = child.stderr.take().context("Git-Fehlerausgabe fehlt")?;
    let stderr_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.take(64 * 1024).read_to_end(&mut buffer);
        buffer
    });
    let output = read_limited(stdout, limit);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("Git-Prozess fehlgeschlagen")?;
    let stderr = stderr_reader.join().unwrap_or_default();
    let output = output?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        if detail.is_empty() {
            bail!("Git-Befehl fehlgeschlagen: {status}");
        }
        bail!("Git-Befehl fehlgeschlagen: {status}: {detail}");
    }
    Ok(output)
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
                "Git-Ausgabe überschreitet das Limit von {limit} Bytes"
            )));
        }
        output.extend_from_slice(&buffer[..read]);
    }
}

struct RawChange {
    old: Option<String>,
    new: Option<String>,
}

fn raw_changes(cached: bool, revisions: &[&str]) -> Result<Vec<RawChange>> {
    let mut command = diff_command();
    command.args([
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--ignore-submodules=all",
        "--find-renames",
    ]);
    if cached {
        command.arg("--cached");
    }
    command.args(revisions).arg("--");
    let output = run_git(command, MAX_METADATA_BYTES).context("Git-Diff-Liste fehlgeschlagen")?;
    parse_raw(&output)
}

fn parse_raw(data: &[u8]) -> Result<Vec<RawChange>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(data.last() == Some(&0), "Ungültige Git-Rohausgabe");
    let mut fields = data[..data.len() - 1].split(|&byte| byte == 0);
    let mut changes = Vec::new();
    while let Some(meta) = fields.next() {
        ensure!(meta.first() == Some(&b':'), "Ungültige Git-Rohausgabe");
        let meta = std::str::from_utf8(meta).context("Ungültige Git-Rohausgabe")?;
        let columns: Vec<&str> = meta[1..].split(' ').collect();
        ensure!(
            columns.len() == 5 && columns.iter().all(|column| !column.is_empty()),
            "Ungültige Git-Rohausgabe"
        );
        let status = columns[4].as_bytes()[0];
        let first = next_path(&mut fields)?;
        match status {
            b'R' | b'C' => {
                let second = next_path(&mut fields)?;
                changes.push(RawChange {
                    old: Some(first),
                    new: Some(second),
                });
            }
            b'D' => changes.push(RawChange {
                old: Some(first),
                new: None,
            }),
            _ => changes.push(RawChange {
                old: None,
                new: Some(first),
            }),
        }
    }
    Ok(changes)
}

fn next_path<'a>(fields: &mut impl Iterator<Item = &'a [u8]>) -> Result<String> {
    let raw = fields
        .next()
        .context("Ungültige Git-Rohausgabe: Pfad fehlt")?;
    ensure!(!raw.is_empty(), "Ungültige Git-Rohausgabe: leerer Pfad");
    String::from_utf8(raw.to_vec()).context("Diff-Pfad ist kein gültiges UTF-8")
}

fn relevant_path_groups(changes: &[RawChange]) -> Vec<Vec<String>> {
    let mut groups = Vec::new();
    for change in changes {
        let Some(new) = change.new.as_deref() else {
            continue;
        };
        if !diff::is_supported(new) {
            continue;
        }
        let mut group = vec![literal_pathspec(new)];
        if let Some(old) = change.old.as_deref()
            && diff::same_language(old, new)
        {
            group.push(literal_pathspec(old));
        }
        groups.push(group);
    }
    groups
}

fn literal_pathspec(path: &str) -> String {
    format!(":(top,literal){path}")
}

/// Reads the full UTF-8 target content for one repository-relative source path.
///
/// `staged` reads the index, `revision` reads the given local commit, and both
/// unset reads the working tree directly without following symlinks. Returns
/// `None` for non-regular files, symlinks, missing objects, invalid UTF-8 and
/// content above the source size limit.
pub fn source_at(revision: Option<&str>, staged: bool, path: &str) -> Option<String> {
    source_at_in(None, revision, staged, path)
}

fn source_at_in(
    dir: Option<&Path>,
    revision: Option<&str>,
    staged: bool,
    path: &str,
) -> Option<String> {
    if !valid_source_path(path) {
        return None;
    }
    if staged {
        let oid = index_blob(dir, path)?;
        return blob_text(dir, &oid);
    }
    if let Some(revision) = revision {
        let commit = resolve_commit_in(dir, revision, "Quelle").ok()?;
        let oid = tree_blob(dir, &commit, path)?;
        return blob_text(dir, &oid);
    }
    worktree_source(dir, path)
}

fn valid_source_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', ':', '\0'])
        && !path.chars().any(|c| c.is_control())
        && path.split('/').all(|component| {
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.eq_ignore_ascii_case(".git")
        })
}

fn single_record(data: &[u8]) -> Option<&[u8]> {
    if data.is_empty() || data.last() != Some(&0) {
        return None;
    }
    let mut records = data[..data.len() - 1].split(|&byte| byte == 0);
    let first = records.next()?;
    if first.is_empty() || records.next().is_some() {
        return None;
    }
    Some(first)
}

fn parse_blob_entry(record: &[u8], expected_path: &str, index: bool) -> Option<String> {
    let tab = record.iter().position(|&byte| byte == b'\t')?;
    if &record[tab + 1..] != expected_path.as_bytes() {
        return None;
    }
    let meta = std::str::from_utf8(&record[..tab]).ok()?;
    let fields: Vec<&str> = meta.split(' ').collect();
    let (mode, oid) = if index {
        if fields.len() != 3 || fields[2] != "0" {
            return None;
        }
        (fields[0], fields[1])
    } else {
        if fields.len() != 3 || fields[1] != "blob" {
            return None;
        }
        (fields[0], fields[2])
    };
    if !matches!(mode, "100644" | "100755") || !is_full_oid(oid) {
        return None;
    }
    Some(oid.to_ascii_lowercase())
}

fn index_blob(dir: Option<&Path>, path: &str) -> Option<String> {
    let mut command = git_command_in(dir);
    command
        .args(["ls-files", "--stage", "-z", "--full-name", "--"])
        .arg(literal_pathspec(path));
    let output = run_git(command, MAX_METADATA_BYTES).ok()?;
    parse_blob_entry(single_record(&output)?, path, true)
}

fn tree_blob(dir: Option<&Path>, commit: &str, path: &str) -> Option<String> {
    let mut command = git_command_in(dir);
    command
        .args(["ls-tree", "-z", "--full-tree", commit, "--"])
        .arg(literal_pathspec(path));
    let output = run_git(command, MAX_METADATA_BYTES).ok()?;
    parse_blob_entry(single_record(&output)?, path, false)
}

fn blob_text(dir: Option<&Path>, oid: &str) -> Option<String> {
    let mut command = git_command_in(dir);
    command.args(["cat-file", "blob", oid]);
    let bytes = run_git(command, MAX_SOURCE_BYTES as usize).ok()?;
    String::from_utf8(bytes).ok()
}

fn repo_root(dir: Option<&Path>) -> Option<PathBuf> {
    let start = match dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().ok()?,
    };
    if let Ok(mut current) = fs::canonicalize(start) {
        loop {
            if current.join(".git").symlink_metadata().is_ok() {
                return Some(current);
            }
            if !current.pop() {
                break;
            }
        }
    }
    let mut command = git_command_in(dir);
    command.args(["rev-parse", "--show-toplevel"]);
    let output = run_git(command, MAX_SOURCE_BYTES as usize).ok()?;
    let text = String::from_utf8(output).ok()?;
    let root = text.trim_end_matches(['\r', '\n']);
    if root.is_empty() {
        return None;
    }
    Some(PathBuf::from(root))
}

fn worktree_source(dir: Option<&Path>, path: &str) -> Option<String> {
    let mut current = repo_root(dir)?;
    let components: Vec<&str> = path.split('/').collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        let metadata = fs::symlink_metadata(&current).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        if index + 1 < components.len() {
            if !metadata.is_dir() {
                return None;
            }
            continue;
        }
        if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
            return None;
        }
        let file = open_no_follow(&current).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
            return None;
        }
        let bytes = read_limited(file, MAX_SOURCE_BYTES as usize).ok()?;
        return String::from_utf8(bytes).ok();
    }
    None
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    options.custom_flags(0o400000);
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    options.custom_flags(0x0100);
    options.open(path)
}

#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_raw_rename_copy_and_normal_records() {
        let data = b":100644 100644 aaaa bbbb M\0src/a.ts\0:100644 100644 aaaa bbbb R082\0old.txt\0new.ts\0:100644 100644 aaaa bbbb C100\0src/b.ts\0copy/b.ts\0:100644 000000 aaaa 0000 D\0gone.rs\0";
        let changes = parse_raw(data).unwrap();
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].old, None);
        assert_eq!(changes[0].new.as_deref(), Some("src/a.ts"));
        assert_eq!(changes[1].old.as_deref(), Some("old.txt"));
        assert_eq!(changes[1].new.as_deref(), Some("new.ts"));
        assert_eq!(changes[2].old.as_deref(), Some("src/b.ts"));
        assert_eq!(changes[2].new.as_deref(), Some("copy/b.ts"));
        assert_eq!(changes[3].old.as_deref(), Some("gone.rs"));
        assert_eq!(changes[3].new, None);
    }

    #[test]
    fn rejects_malformed_raw_output() {
        assert!(parse_raw(b"").unwrap().is_empty());
        for bad in [
            b"garbage".as_slice(),
            b":100644 100644 aaaa bbbb\0a.ts\0",
            b":100644 100644 aaaa bbbb M\0a.ts",
        ] {
            assert!(parse_raw(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn selects_supported_targets_and_only_same_language_rename_sources() {
        let changes = parse_raw(
            b":100644 100644 aaaa bbbb R082\0old.txt\0new.ts\0:100644 100644 aaaa bbbb R090\0old.js\0web/new.js\0:100644 100644 aaaa bbbb R090\0old.jsx\0typed.tsx\0:100644 100644 aaaa bbbb R090\0old.mts\0typed2.ts\0:100644 100644 aaaa bbbb M\0logo.png\0:100644 100644 aaaa bbbb M\0src/a.RS\0:100644 100644 aaaa bbbb R100\0old.ts\0new.txt\0",
        )
        .unwrap();
        let groups = relevant_path_groups(&changes);
        let flat: Vec<&str> = groups
            .iter()
            .flat_map(|group| group.iter().map(String::as_str))
            .collect();
        assert_eq!(
            flat,
            vec![
                ":(top,literal)new.ts",
                ":(top,literal)web/new.js",
                ":(top,literal)old.js",
                ":(top,literal)typed.tsx",
                ":(top,literal)typed2.ts",
                ":(top,literal)old.mts",
                ":(top,literal)src/a.RS",
            ]
        );
        // A same-language rename keeps source and target in one atomic batch.
        assert_eq!(groups[1].len(), 2);
        assert_eq!(groups[2].len(), 1);
    }

    #[test]
    fn validates_revision_syntax() {
        for bad in [
            "",
            "-x",
            "--all",
            "a..b",
            "a b",
            "a\nb",
            "a\0b",
            &"a".repeat(MAX_REV_BYTES + 1),
        ] {
            assert!(validate_rev(bad, "Test").is_err(), "accepted {bad:?}");
        }
        assert!(validate_rev("HEAD~1", "Test").is_ok());
        assert!(validate_rev("origin/main", "Test").is_ok());
    }

    struct SourceRepo {
        path: PathBuf,
    }

    impl SourceRepo {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("ordnung-source-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            let repo = Self { path };
            repo.git(&["init", "-q"]);
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
            repo.git(&["config", "core.autocrlf", "false"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(&self.path)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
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
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn write(&self, rel: &str, data: impl AsRef<[u8]>) {
            let path = self.path.join(rel);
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
    }

    impl Drop for SourceRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn source_at_reads_worktree_index_and_commit() {
        let repo = SourceRepo::new();
        repo.write("src/a.ts", "base\n");
        let base = repo.commit("base");
        repo.write("src/a.ts", "worktree\n");
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "src/a.ts").as_deref(),
            Some("worktree\n")
        );
        repo.git(&["add", "src/a.ts"]);
        repo.write("src/a.ts", "worktree2\n");
        assert_eq!(
            source_at_in(Some(&repo.path), None, true, "src/a.ts").as_deref(),
            Some("worktree\n")
        );
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "src/a.ts").as_deref(),
            Some("worktree2\n")
        );
        assert_eq!(
            source_at_in(Some(&repo.path), Some(&base), false, "src/a.ts").as_deref(),
            Some("base\n")
        );
        let subdir = repo.path.join("src");
        assert_eq!(
            source_at_in(Some(&subdir), Some("HEAD"), false, "src/a.ts").as_deref(),
            Some("base\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn source_at_never_reads_symlinks_from_worktree() {
        use std::os::unix::fs::symlink;
        let repo = SourceRepo::new();
        repo.write("src/a.ts", "base\n");
        let base = repo.commit("base");
        repo.write("src/a.ts", "worktree\n");
        repo.git(&["add", "src/a.ts"]);
        fs::remove_file(repo.path.join("src/a.ts")).unwrap();
        symlink("/etc/passwd", repo.path.join("src/a.ts")).unwrap();

        assert_eq!(
            source_at_in(Some(&repo.path), Some(&base), false, "src/a.ts").as_deref(),
            Some("base\n")
        );
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "src/a.ts"),
            None
        );
        assert_eq!(
            source_at_in(Some(&repo.path), None, true, "src/a.ts").as_deref(),
            Some("worktree\n")
        );
        repo.git(&["add", "src/a.ts"]);
        assert_eq!(source_at_in(Some(&repo.path), None, true, "src/a.ts"), None);

        symlink(repo.path.join("src"), repo.path.join("linkdir")).unwrap();
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "linkdir/a.ts"),
            None
        );
    }

    #[test]
    fn source_at_enforces_path_and_size_limits() {
        let repo = SourceRepo::new();
        repo.write("src/a.ts", "ok\n");
        repo.commit("init");
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "src/a.ts").as_deref(),
            Some("ok\n")
        );
        for bad in [
            "",
            "../src/a.ts",
            "src/../a.ts",
            "/src/a.ts",
            "src\\a.ts",
            "src/a.ts\0",
            ".git/config",
            "src//a.ts",
        ] {
            assert_eq!(
                source_at_in(Some(&repo.path), None, false, bad),
                None,
                "accepted path {bad:?}"
            );
        }

        repo.write("exact.ts", vec![b'b'; MAX_SOURCE_BYTES as usize]);
        repo.write("large.ts", vec![b'a'; MAX_SOURCE_BYTES as usize + 1]);
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "exact.ts").map(|text| text.len()),
            Some(MAX_SOURCE_BYTES as usize)
        );
        assert_eq!(
            source_at_in(Some(&repo.path), None, false, "large.ts"),
            None
        );
        let head = repo.commit("large");
        assert_eq!(
            source_at_in(Some(&repo.path), Some(&head), false, "large.ts"),
            None
        );
        assert_eq!(
            source_at_in(Some(&repo.path), Some(&head), false, "exact.ts").map(|text| text.len()),
            Some(MAX_SOURCE_BYTES as usize)
        );
        assert_eq!(source_at_in(Some(&repo.path), None, false, "src"), None);
    }
}
