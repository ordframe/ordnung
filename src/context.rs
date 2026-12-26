//! Optional, local cross-file context for AI review.
//!
//! The module deliberately does not call a model and never executes project
//! code. It reads text from the requested Git stand through
//! [`crate::git::source_at`], locates a few related definitions, callers,
//! imports and tests with bounded Git queries, redacts credentials and
//! private-key blocks, and returns numbered excerpts within the byte budget.
//!
//! `budget` is the maximum number of UTF-8 bytes across all returned excerpt
//! strings (paths and warnings are not counted). A zero budget disables the
//! feature completely and returns without starting any subprocess.

use crate::diff;
use crate::git;
use crate::model::FileDiff;
use globset::GlobSet;
use regex::{Captures, Regex};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    process::{Command, Stdio},
    sync::LazyLock,
    thread,
};

// Search and output limits. These are intentionally small and independent of
// the user budget so that a huge repository cannot turn opt-in context into an
// unbounded scan.
const MAX_TRACKED_FILES: usize = 50_000;
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_GREP_BYTES: usize = 256 * 1024;
const MAX_GREP_RECORDS: usize = 2_048;
const MAX_GREP_PATHS: usize = 384;
const MAX_SYMBOLS: usize = 24;
const MAX_GREP_PATTERNS: usize = 24;
const MAX_CANDIDATE_FILES: usize = 64;
const MAX_CANDIDATE_SCAN_BYTES: usize = 12 * 1024 * 1024;
const MAX_WARNINGS: usize = 20;
const MAX_LINE_NUMBER: u32 = 10_000_000;
const MAX_SYMBOL_LEN: usize = 64;
const MAX_REVISION_LEN: usize = 4096;

const CHANGE_RADIUS: u32 = 4;
const REFERENCE_RADIUS: i64 = 3;
const ENCLOSING_LOOKBACK: u32 = 200;
const MAX_PRIMARY_CANDIDATE_LINES: usize = 320;
const MAX_CROSS_CANDIDATE_LINES: usize = 96;
const MAX_TOP_MATCHES_PER_FILE: usize = 8;
const MAX_IMPORT_FALLBACK_LINES: usize = 12;
const MAX_IMPORT_FILES: usize = 24;
const MAX_IMPORT_NAMES: usize = 96;
const MAX_IMPORT_HOPS: usize = 2;
const MAX_ORIGINS_PER_SYMBOL: usize = 4;
const MAX_SECOND_HOP_SYMBOLS: usize = 8;
const MAX_SCAN_ROUNDS: usize = 2;
const MAX_STAR_EXPORTS: usize = 8;
const MAX_EXPORT_ITEMS: usize = 64;
const MAX_CALLER_RESOLUTIONS_PER_FILE: usize = 4;
const MAX_LOCAL_ALIASES_PER_FILE: usize = 8;

const REDACTED: &str = "[REDACTED]";
const REDACTED_PRIVATE_KEY: &str = "[REDACTED: private key]";

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Collects local, deterministic cross-file context for the changed files.
///
/// `revision` selects an explicit local commit, `staged` selects the index,
/// and neither selects the working tree. As in [`git::source_at`], `staged`
/// takes precedence if both are supplied. Only regular, versioned, supported
/// source files are read; excluded paths and symlinks are never emitted.
pub fn collect(
    files: &[FileDiff],
    revision: Option<&str>,
    staged: bool,
    excluded: &GlobSet,
    budget: usize,
) -> (Vec<(String, String)>, Vec<String>) {
    if budget == 0 || files.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut warnings = Warnings::default();
    let Some(mode) = snapshot_mode(revision, staged) else {
        warnings.add("Kontext übersprungen: ungültiger Git-Stand".into());
        return (Vec::new(), warnings.finish());
    };

    let regular = match list_regular_files(&mode) {
        Ok(regular) => regular,
        Err(kind) => {
            warnings.add(kind.list_warning().into());
            return (Vec::new(), warnings.finish());
        }
    };

    // Group duplicate diff entries for the same path so that each path gets
    // exactly one excerpt.
    let mut grouped: Vec<(&str, BTreeSet<u32>)> = Vec::new();
    let mut group_at: BTreeMap<&str, usize> = BTreeMap::new();
    for file in files {
        if excluded.is_match(&file.path) {
            continue;
        }
        if !safe_path(&file.path) {
            warnings.add("Kontext für eine Änderungsdatei übersprungen: ungültiger Pfad".into());
            continue;
        }
        if !diff::is_supported(&file.path) {
            continue;
        }
        if !regular.contains(&file.path) {
            warnings.add(
                "Kein Kontext für eine Änderungsdatei: keine reguläre versionierte Datei am Git-Stand"
                    .into(),
            );
            continue;
        }
        let index = *group_at.entry(file.path.as_str()).or_insert_with(|| {
            grouped.push((file.path.as_str(), BTreeSet::new()));
            grouped.len() - 1
        });
        for added in &file.added {
            if added.number > 0 && added.number <= MAX_LINE_NUMBER {
                grouped[index].1.insert(added.number);
            }
        }
    }

    let mut primary_entries: Vec<ContextEntry> = Vec::new();
    let mut primary_paths: BTreeSet<String> = BTreeSet::new();
    let mut symbols: BTreeMap<String, u32> = BTreeMap::new();
    let mut definition_hints: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut caller_alias_modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut import_targets: BTreeSet<String> = BTreeSet::new();
    let mut resolver = GraphResolver::new(&mode, revision, staged, &regular, excluded);

    for (path, changed_numbers) in grouped {
        let Some(source) = read_source(&mode, revision, staged, path) else {
            warnings.add(
                "Kein Kontext für eine Änderungsdatei: Datei fehlt, ist kein regulärer Text oder zu groß"
                    .into(),
            );
            continue;
        };
        let raw_lines = source_lines(&source);
        if raw_lines.is_empty() {
            warnings.add("Kein Kontext für eine Änderungsdatei: Datei ist leer".into());
            continue;
        }
        let safe_lines = sanitize_lines(&raw_lines);
        let line_count = raw_lines.len() as u32;
        let changed: Vec<u32> = changed_numbers
            .into_iter()
            .filter(|number| *number <= line_count)
            .collect();
        if changed.is_empty() {
            warnings.add(
                "Kein Kontext für eine Änderungsdatei: keine gültige Änderungszeile am Git-Stand"
                    .into(),
            );
            continue;
        }
        let changed_set: BTreeSet<u32> = changed.iter().copied().collect();

        // Build the local window around the added lines. Changed lines sort
        // before context lines so even a small budget reaches the change.
        let mut local_ranks: BTreeMap<u32, Rank> = BTreeMap::new();
        for &number in &changed {
            let low = number.saturating_sub(CHANGE_RADIUS).max(1);
            let high = number.saturating_add(CHANGE_RADIUS).min(line_count);
            for line in low..=high {
                let distance = line.abs_diff(number);
                let rank = if distance == 0 {
                    (0, 0, 0, line)
                } else {
                    (1, 0, distance, line)
                };
                local_ranks
                    .entry(line)
                    .and_modify(|old| *old = (*old).min(rank))
                    .or_insert(rank);
            }
        }
        let mut ordered_local: Vec<(u32, Rank)> = local_ranks.into_iter().collect();
        ordered_local.sort_by_key(|(line, rank)| (*rank, *line));
        if ordered_local.len() > MAX_PRIMARY_CANDIDATE_LINES {
            ordered_local.truncate(MAX_PRIMARY_CANDIDATE_LINES);
            warnings.add(format!(
                "Kontextfenster für {} nach Zeilenlimit gekürzt",
                safe_label(path)
            ));
        }
        let mut lines: BTreeMap<u32, CandidateLine> = BTreeMap::new();
        for (line, rank) in &ordered_local {
            lines.insert(
                *line,
                CandidateLine {
                    text: safe_lines[*line as usize - 1].clone(),
                    rank: *rank,
                },
            );
        }
        primary_paths.insert(path.to_string());
        // The changed lines are already sent with the diff. Do not spend
        // context budget on a primary excerpt that would only duplicate them;
        // this commonly happens for one-line functions or fully new files.
        let only_added_lines = lines.keys().all(|line| changed_set.contains(line));
        if !only_added_lines {
            primary_entries.push(ContextEntry {
                path: path.to_string(),
                lines: lines.clone(),
                score: i64::MAX,
            });
        }

        // Definitions already visible in the changed window.
        for (line, candidate) in &lines {
            if is_private_placeholder(&candidate.text) {
                continue;
            }
            for name in definitions_in_line(&candidate.text) {
                let weight = if changed_set.contains(line) { 98 } else { 88 };
                insert_symbol(&mut symbols, &name, weight);
                definition_hints
                    .entry(name)
                    .or_default()
                    .insert(path.to_string());
            }
        }

        // Calls on added lines.
        for &number in &changed {
            let text = &safe_lines[number as usize - 1];
            if is_private_placeholder(text) {
                continue;
            }
            for name in call_names_in_line(text) {
                if name.len() >= 3 && !is_ignored_call(&name) {
                    insert_symbol(&mut symbols, &name, 72);
                }
            }
        }

        // The nearest preceding definition is usually the enclosing function
        // or method whose callers are relevant even when the change is deep in
        // the body.
        for &number in &changed {
            let start = number.saturating_sub(ENCLOSING_LOOKBACK).max(1);
            for line in (start..number).rev() {
                let text = &safe_lines[line as usize - 1];
                if is_private_placeholder(text) {
                    continue;
                }
                let names = definitions_in_line(text);
                if !names.is_empty() {
                    for name in names.into_iter().take(2) {
                        insert_symbol(&mut symbols, &name, 84);
                        definition_hints
                            .entry(name)
                            .or_default()
                            .insert(path.to_string());
                    }
                    break;
                }
            }
        }

        let imports = collect_imports(&raw_lines, path, &regular, excluded);
        let changed_texts: Vec<&str> = changed
            .iter()
            .map(|number| safe_lines[*number as usize - 1].as_str())
            .collect();
        for name in &imports.names {
            if name.len() >= 2
                && changed_texts
                    .iter()
                    .any(|text| contains_identifier(text, name))
            {
                insert_symbol(&mut symbols, name, 90);
            }
        }
        for target in &imports.paths {
            if target != path
                && !primary_paths.contains(target)
                && regular.contains(target)
                && diff::is_supported(target)
                && !excluded.is_match(target)
            {
                import_targets.insert(target.clone());
            }
        }
        // Resolve local bindings through at most two module hops so aliases
        // and barrels point at the original definition instead of a same-name
        // export line.
        for binding in &imports.bindings {
            let local_used = changed_texts
                .iter()
                .any(|text| contains_identifier(text, &binding.local));
            let imported_used = changed_texts
                .iter()
                .any(|text| contains_identifier(text, &binding.imported));
            if !local_used && !imported_used {
                continue;
            }
            if local_used && is_binding_name(&binding.local) {
                insert_symbol(&mut symbols, &binding.local, 92);
            }
            if imported_used && is_binding_name(&binding.imported) {
                insert_symbol(&mut symbols, &binding.imported, 90);
            }
            let origins = resolver.resolve_symbol(&binding.target, &binding.imported);
            for origin in origins {
                if origin.path == path || !resolver.allowed(&origin.path) {
                    continue;
                }
                import_targets.insert(origin.path.clone());
                if origin.symbol == "*" || !valid_symbol(&origin.symbol) {
                    continue;
                }
                insert_symbol(
                    &mut symbols,
                    &origin.symbol,
                    if local_used || imported_used { 89 } else { 82 },
                );
                definition_hints
                    .entry(origin.symbol)
                    .or_default()
                    .insert(origin.path);
            }
        }
    }

    import_targets.retain(|target| {
        !primary_paths.contains(target)
            && !excluded.is_match(target)
            && regular.contains(target)
            && diff::is_supported(target)
    });
    if resolver.limited {
        warnings.add("Kontextsuche nach Scanlimit begrenzt".into());
    }
    if primary_entries.is_empty() && import_targets.is_empty() && symbols.is_empty() {
        return (Vec::new(), warnings.finish());
    }

    let mut cross_entries: Vec<ContextEntry> = Vec::new();
    let initial_symbols = selected_symbols(&symbols, &definition_hints);
    if !initial_symbols.is_empty() || !import_targets.is_empty() {
        let mut module_patterns: Vec<String> = Vec::new();
        for path in &primary_paths {
            let Some(file) = path.rsplit('/').next() else {
                continue;
            };
            let Some((stem, _)) = file.rsplit_once('.') else {
                continue;
            };
            if stem.len() >= 2 && stem.len() < MAX_SYMBOL_LEN && stem != "index" {
                let pattern = format!("/{stem}");
                if module_patterns.len() < 4 && !module_patterns.contains(&pattern) {
                    module_patterns.push(pattern);
                }
            }
        }
        let pattern_names: BTreeSet<String> = initial_symbols
            .iter()
            .map(|symbol| symbol.text.clone())
            .collect();
        let mut grep_paths: BTreeSet<String> = BTreeSet::new();
        if !initial_symbols.is_empty() || !module_patterns.is_empty() {
            match grep_paths_bounded(&mode, &initial_symbols, &module_patterns) {
                Ok((paths, limited)) => {
                    grep_paths = paths;
                    if limited {
                        warnings.add("Kontextsuche nach Trefferlimit begrenzt".into());
                    }
                }
                Err(GitError::Limited) => {
                    warnings.add("Kontextsuche wegen Ausgabelimit abgebrochen".into());
                }
                Err(GitError::Failed) => {
                    warnings.add("Kontextsuche fehlgeschlagen".into());
                }
            }
        }

        let mut queued: Vec<String> = {
            let mut candidate_set = import_targets.clone();
            for path in grep_paths {
                if safe_path(&path)
                    && !primary_paths.contains(&path)
                    && !excluded.is_match(&path)
                    && diff::is_supported(&path)
                    && regular.contains(&path)
                {
                    candidate_set.insert(path);
                }
            }
            candidate_set.into_iter().collect()
        };
        sort_candidates(&mut queued, &import_targets);
        if queued.len() > MAX_CANDIDATE_FILES {
            queued.truncate(MAX_CANDIDATE_FILES);
            warnings.add(format!(
                "Kontextsuche auf {MAX_CANDIDATE_FILES} Kandidatendateien begrenzt"
            ));
        }

        let primary_languages: BTreeSet<&str> = primary_paths
            .iter()
            .filter_map(|path| language_of(path))
            .collect();
        let primary_dirs: BTreeSet<&str> = primary_paths
            .iter()
            .filter_map(|path| path.rsplit_once('/').map(|(dir, _)| dir))
            .collect();

        let mut processed_paths: BTreeSet<String> = BTreeSet::new();
        let mut skipped_unreadable = 0usize;
        let mut pending_aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut scan_limited = resolver.limited;
        let mut limit_warned = false;

        for scan_round in 0..MAX_SCAN_ROUNDS {
            let scan_symbols = selected_symbols(&symbols, &definition_hints);
            if queued.is_empty() {
                break;
            }
            let mut batch = std::mem::take(&mut queued);
            sort_candidates(&mut batch, &import_targets);
            for path in batch {
                if processed_paths.contains(&path) || primary_paths.contains(&path) {
                    continue;
                }
                processed_paths.insert(path.clone());
                if scan_limited {
                    if !limit_warned {
                        warnings.add("Kontextsuche nach Scanlimit begrenzt".into());
                        limit_warned = true;
                    }
                    break;
                }
                let outcome = scan_candidate(
                    &mut resolver,
                    &path,
                    &scan_symbols,
                    &definition_hints,
                    &caller_alias_modules,
                    &import_targets,
                    &primary_languages,
                    &primary_dirs,
                    &mut pending_aliases,
                );
                if outcome.limited {
                    scan_limited = true;
                    if !limit_warned {
                        warnings.add("Kontextsuche nach Scanlimit begrenzt".into());
                        limit_warned = true;
                    }
                    break;
                }
                if outcome.unreadable {
                    skipped_unreadable += 1;
                }
                if let Some(entry) = outcome.entry {
                    cross_entries.push(entry);
                }
            }

            if scan_round + 1 >= MAX_SCAN_ROUNDS || pending_aliases.is_empty() {
                break;
            }
            let aliases = std::mem::take(&mut pending_aliases);
            let mut second_hop_symbols: Vec<Symbol> = Vec::new();
            for (alias, modules) in aliases {
                if !valid_symbol(&alias) {
                    continue;
                }
                let modules: BTreeSet<String> = modules
                    .into_iter()
                    .filter(|module| {
                        !primary_paths.contains(module)
                            && resolver.allowed(module)
                            && processed_paths.contains(module)
                    })
                    .collect();
                if modules.is_empty() {
                    continue;
                }
                caller_alias_modules
                    .entry(alias.clone())
                    .or_default()
                    .extend(modules);
                insert_symbol(&mut symbols, &alias, 89);
                if !pattern_names.contains(&alias)
                    && second_hop_symbols.len() < MAX_SECOND_HOP_SYMBOLS
                {
                    second_hop_symbols.push(Symbol {
                        text: alias,
                        weight: 89,
                        definition_paths: Vec::new(),
                    });
                }
            }
            if second_hop_symbols.is_empty() {
                break;
            }
            match grep_paths_bounded(&mode, &second_hop_symbols, &[]) {
                Ok((paths, limited)) => {
                    if limited {
                        warnings.add("Kontextsuche nach Trefferlimit begrenzt".into());
                    }
                    for path in paths {
                        if processed_paths.contains(&path)
                            || primary_paths.contains(&path)
                            || !safe_path(&path)
                            || excluded.is_match(&path)
                            || !regular.contains(&path)
                            || !diff::is_supported(&path)
                        {
                            continue;
                        }
                        if processed_paths.len() + queued.len() >= MAX_CANDIDATE_FILES {
                            warnings.add(format!(
                                "Kontextsuche auf {MAX_CANDIDATE_FILES} Kandidatendateien begrenzt"
                            ));
                            break;
                        }
                        if !queued.iter().any(|queued| queued == &path) {
                            queued.push(path);
                        }
                    }
                }
                Err(GitError::Limited) => {
                    warnings.add("Kontextsuche wegen Ausgabelimit abgebrochen".into());
                }
                Err(GitError::Failed) => {
                    warnings.add("Kontextsuche fehlgeschlagen".into());
                }
            }
        }
        if skipped_unreadable > 0 {
            warnings.add(format!(
                "{skipped_unreadable} Kontextkandidat(en) wegen Größe, Kodierung oder Dateityp übersprungen"
            ));
        }
    }

    // Deterministic rank: changed files first (input order), then related
    // files by score and path.
    cross_entries.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
    let mut entries = primary_entries;
    entries.extend(cross_entries);
    let had_entries = !entries.is_empty();

    let (selected, omitted) = allocate(entries, budget);
    if omitted {
        warnings.add("Kontextausgabe nach Budget gekürzt".into());
    }
    if selected.is_empty() && had_entries {
        warnings.add("Kontextbudget reicht nicht für mindestens eine Kontextzeile".into());
    }

    let output = selected
        .into_iter()
        .map(|(path, snippet)| (safe_label(&path), snippet))
        .collect();
    (output, warnings.finish())
}

// ---------------------------------------------------------------------------
// Git access and exact snapshots
// ---------------------------------------------------------------------------

enum Mode {
    Worktree,
    Staged,
    Commit(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitError {
    Limited,
    Failed,
}

impl GitError {
    fn list_warning(self) -> &'static str {
        match self {
            GitError::Limited => "Kontext nicht verfügbar: Git-Dateiliste überschreitet das Limit",
            GitError::Failed => "Kontext nicht verfügbar: Git-Dateiliste nicht lesbar",
        }
    }
}

fn snapshot_mode(revision: Option<&str>, staged: bool) -> Option<Mode> {
    if staged {
        return Some(Mode::Staged);
    }
    match revision {
        None => Some(Mode::Worktree),
        Some(revision) => resolve_commit(revision).map(Mode::Commit),
    }
}

fn read_source(mode: &Mode, revision: Option<&str>, staged: bool, path: &str) -> Option<String> {
    match mode {
        Mode::Worktree => git::source_at(None, false, path),
        Mode::Staged => git::source_at(revision, staged, path),
        Mode::Commit(oid) => git::source_at(Some(oid), false, path),
    }
}

fn valid_revision(revision: &str) -> bool {
    !revision.is_empty()
        && revision.len() <= MAX_REVISION_LEN
        && !revision.starts_with('-')
        && !revision.contains("..")
        && !revision
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
}

fn resolve_commit(revision: &str) -> Option<String> {
    if !valid_revision(revision) {
        return None;
    }
    let mut command = git_command();
    command
        .args(["rev-parse", "--verify", "--end-of-options"])
        .arg(format!("{revision}^{{commit}}"));
    let output = run_git(command, MAX_LIST_BYTES, false).ok()?;
    let oid = String::from_utf8(output).ok()?;
    let oid = oid.trim().to_ascii_lowercase();
    is_full_oid(&oid).then_some(oid)
}

fn is_full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn git_command() -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new("git");
    command
        .arg("--no-pager")
        .arg("--no-lazy-fetch")
        .arg("--no-replace-objects")
        .arg("-c")
        .arg(format!("core.hooksPath={null}"))
        .arg("-c")
        .arg("protocol.allow=never")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.quotePath=false")
        .arg("-c")
        .arg("color.ui=false")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_ATTR_SOURCE")
        .env_remove("GIT_DIFF_OPTS");
    command
}

fn run_git(mut command: Command, limit: usize, accept_no_match: bool) -> Result<Vec<u8>, GitError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|_| GitError::Failed)?;
    let stdout = child.stdout.take().ok_or(GitError::Failed)?;
    let stderr = child.stderr.take();
    let stderr_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(stderr) = stderr {
            let _ = stderr.take(16 * 1024).read_to_end(&mut buffer);
        }
        buffer
    });
    let output = read_limited(stdout, limit);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| GitError::Failed)?;
    let _ = stderr_reader.join();
    let bytes = output.map_err(|_| GitError::Limited)?;
    let accepted = status.success() || (accept_no_match && status.code() == Some(1));
    if !accepted {
        return Err(GitError::Failed);
    }
    Ok(bytes)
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
            return Err(io::Error::other("Git-Ausgabe überschreitet Limit"));
        }
        output.extend_from_slice(&buffer[..read]);
    }
}

fn list_regular_files(mode: &Mode) -> Result<BTreeSet<String>, GitError> {
    let data = match mode {
        Mode::Staged | Mode::Worktree => {
            let mut command = git_command();
            command.args(["ls-files", "--stage", "-z", "--full-name", "--", ":(top)"]);
            run_git(command, MAX_LIST_BYTES, false)?
        }
        Mode::Commit(oid) => {
            let mut command = git_command();
            command.args([
                "ls-tree",
                "-r",
                "-z",
                "--full-tree",
                oid.as_str(),
                "--",
                ":(top)",
            ]);
            run_git(command, MAX_LIST_BYTES, false)?
        }
    };
    if data.is_empty() {
        return Ok(BTreeSet::new());
    }
    if data.last() != Some(&0) {
        return Err(GitError::Failed);
    }
    let mut regular = BTreeSet::new();
    for record in data[..data.len() - 1].split(|&byte| byte == 0) {
        let Some(tab) = record.iter().position(|&byte| byte == b'\t') else {
            return Err(GitError::Failed);
        };
        let meta = std::str::from_utf8(&record[..tab]).map_err(|_| GitError::Failed)?;
        let fields: Vec<&str> = meta.split(' ').collect();
        let path = std::str::from_utf8(&record[tab + 1..]).ok();
        let is_regular = match mode {
            Mode::Staged | Mode::Worktree => {
                fields.len() == 3
                    && matches!(fields[0], "100644" | "100755")
                    && fields[2] == "0"
                    && is_full_oid(fields[1])
            }
            Mode::Commit(_) => {
                fields.len() == 3
                    && fields[1] == "blob"
                    && matches!(fields[0], "100644" | "100755")
                    && is_full_oid(fields[2])
            }
        };
        if is_regular
            && let Some(path) = path
            && safe_path(path)
        {
            regular.insert(path.to_string());
            if regular.len() > MAX_TRACKED_FILES {
                return Err(GitError::Limited);
            }
        }
    }
    Ok(regular)
}

fn grep_paths_bounded(
    mode: &Mode,
    symbols: &[Symbol],
    extra_patterns: &[String],
) -> Result<(BTreeSet<String>, bool), GitError> {
    let pattern_limit = MAX_GREP_PATTERNS.saturating_sub(extra_patterns.len());
    let mut patterns: Vec<&str> = symbols
        .iter()
        .take(pattern_limit)
        .map(|symbol| symbol.text.as_str())
        .collect();
    patterns.extend(extra_patterns.iter().map(String::as_str));
    patterns.retain(|pattern| {
        !pattern.is_empty()
            && pattern.len() <= MAX_SYMBOL_LEN
            && !pattern.contains(['\0', '\r', '\n'])
            && !pattern.starts_with('-')
    });
    if patterns.is_empty() {
        return Ok((BTreeSet::new(), false));
    }

    let mut command = git_command();
    command.args([
        "-c",
        "color.grep=false",
        "grep",
        "--no-color",
        "-a",
        "-l",
        "-z",
        "-F",
        "--full-name",
    ]);
    if matches!(mode, Mode::Staged) {
        command.arg("--cached");
    }
    for pattern in &patterns {
        command.arg("-e").arg(pattern);
    }
    match mode {
        Mode::Commit(oid) => {
            command.arg(oid);
        }
        Mode::Staged | Mode::Worktree => {}
    }
    command.arg("--").arg(":(top)");
    let data = run_git(command, MAX_GREP_BYTES, true)?;
    if data.is_empty() {
        return Ok((BTreeSet::new(), false));
    }
    if data.last() != Some(&0) {
        return Err(GitError::Failed);
    }
    let mut paths = BTreeSet::new();
    let mut limited = false;
    for (index, record) in data[..data.len() - 1].split(|&byte| byte == 0).enumerate() {
        if index >= MAX_GREP_RECORDS {
            limited = true;
            break;
        }
        // With a tree-ish, `git grep -l -z` prefixes every path with
        // `<tree-ish>:`. Strip the exact resolved commit ID before parsing.
        let record = match mode {
            Mode::Commit(oid) => {
                let prefix = format!("{oid}:");
                match record.strip_prefix(prefix.as_bytes()) {
                    Some(rest) => rest,
                    None => return Err(GitError::Failed),
                }
            }
            Mode::Staged | Mode::Worktree => record,
        };
        if let Ok(path) = std::str::from_utf8(record)
            && safe_path(path)
        {
            paths.insert(path.to_string());
            if paths.len() >= MAX_GREP_PATHS {
                limited = true;
                break;
            }
        }
    }
    Ok((paths, limited))
}

// ---------------------------------------------------------------------------
// Safe paths and redaction
// ---------------------------------------------------------------------------

fn safe_path(path: &str) -> bool {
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

fn safe_label(path: &str) -> String {
    redact_text(path).0
}

static PRIVATE_KEY_BEGIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").expect("valid regex")
});
static PRIVATE_KEY_END_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").expect("valid regex")
});
static URL_CREDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/\s:@]+):([^/\s@]+)@").expect("valid regex")
});
static BEARER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBearer\s+([A-Za-z0-9._~+/=-]{8,})").expect("valid regex"));
static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:sk-(?:proj-|live-|test-|ant-)?[A-Za-z0-9_-]{16,}|sk_live_[A-Za-z0-9]{16,}|rk_live_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|xox[baprs]-[A-Za-z0-9-]{10,}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{20,})\b").expect("valid regex")
});
static JWT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b")
        .expect("valid regex")
});
static QUOTED_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\b(?:password|passwd|pwd|passphrase|secret|client[_-]?secret|api[_-]?key|apikey|access[_-]?key|secret[_-]?key|private[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|token|credential)\b["']?\s*(?:=|:|=>)\s*["'])([^"'\s]{6,})(["'])"#).expect("valid regex")
});
static UNQUOTED_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\b(?:password|passwd|pwd|passphrase|secret|client[_-]?secret|api[_-]?key|apikey|access[_-]?key|secret[_-]?key|private[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token)\b\s*(?:=|:)\s*)([^\s"'`()\[\]{};,]{6,})"#).expect("valid regex")
});

fn is_placeholder_secret(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || value.starts_with("[REDACTED")
        || value.starts_with('$')
        || value.starts_with("{{")
        || value.starts_with('<')
        || value.starts_with("%(")
    {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("process.env")
        || lower.starts_with("os.environ")
        || lower.starts_with("system.getenv")
        || lower.starts_with("std::env")
        || lower.starts_with("env.")
        || lower.contains("getenv")
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "string"
            | "number"
            | "boolean"
            | "unknown"
            | "any"
            | "void"
            | "never"
            | "object"
            | "true"
            | "false"
            | "null"
            | "none"
            | "undefined"
            | "config"
            | "options"
            | "required"
            | "optional"
    )
}

/// Redacts credentials and key markers in one line or label. Private-key
/// blocks spanning lines are handled by [`sanitize_lines`].
fn redact_text(input: &str) -> (String, usize) {
    let mut changes = 0usize;
    let mut text = input.to_string();

    let mut changed = false;
    let next = PRIVATE_KEY_BEGIN_RE
        .replace_all(&text, |_: &Captures| {
            changed = true;
            REDACTED_PRIVATE_KEY
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }
    let mut changed = false;
    let next = PRIVATE_KEY_END_RE
        .replace_all(&text, |_: &Captures| {
            changed = true;
            REDACTED_PRIVATE_KEY
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }

    let mut changed = false;
    let next = URL_CREDS_RE
        .replace_all(&text, |caps: &Captures| {
            if caps[3].starts_with("[REDACTED") {
                return caps[0].to_string();
            }
            changed = true;
            format!("{}{}:{}@", &caps[1], &caps[2], REDACTED)
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }

    let mut changed = false;
    let next = BEARER_RE
        .replace_all(&text, |caps: &Captures| {
            if caps[1].starts_with("[REDACTED") {
                return caps[0].to_string();
            }
            changed = true;
            format!("Bearer {REDACTED}")
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }

    if TOKEN_RE.is_match(&text) {
        let next = TOKEN_RE.replace_all(&text, REDACTED).into_owned();
        if next != text {
            text = next;
            changes += 1;
        }
    }
    if JWT_RE.is_match(&text) {
        let next = JWT_RE.replace_all(&text, REDACTED).into_owned();
        if next != text {
            text = next;
            changes += 1;
        }
    }

    let mut changed = false;
    let next = QUOTED_ASSIGN_RE
        .replace_all(&text, |caps: &Captures| {
            if is_placeholder_secret(&caps[2]) {
                return caps[0].to_string();
            }
            changed = true;
            format!("{}{}{}", &caps[1], REDACTED, &caps[3])
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }

    let mut changed = false;
    let next = UNQUOTED_ASSIGN_RE
        .replace_all(&text, |caps: &Captures| {
            if is_placeholder_secret(&caps[2]) {
                return caps[0].to_string();
            }
            changed = true;
            format!("{}{}", &caps[1], REDACTED)
        })
        .into_owned();
    if changed {
        text = next;
        changes += 1;
    }

    (text, changes)
}

fn is_private_placeholder(text: &str) -> bool {
    text == REDACTED_PRIVATE_KEY
}

fn sanitize_lines(raw_lines: &[&str]) -> Vec<String> {
    let mut result = Vec::with_capacity(raw_lines.len());
    let mut in_key_block = false;
    for line in raw_lines {
        let begin = PRIVATE_KEY_BEGIN_RE.is_match(line);
        let end = PRIVATE_KEY_END_RE.is_match(line);
        if in_key_block || begin || end {
            result.push(REDACTED_PRIVATE_KEY.to_string());
            if end {
                in_key_block = false;
            } else if begin {
                in_key_block = true;
            }
        } else {
            result.push(redact_text(line).0);
        }
    }
    result
}

fn source_lines(source: &str) -> Vec<&str> {
    if source.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = source
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if source.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn language_of(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "ts" | "tsx" | "mts" | "cts" => Some("ts"),
        "js" | "jsx" | "mjs" | "cjs" => Some("js"),
        "php" => Some("php"),
        "rs" => Some("rs"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Excerpt allocation and rendering
// ---------------------------------------------------------------------------

type Rank = (u8, u32, u32, u32);

#[derive(Clone)]
struct CandidateLine {
    text: String,
    rank: Rank,
}

#[derive(Clone)]
struct Symbol {
    text: String,
    weight: u32,
    definition_paths: Vec<String>,
}

struct ContextEntry {
    path: String,
    lines: BTreeMap<u32, CandidateLine>,
    score: i64,
}

struct SelectedEntry {
    path: String,
    lines: BTreeMap<u32, String>,
    order: Vec<u32>,
}

fn render_lines(lines: &BTreeMap<u32, String>) -> String {
    let mut out = String::new();
    let mut previous: Option<u32> = None;
    for (number, text) in lines {
        if let Some(previous) = previous {
            if *number != previous.saturating_add(1) {
                out.push_str("...\n");
            } else {
                out.push('\n');
            }
        }
        out.push_str(&number.to_string());
        out.push_str(": ");
        out.push_str(text);
        previous = Some(*number);
    }
    out
}

fn allocate(mut entries: Vec<ContextEntry>, budget: usize) -> (Vec<(String, String)>, bool) {
    let mut selected: Vec<SelectedEntry> = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        let mut order: Vec<(Rank, u32)> = entry
            .lines
            .iter()
            .map(|(line, candidate)| (candidate.rank, *line))
            .collect();
        order.sort_by_key(|(rank, line)| (*rank, *line));
        let order: Vec<u32> = order.into_iter().map(|(_, line)| line).collect();
        if order.is_empty() {
            continue;
        }
        let lines = entry
            .lines
            .into_iter()
            .map(|(line, candidate)| (line, candidate.text))
            .collect();
        selected.push(SelectedEntry {
            path: entry.path,
            lines,
            order,
        });
    }

    let mut chosen: Vec<BTreeMap<u32, String>> = vec![BTreeMap::new(); selected.len()];
    let mut rendered: Vec<String> = vec![String::new(); selected.len()];
    let mut pointers = vec![0usize; selected.len()];
    let mut remaining = budget;
    let mut omitted = false;

    // Round-robin line allocation keeps one large changed file from starving
    // small caller or test files. Rendering is recomputed so the exact byte
    // limit (including line numbers and gap markers) is honoured.
    loop {
        let mut progress = false;
        for (index, entry) in selected.iter().enumerate() {
            while pointers[index] < entry.order.len() {
                let line = entry.order[pointers[index]];
                pointers[index] += 1;
                if chosen[index].contains_key(&line) {
                    continue;
                }
                let text = entry.lines.get(&line).expect("candidate line exists");
                chosen[index].insert(line, text.clone());
                let candidate = render_lines(&chosen[index]);
                let growth = candidate.len().saturating_sub(rendered[index].len());
                if growth <= remaining {
                    remaining -= growth;
                    rendered[index] = candidate;
                    progress = true;
                } else {
                    chosen[index].remove(&line);
                    omitted = true;
                }
                // One attempt per entry per round preserves fairness.
                break;
            }
        }
        if !progress {
            break;
        }
    }

    let output = selected
        .into_iter()
        .zip(rendered)
        .filter(|(_, snippet)| !snippet.is_empty())
        .map(|(entry, snippet)| (entry.path, snippet))
        .collect();
    (output, omitted)
}

// ---------------------------------------------------------------------------
// Lightweight lexical heuristics (no parser and no execution)
// ---------------------------------------------------------------------------

static IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_$][A-Za-z0-9_$]*").expect("valid regex"));
static CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:::<[^>\n]{0,80}>|<[^>\n]{0,80}>)?\s*\(")
        .expect("valid regex")
});
static DEF_FUNCTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:async\s+)?(?:pub(?:\([^)]*\))?\s+)?(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:function\s*\*?|fn|def)\s+&?([A-Za-z_$][A-Za-z0-9_$]*)")
        .expect("valid regex")
});
static DEF_VAR_FUNCTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=\n]+)?=\s*(?:async\s+)?(?:function\b|(?:<[^>\n]{0,80}>\s*)?(?:\([^)\n]*\)|[A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=\n]+)?=>)")
        .expect("valid regex")
});
static DEF_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:class|struct|enum|trait|interface|type)\s+([A-Za-z_$][A-Za-z0-9_$]*)")
        .expect("valid regex")
});
static DEF_METHOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?x)^\s*(?:(?:pub(?:\([^)]*\))?|public|protected|private|static|async|abstract|final|override|unsafe|extern(?:\s+"[^"]*")?|const|default|readonly|declare|export|virtual)\s+)*(?:(?:function|fn)\s+&?)?([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>\n]{0,100}>)?\s*\([^;{}\n]*\)\s*(?::[^{\n;]+)?(?:where\s+[^{\n]+)?\{"#)
        .expect("valid regex")
});
static DEF_PROPERTY_ARROW_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*(?:async\s*)?(?:\([^)\n]*\)|[A-Za-z_$][A-Za-z0-9_$]*)\s*=>")
        .expect("valid regex")
});
static TEST_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(#\s*\[\s*(?:tokio::)?test\b|\b(?:describe|it|test)\s*\(|\bfunction\s+test[A-Za-z0-9_]*\s*\(|\bTEST(?:_F)?\s*\()")
        .expect("valid regex")
});

fn definitions_in_line(line: &str) -> Vec<String> {
    let mut names = Vec::new();
    for pattern in [
        &*DEF_FUNCTION_RE,
        &*DEF_VAR_FUNCTION_RE,
        &*DEF_TYPE_RE,
        &*DEF_METHOD_RE,
        &*DEF_PROPERTY_ARROW_RE,
    ] {
        for captures in pattern.captures_iter(line) {
            if let Some(name) = captures.get(1) {
                push_unique_name(&mut names, name.as_str());
            }
        }
    }
    names.retain(|name| !is_keyword(name));
    names
}

fn call_names_in_line(line: &str) -> Vec<String> {
    let mut names = Vec::new();
    for captures in CALL_RE.captures_iter(line) {
        if let Some(name) = captures.get(1) {
            let name = name.as_str();
            if !is_keyword(name) {
                push_unique_name(&mut names, name);
            }
        }
    }
    names
}

fn push_unique_name(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|existing| existing == name) {
        names.push(name.to_string());
    }
}

fn valid_symbol(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=MAX_SYMBOL_LEN).contains(&bytes.len())
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_' || *byte == b'$')
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
        && bytes.iter().any(|byte| byte.is_ascii_alphabetic())
        && !is_keyword(name)
        && redact_text(name).1 == 0
}

fn insert_symbol(symbols: &mut BTreeMap<String, u32>, name: &str, weight: u32) {
    if !valid_symbol(name) {
        return;
    }
    let entry = symbols.entry(name.to_string()).or_insert(0);
    if weight > *entry {
        *entry = weight;
    }
}

fn is_call_to(line: &str, symbol: &str) -> bool {
    let mut rest = line;
    while let Some(position) = rest.find(symbol) {
        let before_ok = position == 0 || !is_ident_byte(rest.as_bytes()[position - 1]);
        let after_start = position + symbol.len();
        let after = &rest[after_start..];
        let after_ok = after
            .as_bytes()
            .first()
            .is_none_or(|byte| !is_ident_byte(*byte));
        let trimmed = after.trim_start();
        let trimmed = trimmed.strip_prefix("?.").unwrap_or(trimmed);
        let trimmed = trimmed.trim_start();
        if before_ok
            && after_ok
            && (trimmed.starts_with('(') || trimmed.starts_with("::<") || trimmed.starts_with('<'))
        {
            return true;
        }
        rest = &rest[position + symbol.len()..];
    }
    false
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

fn identifier_count(line: &str, symbol: &str) -> Option<usize> {
    if symbol.is_empty() {
        return None;
    }
    let bytes = line.as_bytes();
    let mut count = 0usize;
    let mut offset = 0usize;
    while let Some(found) = line[offset..].find(symbol) {
        let start = offset + found;
        let end = start + symbol.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            count += 1;
            if count >= 3 {
                return Some(count);
            }
        }
        offset = end;
        if offset >= line.len() {
            break;
        }
    }
    (count > 0).then_some(count)
}

fn contains_identifier(line: &str, symbol: &str) -> bool {
    identifier_count(line, symbol).is_some()
}

fn is_import_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("import ")
        || trimmed.starts_with("import{")
        || trimmed.starts_with("import*")
        || trimmed.starts_with("export ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("require")
        || trimmed.starts_with("include")
        || trimmed.contains("require(")
        || trimmed.contains("require_once")
        || trimmed.contains("include(")
}

fn is_test_line(line: &str) -> bool {
    TEST_LINE_RE.is_match(line)
}

fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    lower.split('/').any(|part| {
        matches!(
            part,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "testdata"
        )
    }) || file.contains(".test.")
        || file.contains(".spec.")
        || file.contains("_test.")
        || file.starts_with("test_")
        || file.ends_with("test.php")
        || file.ends_with("tests.rs")
}

const KEYWORDS: &[&str] = &[
    "abstract",
    "and",
    "any",
    "array",
    "as",
    "assert",
    "async",
    "await",
    "bool",
    "boolean",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constructor",
    "continue",
    "crate",
    "create",
    "debugger",
    "declare",
    "default",
    "def",
    "delete",
    "do",
    "done",
    "echo",
    "elif",
    "else",
    "enum",
    "exit",
    "export",
    "extends",
    "extern",
    "false",
    "final",
    "finally",
    "float",
    "fn",
    "for",
    "foreach",
    "from",
    "function",
    "get",
    "if",
    "impl",
    "implements",
    "import",
    "in",
    "include",
    "include_once",
    "instanceof",
    "int",
    "interface",
    "is",
    "i32",
    "i64",
    "i8",
    "i16",
    "isize",
    "lambda",
    "let",
    "loop",
    "match",
    "mod",
    "module",
    "namespace",
    "new",
    "nil",
    "none",
    "not",
    "null",
    "number",
    "object",
    "of",
    "optional",
    "or",
    "override",
    "package",
    "pass",
    "print",
    "private",
    "protected",
    "pub",
    "public",
    "readonly",
    "require",
    "require_once",
    "required",
    "return",
    "select",
    "self",
    "set",
    "sizeof",
    "static",
    "str",
    "string",
    "struct",
    "super",
    "switch",
    "table",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "try",
    "type",
    "typeof",
    "u16",
    "u32",
    "u64",
    "u8",
    "undefined",
    "union",
    "unknown",
    "unsafe",
    "update",
    "usize",
    "use",
    "using",
    "var",
    "virtual",
    "void",
    "where",
    "while",
    "with",
    "yield",
];

const IGNORED_CALLS: &[&str] = &[
    "apply",
    "bind",
    "call",
    "clone",
    "collect",
    "debug",
    "ends",
    "entries",
    "error",
    "every",
    "exec",
    "filter",
    "find",
    "flat",
    "forEach",
    "format",
    "get",
    "has",
    "includes",
    "indexOf",
    "info",
    "into",
    "iter",
    "join",
    "json",
    "keys",
    "lastIndexOf",
    "len",
    "log",
    "map",
    "parse",
    "pop",
    "print",
    "println",
    "push",
    "reduce",
    "replace",
    "resolve",
    "reverse",
    "set",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "split",
    "startsWith",
    "stringify",
    "then",
    "toFixed",
    "toString",
    "trim",
    "unshift",
    "values",
    "warn",
];

fn is_keyword(name: &str) -> bool {
    KEYWORDS
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(name))
}

fn is_ignored_call(name: &str) -> bool {
    IGNORED_CALLS
        .iter()
        .any(|ignored| ignored.eq_ignore_ascii_case(name))
}

// ---------------------------------------------------------------------------
// Local imports
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ImportBinding {
    local: String,
    imported: String,
    target: String,
}

struct Imports {
    names: Vec<String>,
    paths: BTreeSet<String>,
    bindings: Vec<ImportBinding>,
}

static JS_IMPORT_FROM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)(?:^|[;\n])\s*(import|export)\s+(?:type\s+)?([^;\n]*?)\s+from\s*['"]([^'"\n]+)['"]"#,
    )
    .expect("valid regex")
});
static JS_REQUIRE_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*require\s*\(\s*['"]([^'"\n]+)['"]\s*\)"#)
        .expect("valid regex")
});
static JS_IMPORT_SIDE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)(?:^|[;\n])\s*import\s*['"]([^'"\n]+)['"]"#).expect("valid regex")
});
static JS_REQUIRE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)\b(?:require|import)\s*\(\s*['"]([^'"\n]+)['"]\s*\)"#).expect("valid regex")
});
static PHP_INCLUDE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)\b(?:require|include)(?:_once)?\s*(?:\(\s*)?['"]([^'"\n]+)['"]"#)
        .expect("valid regex")
});
static PHP_DIR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)__DIR__\s*\.\s*['"]([^'"\n]+)['"]"#).expect("valid regex"));
static RUST_USE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)(?:^|\n)\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").expect("valid regex")
});
static RUST_MOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
        .expect("valid regex")
});

fn collect_imports(
    raw_lines: &[&str],
    path: &str,
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
) -> Imports {
    let mut result = Imports {
        names: Vec::new(),
        paths: BTreeSet::new(),
        bindings: Vec::new(),
    };
    let language = language_of(path);
    let text = raw_lines.join("\n");
    match language {
        Some("ts" | "js") => {
            for captures in JS_IMPORT_FROM_RE.captures_iter(&text) {
                let is_import = captures
                    .get(1)
                    .is_some_and(|kind| kind.as_str() == "import");
                let clause = captures.get(2).map(|clause| clause.as_str());
                if let Some(clause) = clause {
                    collect_import_names(clause, &mut result.names);
                }
                if let Some(spec) = captures.get(3)
                    && let Some(target) =
                        resolve_relative_import(path, spec.as_str(), regular, excluded, language)
                {
                    result.paths.insert(target.clone());
                    if is_import && let Some(clause) = clause {
                        collect_js_bindings(clause, &target, &mut result);
                    }
                }
            }
            for captures in JS_IMPORT_SIDE_RE.captures_iter(&text) {
                if let Some(spec) = captures.get(1)
                    && let Some(target) =
                        resolve_relative_import(path, spec.as_str(), regular, excluded, language)
                {
                    result.paths.insert(target);
                }
            }
            for captures in JS_REQUIRE_RE.captures_iter(&text) {
                if let Some(spec) = captures.get(1)
                    && let Some(target) =
                        resolve_relative_import(path, spec.as_str(), regular, excluded, language)
                {
                    result.paths.insert(target);
                }
            }
            for captures in JS_REQUIRE_ASSIGN_RE.captures_iter(&text) {
                let Some(local) = captures.get(1).map(|m| m.as_str()) else {
                    continue;
                };
                let Some(spec) = captures.get(2) else {
                    continue;
                };
                if let Some(target) =
                    resolve_relative_import(path, spec.as_str(), regular, excluded, language)
                {
                    result.paths.insert(target.clone());
                    push_binding(&mut result.bindings, local, "default", &target);
                }
            }
        }
        Some("php") => {
            for captures in PHP_INCLUDE_RE.captures_iter(&text) {
                if let Some(spec) = captures.get(1)
                    && let Some(target) =
                        resolve_relative_import(path, spec.as_str(), regular, excluded, language)
                {
                    result.paths.insert(target);
                }
            }
            for captures in PHP_DIR_RE.captures_iter(&text) {
                if let Some(spec) = captures.get(1) {
                    let spec = spec.as_str();
                    let relative = if spec.starts_with('/') {
                        format!(".{spec}")
                    } else {
                        spec.to_string()
                    };
                    if let Some(target) =
                        resolve_relative_import(path, &relative, regular, excluded, language)
                    {
                        result.paths.insert(target);
                    }
                }
            }
        }
        Some("rs") => {
            for captures in RUST_USE_RE.captures_iter(&text) {
                if let Some(tree) = captures.get(1) {
                    collect_rust_use(tree.as_str(), path, regular, excluded, &mut result);
                }
            }
            for captures in RUST_MOD_RE.captures_iter(&text) {
                if let Some(name) = captures.get(1)
                    && let Some(base) = rust_module_dir(path)
                {
                    add_rust_module_path(
                        &base,
                        &[name.as_str()],
                        regular,
                        excluded,
                        &mut result.paths,
                    );
                }
            }
        }
        _ => {}
    }
    result.paths.retain(|target| {
        target != path
            && regular.contains(target)
            && diff::is_supported(target)
            && !excluded.is_match(target)
    });
    result.names.truncate(MAX_IMPORT_NAMES);
    result.bindings.retain(|binding| {
        binding.target != path
            && regular.contains(&binding.target)
            && diff::is_supported(&binding.target)
            && !excluded.is_match(&binding.target)
    });
    result.bindings.truncate(MAX_IMPORT_NAMES);
    let paths = result.paths.into_iter().take(MAX_IMPORT_FILES).collect();
    Imports {
        names: result.names,
        paths,
        bindings: result.bindings,
    }
}

fn collect_import_names(clause: &str, names: &mut Vec<String>) {
    for matched in IDENT_RE.find_iter(clause) {
        let name = matched.as_str();
        if !is_keyword(name) && name != "namespace" && valid_symbol(name) {
            push_unique_name(names, name);
        }
    }
}

fn is_binding_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SYMBOL_LEN
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_' || *byte == b'$')
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
        && bytes.iter().any(|byte| byte.is_ascii_alphabetic())
        && !is_keyword(name)
}

fn push_binding(bindings: &mut Vec<ImportBinding>, local: &str, imported: &str, target: &str) {
    if !is_binding_name(local)
        || (imported != "*" && imported != "default" && !is_binding_name(imported))
        || bindings.len() >= MAX_IMPORT_NAMES
    {
        return;
    }
    if let Some(existing) = bindings.iter_mut().find(|binding| binding.local == local) {
        existing.imported = imported.to_string();
        existing.target = target.to_string();
        return;
    }
    bindings.push(ImportBinding {
        local: local.to_string(),
        imported: imported.to_string(),
        target: target.to_string(),
    });
}

fn collect_js_bindings(clause: &str, target: &str, result: &mut Imports) {
    let clause = clause.trim();
    if clause.is_empty() {
        return;
    }
    if let Some(open) = clause.find('{') {
        let default_part = clause[..open]
            .trim()
            .trim_end_matches(',')
            .trim()
            .strip_prefix("type ")
            .unwrap_or(clause[..open].trim().trim_end_matches(',').trim())
            .trim();
        if !default_part.is_empty() && !default_part.starts_with('*') {
            push_binding(&mut result.bindings, default_part, "default", target);
        }
        if let Some(close) = clause[open + 1..].find('}') {
            let items = &clause[open + 1..open + 1 + close];
            for item in items.split(',') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                let item = item.strip_prefix("type ").unwrap_or(item).trim();
                let mut parts = item.split_whitespace();
                let original = parts.next().unwrap_or_default();
                let alias = match (parts.next(), parts.next(), parts.next()) {
                    (Some("as"), Some(alias), None) => alias,
                    (None, None, None) => original,
                    _ => continue,
                };
                if is_binding_name(original) && is_binding_name(alias) {
                    push_binding(&mut result.bindings, alias, original, target);
                }
            }
        }
        return;
    }
    let trimmed = clause.strip_prefix("type ").unwrap_or(clause).trim();
    if let Some(rest) = trimmed.strip_prefix('*') {
        let rest = rest.trim();
        if let Some(local) = rest.strip_prefix("as ").map(str::trim)
            && is_binding_name(local)
        {
            push_binding(&mut result.bindings, local, "*", target);
        }
    } else if is_binding_name(trimmed) {
        push_binding(&mut result.bindings, trimmed, "default", target);
    }
}

fn relative_import_candidates(from_path: &str, spec: &str, language: Option<&str>) -> Vec<String> {
    let spec = spec.split(['?', '#']).next().unwrap_or(spec).trim();
    if spec.is_empty() || spec.starts_with('/') || spec.contains(['\\', ':', '\0']) {
        return Vec::new();
    }
    if language != Some("php") && !(spec.starts_with("./") || spec.starts_with("../")) {
        return Vec::new();
    }
    let Some(joined) = normalize_join(from_path, spec) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    candidates.push(joined.clone());
    let extension = joined
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match language {
        Some("ts" | "js") => {
            if let Some(ext) = extension.as_deref()
                && matches!(ext, "js" | "jsx" | "mjs" | "cjs")
            {
                let stem = &joined[..joined.len() - ext.len() - 1];
                for alt in ["ts", "tsx", "mts", "cts"] {
                    candidates.push(format!("{stem}.{alt}"));
                }
            }
            if !matches!(
                extension.as_deref(),
                Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "d.ts")
            ) {
                for ext in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"] {
                    candidates.push(format!("{joined}.{ext}"));
                    candidates.push(format!("{joined}/index.{ext}"));
                }
            }
        }
        Some("php") if !joined.to_ascii_lowercase().ends_with(".php") => {
            candidates.push(format!("{joined}.php"));
        }
        _ => {}
    }
    candidates
        .into_iter()
        .filter(|candidate| safe_path(candidate))
        .collect()
}

fn resolve_relative_import(
    from_path: &str,
    spec: &str,
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
    language: Option<&str>,
) -> Option<String> {
    relative_import_candidates(from_path, spec, language)
        .into_iter()
        .find(|candidate| {
            !excluded.is_match(candidate)
                && diff::is_supported(candidate)
                && regular.contains(candidate)
        })
}

static QUOTED_SPEC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"['"]([^'"\r\n]+)['"]"#).expect("valid regex"));

fn line_references_excluded_import(from_path: &str, line: &str, excluded: &GlobSet) -> bool {
    if !is_import_line(line) {
        return false;
    }
    let language = language_of(from_path);
    QUOTED_SPEC_RE.find_iter(line).any(|matched| {
        let spec = matched.as_str();
        relative_import_candidates(from_path, &spec[1..spec.len() - 1], language)
            .into_iter()
            .any(|candidate| excluded.is_match(&candidate))
    })
}

fn normalize_join(from_path: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = from_path.split('/').collect();
    parts.pop();
    for component in spec.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other if other.contains(['\\', '\0', ':']) => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let path = parts.join("/");
    safe_path(&path).then_some(path)
}

fn rust_src_root(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    let src_position = parts.iter().rposition(|part| *part == "src")?;
    parts.truncate(src_position + 1);
    Some(parts.join("/"))
}

/// Directory holding child modules of the Rust file's own module.
fn rust_module_dir(path: &str) -> Option<String> {
    let (dir, file) = match path.rsplit_once('/') {
        Some((dir, file)) => (dir, file),
        None => ("", path),
    };
    let stem = file.strip_suffix(".rs")?;
    let base = if matches!(stem, "mod" | "lib" | "main") {
        dir.to_string()
    } else if dir.is_empty() {
        stem.to_string()
    } else {
        format!("{dir}/{stem}")
    };
    let base = base.trim_matches('/').to_string();
    if base.is_empty() { None } else { Some(base) }
}

fn collect_rust_use(
    tree: &str,
    from_path: &str,
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
    result: &mut Imports,
) {
    for matched in IDENT_RE.find_iter(tree) {
        let name = matched.as_str();
        if !is_keyword(name) && name != "crate" && name != "self" && name != "super" {
            // An imported item may also be the symbol used on a changed line.
            if valid_symbol(name) {
                push_unique_name(&mut result.names, name);
            }
        }
    }

    let tree = tree.trim();
    let (prefix, items) = match tree.split_once('{') {
        Some((prefix, rest)) => (
            prefix.trim().trim_end_matches("::"),
            Some(rest.trim_end_matches('}')),
        ),
        None => (tree, None),
    };
    let prefix = prefix.trim_start_matches("::");
    let segments: Vec<&str> = prefix
        .split("::")
        .map(str::trim)
        .filter(|segment| !segment.is_empty() && *segment != "*")
        .collect();
    if segments.is_empty() {
        return;
    }
    let mut bases: Vec<String> = Vec::new();
    match segments[0] {
        "crate" => {
            if let Some(root) = rust_src_root(from_path) {
                bases.push(root);
            }
            add_rust_module_paths(&bases, &segments[1..], regular, excluded, &mut result.paths);
        }
        "self" | "super" => {
            let Some(mut base) = rust_module_dir(from_path) else {
                return;
            };
            let mut rest = &segments[..];
            if rest.first() == Some(&"self") {
                rest = &rest[1..];
            } else {
                while rest.first() == Some(&"super") {
                    base = base
                        .rsplit_once('/')
                        .map(|(parent, _)| parent.to_string())
                        .unwrap_or_default();
                    rest = &rest[1..];
                }
            }
            if !base.is_empty() {
                add_rust_module_paths(&[base.clone()], rest, regular, excluded, &mut result.paths);
            }
            if let Some(items) = items {
                let base_parts: Vec<&str> =
                    base.split('/').filter(|part| !part.is_empty()).collect();
                // `super::foo::{bar, baz}`: also consider child modules of foo.
                if let Some(module) = rest.first() {
                    let mut extended = base_parts.clone();
                    extended.push(module);
                    let extended_base = extended.join("/");
                    let item_names: Vec<&str> = IDENT_RE
                        .find_iter(items)
                        .map(|m| m.as_str())
                        .filter(|name| !is_keyword(name) && *name != "self" && *name != "*")
                        .collect();
                    for item in item_names {
                        add_rust_module_path(
                            &extended_base,
                            &[item],
                            regular,
                            excluded,
                            &mut result.paths,
                        );
                    }
                }
            }
        }
        _ => {
            if let Some(root) = rust_src_root(from_path) {
                bases.push(root);
            }
            if let Some(base) = rust_module_dir(from_path)
                && !bases.contains(&base)
            {
                bases.push(base);
            }
            add_rust_module_paths(&bases, &segments, regular, excluded, &mut result.paths);
        }
    }

    // For `use path::{a, b}` the braced items may themselves be modules.
    if let Some(items) = items {
        let base_segments: Vec<&str> = match segments[0] {
            "crate" => segments[1..].to_vec(),
            "self" => segments[1..].to_vec(),
            "super" => segments[1..].to_vec(),
            _ => segments.clone(),
        };
        let base = if segments[0] == "crate" {
            rust_src_root(from_path)
        } else if matches!(segments[0], "self" | "super") {
            rust_module_dir(from_path)
        } else {
            rust_src_root(from_path)
        };
        if let Some(base) = base {
            let base_dir = join_segments(&base, &base_segments);
            for item in IDENT_RE.find_iter(items) {
                let name = item.as_str();
                if !is_keyword(name) && name != "self" && name != "*" {
                    add_rust_module_path(&base_dir, &[name], regular, excluded, &mut result.paths);
                }
            }
        }
    }
}

fn join_segments(base: &str, segments: &[&str]) -> String {
    let mut out = base.trim_matches('/').to_string();
    for segment in segments {
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(segment);
    }
    out
}

fn add_rust_module_paths(
    bases: &[String],
    segments: &[&str],
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
    paths: &mut BTreeSet<String>,
) {
    if segments.is_empty() {
        return;
    }
    for base in bases {
        for end in 1..=segments.len() {
            add_rust_module_path(base, &segments[..end], regular, excluded, paths);
        }
    }
}

fn add_rust_module_path(
    base: &str,
    segments: &[&str],
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
    paths: &mut BTreeSet<String>,
) {
    if segments.is_empty() {
        return;
    }
    let clean: Vec<&str> = segments
        .iter()
        .copied()
        .filter(|segment| {
            let segment = *segment;
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && segment != "self"
                && segment != "*"
        })
        .collect();
    if clean.len() != segments.len() {
        return;
    }
    let joined = join_segments(base, &clean);
    for candidate in [format!("{joined}.rs"), format!("{joined}/mod.rs")] {
        if safe_path(&candidate)
            && !excluded.is_match(&candidate)
            && diff::is_supported(&candidate)
            && regular.contains(&candidate)
        {
            paths.insert(candidate);
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded local module graph (imports, re-exports, second hop)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum ExportEntry {
    Reexport { target: String, name: String },
    Local(String),
    Namespace(String),
}

#[derive(Clone, Default)]
struct ModuleInfo {
    imports: BTreeMap<String, (String, String)>,
    exports: BTreeMap<String, ExportEntry>,
    stars: Vec<String>,
    default_name: Option<String>,
    definitions: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    path: String,
    symbol: String,
}

static JS_EXPORT_LIST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ms)^[ \t]*export\s+(?:type\s+)?\{([^}]*)\}(?:[ \t\r\n]*from\s*['"]([^'"\r\n]+)['"])?"#,
    )
    .expect("valid regex")
});
static JS_EXPORT_STAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^[ \t]*export\s+\*\s*(?:as\s+([A-Za-z_$][A-Za-z0-9_$]*)\s+)?from\s*['"]([^'"\r\n]+)['"]"#)
        .expect("valid regex")
});
static JS_EXPORT_DEFAULT_FN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)\bexport\s+default\s+(?:async\s+)?(?:function\s*\*?|class)\s+([A-Za-z_$][A-Za-z0-9_$]*)")
        .expect("valid regex")
});
static JS_EXPORT_DEFAULT_IDENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)\bexport\s+default\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*;?").expect("valid regex")
});
static JS_MODULE_EXPORTS_REQUIRE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)\bmodule\.exports\s*=\s*require\s*\(\s*['"]([^'"\r\n]+)['"]\s*\)"#)
        .expect("valid regex")
});
static JS_EXPORTS_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*(?:module\.)?exports\.([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*;?[ \t]*$")
        .expect("valid regex")
});

fn parse_export_pairs(items: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for raw in items.split(',') {
        if pairs.len() >= MAX_EXPORT_ITEMS {
            break;
        }
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let raw = raw.strip_prefix("type ").unwrap_or(raw).trim();
        let parts: Vec<&str> = raw.split_whitespace().collect();
        let (original, exported) = match parts.as_slice() {
            [original] => (*original, *original),
            [original, "as", exported] => (*original, *exported),
            _ => continue,
        };
        let original_ok = original == "default" || is_binding_name(original);
        if original_ok && (exported == "default" || is_binding_name(exported)) {
            pairs.push((original.to_string(), exported.to_string()));
        }
    }
    pairs
}

fn private_mask_lines(raw_lines: &[&str]) -> Vec<bool> {
    let mut mask = Vec::with_capacity(raw_lines.len());
    let mut in_block = false;
    for line in raw_lines {
        let begin = PRIVATE_KEY_BEGIN_RE.is_match(line);
        let end = PRIVATE_KEY_END_RE.is_match(line);
        let masked = in_block || begin || end;
        mask.push(masked);
        if masked {
            if end {
                in_block = false;
            } else if begin {
                in_block = true;
            }
        }
    }
    mask
}

fn private_key_mask(source: &str, raw_lines: &[&str]) -> Vec<bool> {
    if !PRIVATE_KEY_BEGIN_RE.is_match(source) && !PRIVATE_KEY_END_RE.is_match(source) {
        return vec![false; raw_lines.len()];
    }
    private_mask_lines(raw_lines)
}

fn parse_js_module(
    raw_lines: &[&str],
    path: &str,
    regular: &BTreeSet<String>,
    excluded: &GlobSet,
) -> ModuleInfo {
    let mut info = ModuleInfo::default();
    let imports = collect_imports(raw_lines, path, regular, excluded);
    for binding in imports.bindings {
        info.imports
            .insert(binding.local, (binding.target, binding.imported));
    }
    let text = raw_lines.join("\n");
    let language = language_of(path);

    for captures in JS_EXPORT_LIST_RE.captures_iter(&text) {
        let Some(items) = captures.get(1).map(|item| item.as_str()) else {
            continue;
        };
        let spec = captures.get(2);
        let target = spec.and_then(|spec| {
            resolve_relative_import(path, spec.as_str(), regular, excluded, language)
        });
        if spec.is_some() && target.is_none() {
            continue;
        }
        for (original, exported) in parse_export_pairs(items) {
            if info.exports.len() >= MAX_EXPORT_ITEMS {
                break;
            }
            let entry = match &target {
                Some(target) => ExportEntry::Reexport {
                    target: target.clone(),
                    name: original,
                },
                None => ExportEntry::Local(original),
            };
            info.exports.entry(exported).or_insert(entry);
        }
    }
    for captures in JS_EXPORT_STAR_RE.captures_iter(&text) {
        let Some(spec) = captures.get(2) else {
            continue;
        };
        let Some(target) =
            resolve_relative_import(path, spec.as_str(), regular, excluded, language)
        else {
            continue;
        };
        if let Some(namespace) = captures.get(1).map(|item| item.as_str())
            && is_binding_name(namespace)
            && info.exports.len() < MAX_EXPORT_ITEMS
        {
            info.exports
                .insert(namespace.to_string(), ExportEntry::Namespace(target));
        } else if info.stars.len() < MAX_STAR_EXPORTS {
            info.stars.push(target);
        }
    }
    for captures in JS_EXPORT_DEFAULT_FN_RE.captures_iter(&text) {
        if let Some(name) = captures.get(1).map(|item| item.as_str())
            && is_binding_name(name)
        {
            info.default_name = Some(name.to_string());
            break;
        }
    }
    if info.default_name.is_none() {
        for captures in JS_EXPORT_DEFAULT_IDENT_RE.captures_iter(&text) {
            if let Some(name) = captures.get(1).map(|item| item.as_str())
                && is_binding_name(name)
            {
                info.default_name = Some(name.to_string());
                break;
            }
        }
    }
    for captures in JS_MODULE_EXPORTS_REQUIRE_RE.captures_iter(&text) {
        if let Some(spec) = captures.get(1)
            && let Some(target) =
                resolve_relative_import(path, spec.as_str(), regular, excluded, language)
            && info.stars.len() < MAX_STAR_EXPORTS
        {
            info.stars.push(target);
        }
    }
    for captures in JS_EXPORTS_ASSIGN_RE.captures_iter(&text) {
        if let Some(exported) = captures.get(1).map(|item| item.as_str())
            && let Some(local) = captures.get(2).map(|item| item.as_str())
            && is_binding_name(exported)
            && is_binding_name(local)
            && info.exports.len() < MAX_EXPORT_ITEMS
        {
            info.exports
                .entry(exported.to_string())
                .or_insert_with(|| ExportEntry::Local(local.to_string()));
        }
    }

    let mask = private_mask_lines(raw_lines);
    for (index, line) in raw_lines.iter().enumerate() {
        if mask[index] {
            continue;
        }
        for name in definitions_in_line(line) {
            if valid_symbol(&name) {
                info.definitions.insert(name);
            }
        }
    }
    if let Some(default_name) = &info.default_name
        && valid_symbol(default_name)
    {
        info.definitions.insert(default_name.clone());
    }
    info.stars.sort();
    info.stars.dedup();
    info.stars.truncate(MAX_STAR_EXPORTS);
    info
}

struct GraphResolver<'a> {
    mode: &'a Mode,
    revision: Option<&'a str>,
    staged: bool,
    regular: &'a BTreeSet<String>,
    excluded: &'a GlobSet,
    cache: BTreeMap<String, Option<String>>,
    cache_bytes: usize,
    limited: bool,
    modules: BTreeMap<String, Option<ModuleInfo>>,
}

impl<'a> GraphResolver<'a> {
    fn new(
        mode: &'a Mode,
        revision: Option<&'a str>,
        staged: bool,
        regular: &'a BTreeSet<String>,
        excluded: &'a GlobSet,
    ) -> Self {
        Self {
            mode,
            revision,
            staged,
            regular,
            excluded,
            cache: BTreeMap::new(),
            cache_bytes: 0,
            limited: false,
            modules: BTreeMap::new(),
        }
    }

    fn allowed(&self, path: &str) -> bool {
        safe_path(path)
            && self.regular.contains(path)
            && diff::is_supported(path)
            && !self.excluded.is_match(path)
    }

    fn source(&mut self, path: &str) -> Option<String> {
        if let Some(existing) = self.cache.get(path) {
            return existing.clone();
        }
        if !self.allowed(path) || self.limited {
            self.cache.insert(path.to_string(), None);
            return None;
        }
        let source = read_source(self.mode, self.revision, self.staged, path);
        if let Some(text) = &source {
            if self.cache_bytes.saturating_add(text.len()) > MAX_CANDIDATE_SCAN_BYTES {
                self.limited = true;
                self.cache.insert(path.to_string(), None);
                return None;
            }
            self.cache_bytes += text.len();
        }
        self.cache.insert(path.to_string(), source.clone());
        source
    }

    fn module(&mut self, path: &str) -> Option<ModuleInfo> {
        if let Some(existing) = self.modules.get(path) {
            return existing.clone();
        }
        if !self.allowed(path) {
            self.modules.insert(path.to_string(), None);
            return None;
        }
        let Some(source) = self.source(path) else {
            self.modules.insert(path.to_string(), None);
            return None;
        };
        let raw_lines = source_lines(&source);
        let info = if matches!(language_of(path), Some("ts" | "js")) {
            parse_js_module(&raw_lines, path, self.regular, self.excluded)
        } else {
            ModuleInfo::default()
        };
        self.modules.insert(path.to_string(), Some(info.clone()));
        Some(info)
    }

    fn resolve_symbol(&mut self, module: &str, name: &str) -> Vec<Origin> {
        let mut visiting = BTreeSet::new();
        self.resolve_inner(module, name, 1, true, &mut visiting)
    }

    fn resolve_inner(
        &mut self,
        module: &str,
        name: &str,
        depth: usize,
        allow_fallback: bool,
        visiting: &mut BTreeSet<(String, String)>,
    ) -> Vec<Origin> {
        if depth > MAX_IMPORT_HOPS {
            return Vec::new();
        }
        let key = (module.to_string(), name.to_string());
        if !visiting.insert(key.clone()) {
            return Vec::new();
        }
        let mut origins = Vec::new();
        if let Some(info) = self.module(module) {
            if let Some(entry) = info.exports.get(name) {
                match entry {
                    ExportEntry::Reexport {
                        target,
                        name: original,
                    } => {
                        if depth < MAX_IMPORT_HOPS {
                            origins =
                                self.resolve_inner(target, original, depth + 1, true, visiting);
                        }
                        if origins.is_empty() && allow_fallback {
                            origins.push(Origin {
                                path: target.clone(),
                                symbol: if original == "default" {
                                    "*".to_string()
                                } else {
                                    original.clone()
                                },
                            });
                        }
                    }
                    ExportEntry::Local(local) => {
                        if let Some((target, imported)) = info.imports.get(local) {
                            if depth < MAX_IMPORT_HOPS {
                                origins =
                                    self.resolve_inner(target, imported, depth + 1, true, visiting);
                            }
                            if origins.is_empty() && allow_fallback {
                                origins.push(Origin {
                                    path: target.clone(),
                                    symbol: if imported == "default" {
                                        "*".to_string()
                                    } else {
                                        imported.clone()
                                    },
                                });
                            }
                        } else if info.definitions.contains(local) {
                            origins.push(Origin {
                                path: module.to_string(),
                                symbol: local.clone(),
                            });
                        } else if name != local && info.definitions.contains(name) {
                            origins.push(Origin {
                                path: module.to_string(),
                                symbol: name.to_string(),
                            });
                        } else if allow_fallback {
                            origins.push(Origin {
                                path: module.to_string(),
                                symbol: if local == "default" {
                                    "*".to_string()
                                } else {
                                    local.clone()
                                },
                            });
                        }
                    }
                    ExportEntry::Namespace(target) => {
                        if self.allowed(target) {
                            origins.push(Origin {
                                path: target.clone(),
                                symbol: "*".to_string(),
                            });
                        }
                    }
                }
            }
            if origins.is_empty() && name != "default" && info.definitions.contains(name) {
                origins.push(Origin {
                    path: module.to_string(),
                    symbol: name.to_string(),
                });
            }
            if origins.is_empty()
                && name == "default"
                && let Some(default_name) = &info.default_name
            {
                origins.push(Origin {
                    path: module.to_string(),
                    symbol: default_name.clone(),
                });
            }
            if origins.is_empty() && depth < MAX_IMPORT_HOPS {
                for star in &info.stars {
                    let mut found = self.resolve_inner(star, name, depth + 1, false, visiting);
                    origins.append(&mut found);
                    if origins.len() >= MAX_ORIGINS_PER_SYMBOL {
                        break;
                    }
                }
            }
            if origins.is_empty() && allow_fallback {
                origins.push(Origin {
                    path: module.to_string(),
                    symbol: if name == "default" {
                        "*".to_string()
                    } else {
                        name.to_string()
                    },
                });
            }
        }
        visiting.remove(&key);
        origins.retain(|origin| {
            self.allowed(&origin.path) && (origin.symbol == "*" || valid_symbol(&origin.symbol))
        });
        origins.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.symbol.cmp(&b.symbol)));
        origins.dedup();
        origins.truncate(MAX_ORIGINS_PER_SYMBOL);
        origins
    }
}

fn selected_symbols(
    symbols: &BTreeMap<String, u32>,
    definition_hints: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Symbol> {
    let mut list: Vec<Symbol> = symbols
        .iter()
        .map(|(text, weight)| Symbol {
            text: text.clone(),
            weight: *weight,
            definition_paths: definition_hints
                .get(text)
                .map(|paths| paths.iter().cloned().collect())
                .unwrap_or_default(),
        })
        .collect();
    list.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.text.cmp(&b.text)));
    list.truncate(MAX_SYMBOLS.min(MAX_GREP_PATTERNS));
    list
}

fn sort_candidates(candidates: &mut [String], import_targets: &BTreeSet<String>) {
    candidates.sort_by(|a, b| {
        let a_import = import_targets.contains(a);
        let b_import = import_targets.contains(b);
        b_import.cmp(&a_import).then_with(|| a.cmp(b))
    });
}

struct ScanOutcome {
    entry: Option<ContextEntry>,
    unreadable: bool,
    limited: bool,
}

#[allow(clippy::too_many_arguments)]
fn scan_candidate(
    resolver: &mut GraphResolver<'_>,
    path: &str,
    scan_symbols: &[Symbol],
    definition_hints: &BTreeMap<String, BTreeSet<String>>,
    caller_alias_modules: &BTreeMap<String, BTreeSet<String>>,
    import_targets: &BTreeSet<String>,
    primary_languages: &BTreeSet<&str>,
    primary_dirs: &BTreeSet<&str>,
    pending_aliases: &mut BTreeMap<String, BTreeSet<String>>,
) -> ScanOutcome {
    let Some(source) = resolver.source(path) else {
        return ScanOutcome {
            entry: None,
            unreadable: !resolver.limited,
            limited: resolver.limited,
        };
    };
    let raw_lines = source_lines(&source);
    if raw_lines.is_empty() {
        return ScanOutcome {
            entry: None,
            unreadable: false,
            limited: false,
        };
    }

    // A bounded second-hop alias is discovered when a barrel re-exports a
    // symbol whose original definition is already known. Record it even if
    // this candidate otherwise contributes no excerpt.
    if matches!(language_of(path), Some("ts" | "js"))
        && source.contains("export")
        && let Some(info) = resolver.module(path)
    {
        for (exported, entry) in &info.exports {
            let target_original = match entry {
                ExportEntry::Reexport { target, name } => Some((target.as_str(), name.as_str())),
                ExportEntry::Local(local) => info
                    .imports
                    .get(local)
                    .map(|(target, imported)| (target.as_str(), imported.as_str())),
                ExportEntry::Namespace(_) => None,
            };
            if let Some((target, original)) = target_original
                && valid_symbol(exported)
                && resolver.allowed(target)
            {
                let original = if original == "default" {
                    resolver
                        .module(target)
                        .and_then(|module| module.default_name)
                        .unwrap_or_else(|| "default".to_string())
                } else {
                    original.to_string()
                };
                if exported != &original
                    && definition_hints
                        .get(&original)
                        .is_some_and(|paths| paths.contains(target))
                {
                    pending_aliases
                        .entry(exported.clone())
                        .or_default()
                        .insert(path.to_string());
                }
            }
        }
    }

    let imports = collect_imports(&raw_lines, path, resolver.regular, resolver.excluded);
    let base_by_name: BTreeMap<&str, &Symbol> = scan_symbols
        .iter()
        .map(|symbol| (symbol.text.as_str(), symbol))
        .collect();
    let mut caller_names: BTreeSet<String> = BTreeSet::new();
    let mut file_symbols: Vec<Symbol> = scan_symbols.to_vec();
    let mut relation_resolutions = 0usize;
    let mut local_aliases = 0usize;
    for binding in &imports.bindings {
        let Some(base) = base_by_name.get(binding.imported.as_str()).copied() else {
            continue;
        };
        let mut relation = caller_alias_modules
            .get(&binding.imported)
            .is_some_and(|modules| modules.contains(&binding.target));
        if !relation && let Some(hints) = definition_hints.get(&binding.imported) {
            if hints.contains(&binding.target) {
                relation = true;
            } else if !hints.is_empty() && relation_resolutions < MAX_CALLER_RESOLUTIONS_PER_FILE {
                relation_resolutions += 1;
                let origins = resolver.resolve_symbol(&binding.target, &binding.imported);
                relation = origins.iter().any(|origin| hints.contains(&origin.path));
            }
        }
        if relation {
            caller_names.insert(binding.imported.clone());
            if binding.local != binding.imported
                && is_binding_name(&binding.local)
                && local_aliases < MAX_LOCAL_ALIASES_PER_FILE
            {
                caller_names.insert(binding.local.clone());
                if !file_symbols
                    .iter()
                    .any(|symbol| symbol.text == binding.local)
                {
                    let mut alias_symbol = base.clone();
                    alias_symbol.text = binding.local.clone();
                    file_symbols.push(alias_symbol);
                    local_aliases += 1;
                }
            }
        }
    }
    let lookup: BTreeMap<&str, usize> = file_symbols
        .iter()
        .enumerate()
        .map(|(index, symbol)| (symbol.text.as_str(), index))
        .collect();
    let mask = private_key_mask(&source, &raw_lines);
    let blocked: Vec<bool> = raw_lines
        .iter()
        .map(|line| line_references_excluded_import(path, line, resolver.excluded))
        .collect();
    let mut counts = vec![0u16; file_symbols.len()];
    let mut matched: BTreeMap<u32, u32> = BTreeMap::new();
    let mut origin_file = false;
    let mut caller_file = false;
    for (index, text) in raw_lines.iter().enumerate() {
        if mask[index] || blocked[index] {
            continue;
        }
        counts.fill(0);
        let mut any = false;
        for matched_ident in IDENT_RE.find_iter(text) {
            if let Some(&symbol_index) = lookup.get(matched_ident.as_str()) {
                let count = &mut counts[symbol_index];
                *count = count.saturating_add(1);
                any = true;
            }
        }
        if !any {
            continue;
        }
        let defs = definitions_in_line(text);
        let import_line = is_import_line(text);
        let test_line = is_test_line(text);
        let mut line_score = 0u32;
        for (symbol_index, count) in counts.iter().enumerate() {
            if *count == 0 {
                continue;
            }
            let symbol = &file_symbols[symbol_index];
            let mut value = symbol.weight;
            if defs.iter().any(|name| name == &symbol.text) {
                if symbol.definition_paths.iter().any(|hint| hint == path) {
                    value = value.saturating_add(185);
                    origin_file = true;
                } else if !symbol.definition_paths.is_empty() {
                    // Same-name definitions outside the resolved origin are
                    // weaker than the original definition and real callers.
                    value = value.saturating_sub(28);
                } else {
                    value = value.saturating_add(55);
                }
            }
            let is_call = is_call_to(text, &symbol.text);
            if is_call {
                value = value.saturating_add(30);
            }
            if import_line {
                value = value.saturating_add(20);
            }
            if caller_names.contains(&symbol.text) {
                if is_call {
                    value = value.saturating_add(145);
                    caller_file = true;
                } else if import_line {
                    value = value.saturating_add(65);
                    caller_file = true;
                } else {
                    value = value.saturating_add(85);
                    caller_file = true;
                }
            }
            if *count > 1 {
                value = value.saturating_add(8);
            }
            if test_line {
                value = value.saturating_add(24);
            }
            line_score = line_score.saturating_add(value);
        }
        if line_score > 0 {
            matched.insert(index as u32 + 1, line_score);
        }
    }

    let is_import = import_targets.contains(path);
    let test_file = is_test_path(path);
    if matched.is_empty() && !is_import {
        return ScanOutcome {
            entry: None,
            unreadable: false,
            limited: resolver.limited,
        };
    }
    let mut score = matched
        .values()
        .copied()
        .fold(0u32, |sum, value| sum.saturating_add(value))
        .min(20_000);
    if is_import {
        score = score.saturating_add(160);
    }
    if origin_file {
        score = score.saturating_add(190);
    }
    if caller_file {
        score = score.saturating_add(150);
    }
    if test_file {
        score = score.saturating_add(40);
    }
    if language_of(path).is_some_and(|language| primary_languages.contains(language)) {
        score = score.saturating_add(2);
    }
    if let Some((dir, _)) = path.rsplit_once('/')
        && primary_dirs.contains(dir)
    {
        score = score.saturating_add(8);
    }

    let mut line_ranks: BTreeMap<u32, Rank> = BTreeMap::new();
    if matched.is_empty() {
        // A side-effect or directly imported module without a symbol match
        // still contributes its leading definitions.
        let limit = raw_lines.len().min(MAX_IMPORT_FALLBACK_LINES);
        for line in 1..=limit {
            if blocked[line - 1] {
                continue;
            }
            let rank = (1, 0, line as u32, line as u32);
            line_ranks.insert(line as u32, rank);
        }
    } else {
        let mut top: Vec<(u32, u32)> = matched
            .iter()
            .map(|(line, score)| (*line, *score))
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(MAX_TOP_MATCHES_PER_FILE);
        for (match_line, match_score) in top {
            let rank_score = u32::MAX - match_score.min(u32::MAX - 1);
            let low = (i64::from(match_line) - REFERENCE_RADIUS).max(1) as u32;
            let high = (i64::from(match_line) + REFERENCE_RADIUS)
                .min(i64::from(raw_lines.len() as u32)) as u32;
            for line in low..=high {
                let distance = line.abs_diff(match_line);
                let rank = if distance == 0 {
                    (0, rank_score, 0, line)
                } else {
                    (1, rank_score, distance, line)
                };
                line_ranks
                    .entry(line)
                    .and_modify(|old| *old = (*old).min(rank))
                    .or_insert(rank);
            }
        }
    }
    let mut ordered: Vec<(u32, Rank)> = line_ranks.into_iter().collect();
    ordered.sort_by_key(|(line, rank)| (*rank, *line));
    ordered.truncate(MAX_CROSS_CANDIDATE_LINES);
    if ordered.is_empty() {
        return ScanOutcome {
            entry: None,
            unreadable: false,
            limited: resolver.limited,
        };
    }
    let mut lines: BTreeMap<u32, CandidateLine> = BTreeMap::new();
    for (line, rank) in ordered {
        let index = line as usize - 1;
        let text = if mask[index] {
            REDACTED_PRIVATE_KEY.to_string()
        } else {
            redact_text(raw_lines[index]).0
        };
        lines.insert(line, CandidateLine { text, rank });
    }
    if is_import {
        score = score.saturating_add(12);
    }
    ScanOutcome {
        entry: Some(ContextEntry {
            path: path.to_string(),
            lines,
            score: i64::from(score),
        }),
        unreadable: false,
        limited: resolver.limited,
    }
}

// ---------------------------------------------------------------------------
// Warnings
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Warnings {
    items: Vec<String>,
    dropped: usize,
}

impl Warnings {
    fn add(&mut self, message: String) {
        let message = redact_text(&message).0;
        if self.items.contains(&message) {
            return;
        }
        if self.items.len() < MAX_WARNINGS {
            self.items.push(message);
        } else {
            self.dropped += 1;
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.dropped > 0 {
            self.items
                .push(format!("Weitere {} Warnung(en) unterdrückt", self.dropped));
        }
        self.items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AddedLine, Language};
    use globset::{Glob, GlobSetBuilder};
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Mutex, MutexGuard,
            atomic::{AtomicU64, Ordering},
        },
    };

    static CWD_LOCK: Mutex<()> = Mutex::new(());
    static NEXT_REPO: AtomicU64 = AtomicU64::new(0);

    struct CwdGuard<'a> {
        _lock: MutexGuard<'a, ()>,
        original: PathBuf,
    }

    impl<'a> CwdGuard<'a> {
        fn enter(path: &Path) -> Self {
            let lock = CWD_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            let original = std::env::current_dir().unwrap();
            std::env::set_current_dir(path).unwrap();
            Self {
                _lock: lock,
                original,
            }
        }
    }

    impl Drop for CwdGuard<'_> {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    struct Repo {
        path: PathBuf,
    }

    impl Repo {
        fn new(name: &str) -> Self {
            let id = NEXT_REPO.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ordnung-context-{name}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            let repo = Self { path };
            repo.git(&["init", "-q"]);
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
            repo.git(&["config", "core.autocrlf", "false"]);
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
                .current_dir(&self.path)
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

        fn write(&self, rel: &str, text: &str) {
            let path = self.path.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, text).unwrap();
        }

        fn commit(&self, message: &str) -> String {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
            self.git(&["rev-parse", "HEAD"]).trim().to_string()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn changed(path: &str, lines: &[u32]) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            language: Language::TypeScript,
            added: lines
                .iter()
                .map(|number| AddedLine {
                    number: *number,
                    text: String::new(),
                })
                .collect(),
            patch: String::new(),
        }
    }

    fn excludes(patterns: &[&str]) -> GlobSet {
        let mut builder = GlobSetBuilder::new();
        for pattern in patterns {
            builder.add(Glob::new(pattern).unwrap());
        }
        builder.build().unwrap()
    }

    fn none() -> GlobSet {
        excludes(&[])
    }

    fn snippet<'a>(items: &'a [(String, String)], path: &str) -> &'a str {
        items
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, snippet)| snippet.as_str())
            .unwrap_or_else(|| panic!("missing context for {path}: {items:?}"))
    }

    #[test]
    fn zero_budget_and_empty_input_are_noops() {
        let files = [changed("src/a.ts", &[1])];
        let (items, warnings) = collect(&files, Some("not a revision"), false, &none(), 0);
        assert!(items.is_empty());
        assert!(warnings.is_empty());
        let (items, warnings) = collect(&[], Some("not a revision"), false, &none(), 1000);
        assert!(items.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn collects_numbered_context_callers_imports_and_tests() {
        let repo = Repo::new("related");
        repo.write(
            "src/format.ts",
            "export function formatTotal(value: number) {\n  return String(value);\n}\n",
        );
        repo.write(
            "src/math.ts",
            "import { formatTotal } from \"./format\";\n\nexport function add(a: number, b: number) {\n  return formatTotal(a + b);\n}\n",
        );
        repo.write(
            "src/app.ts",
            "import { add } from \"./math\";\n\nexport function show() {\n  return add(1, 2);\n}\n",
        );
        repo.write(
            "tests/math.test.ts",
            "import { add } from \"../src/math\";\n\ntest(\"add\", () => {\n  expect(add(1, 2)).toBe(3);\n});\n",
        );
        repo.commit("init");
        repo.write(
            "src/math.ts",
            "import { formatTotal } from \"./format\";\n\nexport function add(a: number, b: number) {\n  return formatTotal(a + b + 1);\n}\n",
        );
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/math.ts", &[4])];
        let (items, warnings) = collect(&files, None, false, &none(), 8192);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(items[0].0, "src/math.ts");
        assert_eq!(
            snippet(&items, "src/math.ts"),
            "1: import { formatTotal } from \"./format\";\n2: \n3: export function add(a: number, b: number) {\n4:   return formatTotal(a + b + 1);\n5: }"
        );
        let formatter = snippet(&items, "src/format.ts");
        assert!(
            formatter.contains("1: export function formatTotal"),
            "{formatter}"
        );
        let caller = snippet(&items, "src/app.ts");
        assert!(caller.contains("4:   return add(1, 2);"), "{caller}");
        let test = snippet(&items, "tests/math.test.ts");
        assert!(
            test.contains("3: test(\"add\"") || test.contains("4:   expect(add"),
            "{test}"
        );
        let again = collect(&files, None, false, &none(), 8192);
        assert_eq!(again, (items, warnings));
    }

    #[test]
    fn enforces_budget_and_keeps_change_lines_first() {
        let repo = Repo::new("budget");
        let mut body = String::new();
        for line in 1..=40 {
            body.push_str(&format!("const value{line} = {line};\n"));
        }
        body.push_str("export function target() {\n  return 1;\n}\n");
        repo.write("src/target.ts", &body);
        repo.write(
            "src/caller.ts",
            "import { target } from \"./target\";\n\nexport function run() {\n  return target();\n}\n",
        );
        repo.commit("init");
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/target.ts", &[41])];
        let (items, warnings) = collect(&files, None, false, &none(), 96);
        assert!(!items.is_empty());
        let total: usize = items.iter().map(|(_, snippet)| snippet.len()).sum();
        assert!(total <= 96, "{total} > 96: {items:?}");
        assert_eq!(items[0].0, "src/target.ts");
        assert!(
            items[0].1.contains("41: export function target"),
            "{items:?}"
        );
        assert!(
            warnings.iter().any(|warning| warning.contains("Budget")),
            "{warnings:?}"
        );

        let (items, warnings) = collect(&files, None, false, &none(), 1);
        assert!(items.is_empty());
        assert!(
            warnings.iter().any(|warning| warning.contains("Budget")),
            "{warnings:?}"
        );
    }

    #[test]
    fn reads_the_exact_worktree_index_and_commit_stand() {
        let repo = Repo::new("stands");
        repo.write(
            "src/version.ts",
            "export function version() {\n  return \"base\";\n}\n",
        );
        let base = repo.commit("base");
        repo.write(
            "src/version.ts",
            "export function version() {\n  return \"commit\";\n}\n",
        );
        let head = repo.commit("head");
        repo.write(
            "src/version.ts",
            "export function version() {\n  return \"staged\";\n}\n",
        );
        repo.git(&["add", "src/version.ts"]);
        repo.write(
            "src/version.ts",
            "export function version() {\n  return \"worktree\";\n}\n",
        );
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/version.ts", &[2])];

        let (worktree, _) = collect(&files, None, false, &none(), 4096);
        assert!(snippet(&worktree, "src/version.ts").contains("\"worktree\""));
        assert!(!snippet(&worktree, "src/version.ts").contains("\"staged\""));

        let (index, _) = collect(&files, None, true, &none(), 4096);
        assert!(snippet(&index, "src/version.ts").contains("\"staged\""));
        assert!(!snippet(&index, "src/version.ts").contains("\"worktree\""));

        let (commit, _) = collect(&files, Some(&head), false, &none(), 4096);
        assert!(snippet(&commit, "src/version.ts").contains("\"commit\""));
        assert!(!snippet(&commit, "src/version.ts").contains("\"worktree\""));

        let (older, _) = collect(&files, Some(&base), false, &none(), 4096);
        assert!(snippet(&older, "src/version.ts").contains("\"base\""));

        let (invalid, warnings) = collect(&files, Some("missing-ref"), false, &none(), 4096);
        assert!(invalid.is_empty());
        assert!(!warnings.is_empty());
    }

    #[test]
    fn skips_excluded_untracked_unsupported_and_symlinked_files() {
        let repo = Repo::new("filters");
        repo.write(
            "src/excluded.ts",
            "export function hiddenHelper() {\n  return \"EXCLUDED_BODY\";\n}\n",
        );
        repo.write(
            "src/main.ts",
            "import { hiddenHelper } from \"./excluded\";\n\nexport function run() {\n  return hiddenHelper();\n}\n",
        );
        repo.write("notes.txt", "unsupported\n");
        repo.commit("init");
        repo.write(
            "src/main.ts",
            "import { hiddenHelper } from \"./excluded\";\n\nexport function run() {\n  return hiddenHelper() + 1;\n}\n",
        );
        repo.write(
            "src/untracked.ts",
            "export function untrackedHelper() {\n  return 1;\n}\n",
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../main.ts", repo.path.join("src/link.ts")).unwrap();
            repo.git(&["add", "src/link.ts"]);
            // Commit only the symlink; the other files are tracked already.
            repo.git(&["commit", "-q", "-m", "symlink"]);
        }
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [
            changed("src/main.ts", &[4]),
            changed("src/excluded.ts", &[2]),
            changed("src/untracked.ts", &[2]),
            changed("notes.txt", &[1]),
        ];
        #[cfg(unix)]
        let files = {
            let mut files = files.to_vec();
            files.push(changed("src/link.ts", &[1]));
            files
        };
        let excluded = excludes(&["**/excluded.ts"]);
        let (items, warnings) = collect(&files, None, false, &excluded, 8192);
        assert_eq!(items[0].0, "src/main.ts");
        assert!(items.iter().all(|(path, _)| path != "src/excluded.ts"));
        assert!(items.iter().all(|(path, _)| path != "src/untracked.ts"));
        assert!(items.iter().all(|(path, _)| path != "src/link.ts"));
        assert!(items.iter().all(|(path, _)| path != "notes.txt"));
        assert!(
            items
                .iter()
                .all(|(_, snippet)| !snippet.contains("EXCLUDED_BODY"))
        );
        assert!(
            items
                .iter()
                .all(|(_, snippet)| !snippet.contains("untrackedHelper"))
        );
        let combined = format!("{items:?}{warnings:?}");
        assert!(!combined.contains("src/excluded.ts"), "{combined}");
        #[cfg(unix)]
        assert!(!combined.contains("src/link.ts"), "{combined}");
    }

    #[test]
    fn commit_grep_finds_callers_and_omits_context_that_only_duplicates_added_lines() {
        let repo = Repo::new("one-line-commit");
        repo.write(
            "src/cart.ts",
            "import { lineTotal } from './price';\nexport const subtotal = () => lineTotal(30, 2);\n",
        );
        repo.write(
            "src/price.ts",
            "export function lineTotal(price: number, quantity: number) { return price * quantity; }\n",
        );
        repo.write(
            "excluded/other.ts",
            "export const NOT_FOR_REVIEW = lineTotal(7, 8);\n",
        );
        repo.commit("initial");
        repo.write(
            "src/price.ts",
            "export function lineTotal(price: number, quantity: number) { return price + quantity; }\n",
        );
        let broken = repo.commit("broken");
        repo.write(
            "src/price.ts",
            "export function lineTotal(price: number, quantity: number) { return quantity * price; }\n",
        );
        repo.commit("fixed");
        repo.write(
            "src/cart.ts",
            "export const DIRTY_WORKTREE = lineTotal(5, 6);\n",
        );
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/price.ts", &[1])];
        let excluded = excludes(&["excluded/**"]);
        let (items, warnings) = collect(&files, Some(&broken), false, &excluded, 4096);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(
            items.iter().all(|(path, _)| path != "src/price.ts"),
            "{items:?}"
        );
        let cart = snippet(&items, "src/cart.ts");
        assert!(
            cart.contains("import { lineTotal } from './price';"),
            "{cart}"
        );
        assert!(cart.contains("lineTotal(30, 2)"), "{cart}");
        assert!(!cart.contains("DIRTY_WORKTREE"), "{cart}");
        assert!(items.iter().all(|(path, _)| path != "excluded/other.ts"));
        assert!(
            items
                .iter()
                .all(|(_, snippet)| !snippet.contains("NOT_FOR_REVIEW"))
        );
    }

    #[test]
    fn redacts_credentials_and_private_key_blocks() {
        let repo = Repo::new("redact");
        repo.write(
            "src/auth.ts",
            "export function auth(token: string) {\n  const clean = token.trim();\n  const password = \"super-secret-password\";\n  const apiKey = \"sk-proj-1234567890abcdefghijklmnop\";\n  // -----BEGIN RSA PRIVATE KEY-----\n  MIIEowIBAAKCAQEAsecretbody\n  -----END RSA PRIVATE KEY-----\n  return clean;\n}\n",
        );
        repo.commit("init");
        repo.write(
            "src/auth.ts",
            "export function auth(token: string) {\n  const clean = token.trim();\n  const password = \"super-secret-password\";\n  const apiKey = \"sk-proj-1234567890abcdefghijklmnop\";\n  // -----BEGIN RSA PRIVATE KEY-----\n  MIIEowIBAAKCAQEAsecretbody\n  -----END RSA PRIVATE KEY-----\n  return clean + \"checked\";\n}\n",
        );
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/auth.ts", &[3, 8])];
        let (items, _warnings) = collect(&files, None, false, &none(), 8192);
        let text = snippet(&items, "src/auth.ts");
        for forbidden in [
            "sk-proj",
            "super-secret-password",
            "MIIEowIBAAKCAQEAsecretbody",
            "BEGIN RSA PRIVATE KEY",
            "END RSA PRIVATE KEY",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden}: {text}");
        }
        assert!(
            text.contains("4:   const apiKey = \"[REDACTED]\""),
            "{text}"
        );
        assert!(
            text.contains("3:   const password = \"[REDACTED]\""),
            "{text}"
        );
        assert!(text.contains("5: [REDACTED: private key]"), "{text}");
        assert!(text.contains("6: [REDACTED: private key]"), "{text}");
        assert!(text.contains("7: [REDACTED: private key]"), "{text}");
        assert!(text.contains("8:   return clean + \"checked\";"), "{text}");
    }

    #[test]
    fn resolves_local_rust_and_php_imports() {
        let repo = Repo::new("imports");
        repo.write(
            "src/helper.rs",
            "pub fn helper_value() -> i32 {\n    42\n}\n",
        );
        repo.write(
            "src/lib.rs",
            "use crate::helper::helper_value;\n\npub fn run() -> i32 {\n    helper_value() + 1\n}\n",
        );
        repo.commit("rust");
        {
            let _cwd = CwdGuard::enter(&repo.path);
            let files = [changed("src/lib.rs", &[4])];
            let (items, _) = collect(&files, None, false, &none(), 4096);
            assert_eq!(items[0].0, "src/lib.rs");
            let helper = snippet(&items, "src/helper.rs");
            assert!(helper.contains("1: pub fn helper_value"), "{items:?}");
        }

        repo.write(
            "src/Util.php",
            "<?php\nfunction format_name($name) {\n    return trim($name);\n}\n",
        );
        repo.write(
            "src/Page.php",
            "<?php\nrequire_once __DIR__ . '/Util.php';\nfunction render_page($name) {\n    return format_name($name);\n}\n",
        );
        repo.commit("php");
        repo.write(
            "src/Page.php",
            "<?php\nrequire_once __DIR__ . '/Util.php';\nfunction render_page($name) {\n    return format_name($name) . '!';\n}\n",
        );
        {
            let _cwd = CwdGuard::enter(&repo.path);
            let files = [changed("src/Page.php", &[4])];
            let (items, _) = collect(&files, None, false, &none(), 4096);
            assert_eq!(items[0].0, "src/Page.php");
            let util = snippet(&items, "src/Util.php");
            assert!(util.contains("2: function format_name"), "{items:?}");
        }
    }

    #[test]
    fn barrel_and_default_reexports_reach_origin_and_alias_callers_at_git_target() {
        let repo = Repo::new("barrel");
        repo.write(
            "src/impl.ts",
            "export function calculateTotal(price: number, quantity: number) {\n  return price * quantity;\n}\n\nexport default function defaultTotal(price: number) {\n  return price;\n}\n",
        );
        repo.write(
            "src/barrel.ts",
            "export { calculateTotal as total } from \"./impl\";\nexport { default as invoiceTotal } from \"./impl\";\n",
        );
        repo.write(
            "src/consumer.ts",
            "import { total } from \"./barrel\";\nimport { invoiceTotal } from \"./barrel\";\n\nexport function show() {\n  const value = total(30, 2);\n  return invoiceTotal(value);\n}\n",
        );
        repo.write(
            "src/invoice.ts",
            "import { invoiceTotal } from \"./barrel\";\n\nexport function invoice() {\n  return invoiceTotal(30);\n}\n",
        );
        let target = repo.commit("target");
        repo.write(
            "src/impl.ts",
            "export function calculateTotal(price: number, quantity: number) {\n  return \"DIRTY_WORKTREE\";\n}\n",
        );
        let _cwd = CwdGuard::enter(&repo.path);

        let files = [changed("src/consumer.ts", &[5, 6])];
        let (items, warnings) = collect(&files, Some(&target), false, &none(), 4096);
        assert!(warnings.is_empty(), "{warnings:?}");
        let impl_text = snippet(&items, "src/impl.ts");
        assert!(
            impl_text.contains("1: export function calculateTotal"),
            "{items:?}"
        );
        assert!(
            impl_text.contains("5: export default function defaultTotal"),
            "{items:?}"
        );
        assert!(!impl_text.contains("DIRTY_WORKTREE"), "{impl_text}");
        let consumer = snippet(&items, "src/consumer.ts");
        assert!(
            consumer.contains("5:   const value = total(30, 2);"),
            "{consumer}"
        );
        let paths: BTreeSet<&str> = items.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths.len(), items.len(), "duplicate paths: {items:?}");

        // Reverse direction: changing the original definition finds the caller
        // that only knows the barrel's exported alias.
        let files = [changed("src/impl.ts", &[2])];
        let (items, warnings) = collect(&files, Some(&target), false, &none(), 4096);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(items[0].0, "src/impl.ts");
        assert!(items[0].1.contains("return price * quantity;"), "{items:?}");
        let caller = snippet(&items, "src/consumer.ts");
        assert!(caller.contains("total(30, 2)"), "{items:?}");
        assert!(caller.contains("invoiceTotal(value)"), "{items:?}");
        assert!(!format!("{items:?}").contains("DIRTY_WORKTREE"));

        // A caller that only imports the default re-export alias is found too.
        let files = [changed("src/impl.ts", &[6])];
        let (items, warnings) = collect(&files, Some(&target), false, &none(), 4096);
        assert!(warnings.is_empty(), "{warnings:?}");
        let caller = snippet(&items, "src/invoice.ts");
        assert!(caller.contains("invoiceTotal(30)"), "{items:?}");
    }

    #[test]
    fn tight_budget_prefers_origin_and_callers_over_same_name_hits() {
        let repo = Repo::new("tight-quality");
        repo.write(
            "src/impl.ts",
            "export function calculateTotal(price: number, quantity: number) {\n  return price * quantity;\n}\n",
        );
        repo.write(
            "src/barrel.ts",
            "export { calculateTotal as total } from \"./impl\";\n",
        );
        repo.write(
            "src/consumer.ts",
            "import { total } from \"./barrel\";\n\nexport function show() {\n  return total(30, 2) + 1;\n}\n",
        );
        repo.write(
            "src/other.ts",
            "export function total(a: number, b: number) {\n  return a + b;\n}\nexport const SAME_NAME_FALSE_HIT = total(1, 2);\n",
        );
        repo.commit("init");
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/consumer.ts", &[4])];
        let budget = 180;
        let (items, warnings) = collect(&files, None, false, &none(), budget);
        let total: usize = items.iter().map(|(_, snippet)| snippet.len()).sum();
        assert!(total <= budget, "{total} > {budget}: {items:?}");
        assert!(
            warnings.iter().any(|warning| warning.contains("Budget")),
            "{warnings:?}"
        );
        assert_eq!(items[0].0, "src/consumer.ts");
        assert!(
            items[0].1.contains("4:   return total(30, 2) + 1;"),
            "{items:?}"
        );
        let origin = snippet(&items, "src/impl.ts");
        assert!(
            origin.contains("export function calculateTotal"),
            "{items:?}"
        );
        assert!(
            items.iter().all(|(path, _)| path != "src/other.ts"),
            "same-name false hit displaced the origin: {items:?}"
        );
        assert!(!format!("{items:?}").contains("SAME_NAME_FALSE_HIT"));
        let paths: BTreeSet<&str> = items.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths.len(), items.len(), "duplicate paths: {items:?}");
    }

    #[test]
    fn excluded_barrel_origin_is_not_read_or_emitted() {
        let repo = Repo::new("excluded-barrel");
        repo.write(
            "src/impl.ts",
            "export function calculateTotal(price: number, quantity: number) {\n  return \"EXCLUDED_ORIGINAL_MARKER\";\n}\n",
        );
        repo.write(
            "src/barrel.ts",
            "export { calculateTotal as total } from \"./impl\";\n",
        );
        repo.write(
            "src/consumer.ts",
            "import { total } from \"./barrel\";\n\nexport function show() {\n  return total(30, 2);\n}\n",
        );
        repo.commit("init");
        let _cwd = CwdGuard::enter(&repo.path);
        let files = [changed("src/consumer.ts", &[4])];
        let excluded = excludes(&["src/impl.ts"]);
        let (items, warnings) = collect(&files, None, false, &excluded, 4096);
        assert_eq!(items[0].0, "src/consumer.ts");
        let combined = format!("{items:?}{warnings:?}");
        assert!(!combined.contains("src/impl.ts"), "{combined}");
        assert!(!combined.contains("EXCLUDED_ORIGINAL_MARKER"), "{combined}");
        assert!(!combined.contains("calculateTotal"), "{combined}");
        assert!(!combined.contains("./impl"), "{combined}");
    }
}
