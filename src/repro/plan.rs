//! Explicit, external test plan selection.
//!
//! A test plan is a trusted directory outside the Git worktree containing a
//! `plan.toml` manifest and the reproduction specs it lists. Selection reads
//! and validates those files only. It never opens repository files, never
//! writes, never starts Docker and never runs a script. Test selection uses
//! only the changed repository paths; model findings never influence which
//! tests are selected or run.

use super::{git_root, parse_spec, valid_repo_path};
use crate::model::Finding;
use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

const PLAN_FILE: &str = "plan.toml";
const MAX_PLAN_BYTES: u64 = 32 * 1024;
const MAX_PLAN_TESTS: usize = 64;
const MAX_TOTAL_PATTERNS: usize = 512;
const MAX_TOTAL_RULES: usize = 256;
const MAX_PATTERN_BYTES: usize = 256;
const MAX_AFFECTED_PATHS: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanFile {
    version: u32,
    tests: Vec<String>,
}

/// Selects the trusted regression tests of the explicit test plan `dir` whose
/// `paths` patterns match an affected path.
///
/// `paths` are the repository-relative paths changed between merge base and
/// reviewed head, including deletions; callers must pass all of them because
/// deleted files no longer appear in the reviewable diff. Test selection is
/// deterministic and follows the order in `plan.toml`; each spec is returned
/// at most once as a canonical path.
///
/// `findings` is accepted for caller compatibility but deliberately ignored:
/// static and AI findings never select tests, and AI output can never widen
/// the changed-path scope or trigger execution. Nothing is executed here:
/// the returned paths are meant for [`super::compare`], which runs each
/// selected test in a fresh container.
pub fn select_plan(dir: &Path, paths: &[String], findings: &[Finding]) -> Result<Vec<PathBuf>> {
    let root = git_root()?;
    select_plan_in(dir, paths, findings, &root)
}

fn select_plan_in(
    dir: &Path,
    paths: &[String],
    _findings: &[Finding],
    root: &Path,
) -> Result<Vec<PathBuf>> {
    let dir = dir
        .canonicalize()
        .context("Testplan-Verzeichnis fehlt oder ist ungültig")?;
    ensure!(dir.is_dir(), "Testplan-Verzeichnis fehlt oder ist ungültig");
    ensure!(
        !dir.starts_with(root),
        "Testplan-Verzeichnis muss außerhalb des Git-Arbeitsbaums liegen"
    );

    let plan = read_plan(&dir)?;
    ensure!(
        plan.version == 1,
        "Nicht unterstützte Testplan-Version (erwartet: 1)"
    );
    ensure!(
        plan.tests.len() <= MAX_PLAN_TESTS,
        "Testplan darf höchstens {MAX_PLAN_TESTS} Tests enthalten"
    );

    let mut seen_entries = HashSet::new();
    for entry in &plan.tests {
        ensure!(
            valid_repo_path(entry),
            "Ungültiger Testdateipfad im Testplan"
        );
        ensure!(
            Path::new(entry).extension().and_then(|ext| ext.to_str()) == Some("toml"),
            "Testdatei im Testplan muss eine .toml-Datei sein"
        );
        ensure!(
            seen_entries.insert(entry.as_str()),
            "Testdatei ist im Testplan doppelt eingetragen"
        );
    }

    // Validate the complete plan, including tests that may not be selected.
    // A broken trusted plan is a configuration error, not a silent skip.
    let mut ids = HashSet::new();
    let mut total_patterns = 0usize;
    let mut total_rules = 0usize;
    let mut planned = Vec::with_capacity(plan.tests.len());
    for entry in &plan.tests {
        let path = resolve_entry(&dir, entry)?;
        let text = fs::read_to_string(&path).context("Testdatei im Testplan nicht lesbar")?;
        let spec = parse_spec(&text)?;
        ensure!(
            !spec.paths.is_empty(),
            "Test im Testplan benötigt mindestens ein Pfadmuster"
        );
        total_patterns += spec.paths.len();
        ensure!(
            total_patterns <= MAX_TOTAL_PATTERNS,
            "Testplan enthält zu viele Pfadmuster (max. {MAX_TOTAL_PATTERNS})"
        );
        total_rules += spec.rules.len();
        ensure!(
            total_rules <= MAX_TOTAL_RULES,
            "Testplan enthält zu viele Regelzuordnungen (max. {MAX_TOTAL_RULES})"
        );
        ensure!(
            ids.insert(spec.id.clone()),
            "Doppelte Repro-ID im Testplan: {}",
            spec.id
        );
        let patterns = spec
            .paths
            .iter()
            .map(|pattern| {
                pattern_matcher(pattern)
                    .context("Ungültiges Pfadmuster im Testplan")
                    .map(|matcher| (pattern.clone(), matcher))
            })
            .collect::<Result<Vec<_>>>()?;
        planned.push((path, patterns));
    }

    // Only changed paths define the selection scope. Findings, including AI
    // findings, are intentionally not consulted here.
    let mut affected: Vec<&str> = Vec::new();
    let mut seen_paths = HashSet::new();
    for path in paths {
        add_affected(&mut affected, &mut seen_paths, path)?;
    }

    Ok(planned
        .into_iter()
        .filter(|(_, patterns)| {
            affected
                .iter()
                .any(|path| patterns.iter().any(|(_, matcher)| matcher.is_match(path)))
        })
        .map(|(path, _)| path)
        .collect())
}

fn add_affected<'a>(
    affected: &mut Vec<&'a str>,
    seen: &mut HashSet<&'a str>,
    path: &'a str,
) -> Result<()> {
    if !valid_repo_path(path) || !seen.insert(path) {
        return Ok(());
    }
    ensure!(
        affected.len() < MAX_AFFECTED_PATHS,
        "Zu viele betroffene Pfade für den Testplan (max. {MAX_AFFECTED_PATHS})"
    );
    affected.push(path);
    Ok(())
}

fn read_plan(dir: &Path) -> Result<PlanFile> {
    let path = dir.join(PLAN_FILE);
    let meta = fs::symlink_metadata(&path).context("Testplan-Datei fehlt (plan.toml)")?;
    ensure!(
        !meta.file_type().is_symlink(),
        "Testplan-Datei darf kein Symlink sein"
    );
    ensure!(
        meta.file_type().is_file(),
        "Testplan-Datei muss eine reguläre Datei sein"
    );
    ensure!(
        meta.len() <= MAX_PLAN_BYTES,
        "Ungültige Testplan-Datei (max. 32 KiB)"
    );
    let text = fs::read_to_string(&path).context("Testplan-Datei nicht lesbar")?;
    toml::from_str(&text).map_err(|_| anyhow::anyhow!("Ungültige Testplan-TOML-Datei"))
}

/// Resolves one manifest entry strictly inside `dir`: relative `.toml` path,
/// no symlink in any component, regular file and within the size limit.
fn resolve_entry(dir: &Path, entry: &str) -> Result<PathBuf> {
    let mut current = dir.to_path_buf();
    let mut last = None;
    for component in Path::new(entry).components() {
        let Component::Normal(part) = component else {
            anyhow::bail!("Ungültiger Testdateipfad im Testplan");
        };
        current.push(part);
        let meta = fs::symlink_metadata(&current).context("Testdatei fehlt im Testplan")?;
        ensure!(
            !meta.file_type().is_symlink(),
            "Symlinks im Testplan sind nicht erlaubt"
        );
        last = Some(meta);
    }
    let meta = last.context("Ungültiger Testdateipfad im Testplan")?;
    ensure!(
        meta.file_type().is_file(),
        "Testdatei im Testplan muss eine reguläre Datei sein"
    );
    ensure!(
        meta.len() <= super::MAX_SPEC_BYTES,
        "Ungültige Repro-Datei (max. 32 KiB)"
    );
    let canonical = current
        .canonicalize()
        .context("Testdatei im Testplan nicht lesbar")?;
    ensure!(
        canonical.starts_with(dir),
        "Testdatei muss innerhalb des Testplan-Verzeichnisses liegen"
    );
    Ok(canonical)
}

/// Validates a repository-relative path glob from a trusted spec.
pub(super) fn validate_pattern(pattern: &str) -> Result<()> {
    ensure!(
        !pattern.is_empty() && pattern.len() <= MAX_PATTERN_BYTES,
        "Ungültiges Pfadmuster im Testplan (1 bis {MAX_PATTERN_BYTES} Bytes)"
    );
    ensure!(
        !pattern.chars().any(|c| c.is_control())
            && !pattern.contains('\\')
            && !pattern.starts_with('/')
            && !pattern.starts_with('!')
            && pattern
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..")),
        "Ungültiges Pfadmuster im Testplan"
    );
    pattern_matcher(pattern).context("Ungültiges Pfadmuster im Testplan")?;
    Ok(())
}

/// Compiles a path glob with `*` not crossing `/`; `**` matches directories.
pub(super) fn pattern_matcher(pattern: &str) -> Option<GlobMatcher> {
    GlobBuilder::new(pattern)
        .case_insensitive(false)
        .literal_separator(true)
        .backslash_escape(false)
        .build()
        .ok()
        .map(|glob| glob.compile_matcher())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Severity, Source};
    use crate::repro::MAX_PATTERNS_PER_TEST;
    use std::{
        env,
        sync::atomic::{AtomicU64, Ordering},
    };

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let path = env::temp_dir().join(format!(
                "ordnung-plan-{}-{}-{tag}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.path.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn dir(&self, rel: &str) -> PathBuf {
            let path = self.path.join(rel);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn toml_paths(paths: &[&str]) -> String {
        format!(
            "[{}]",
            paths
                .iter()
                .map(|p| format!("\"{p}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    fn spec(id: &str, paths: &[&str]) -> String {
        format!(
            "id = \"{id}\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = {}\nscript = \"printf 'ORDNUNG:PASS\\\\n'\"\n",
            toml_paths(paths)
        )
    }

    fn plan(entries: &[&str]) -> String {
        format!("version = 1\ntests = {}\n", toml_paths(entries))
    }

    fn diff(path: &str) -> String {
        path.into()
    }

    fn finding(path: &str, source: Source) -> Finding {
        Finding {
            path: path.into(),
            line: 1,
            severity: Severity::Warning,
            rule: "test".into(),
            message: String::new(),
            suggestion: None,
            source,
            verification: None,
            test_notes_start: None,
        }
    }

    /// Repository root and trusted plan directory next to each other.
    struct Fixture {
        _temp: TempDir,
        root: PathBuf,
        plan: PathBuf,
    }

    impl Fixture {
        fn new(tests: &[(&str, &str, &[&str])]) -> Self {
            let temp = TempDir::new("fixture");
            let root = temp.dir("repo");
            let plan_dir = temp.dir("trusted/plan");
            let entries: Vec<&str> = tests.iter().map(|(name, _, _)| *name).collect();
            temp.write("trusted/plan/plan.toml", &plan(&entries));
            for (name, id, paths) in tests {
                temp.write(&format!("trusted/plan/{name}"), &spec(id, paths));
            }
            Self {
                _temp: temp,
                root: root.canonicalize().unwrap(),
                plan: plan_dir.canonicalize().unwrap(),
            }
        }

        fn select(&self, paths: &[String], findings: &[Finding]) -> Result<Vec<PathBuf>> {
            select_plan_in(&self.plan, paths, findings, &self.root)
        }
    }

    #[test]
    fn selects_only_by_changed_paths_in_plan_order() {
        let fx = Fixture::new(&[
            ("docs.toml", "docs", &["docs/**"]),
            ("calc.toml", "calc", &["src/calc.js"]),
            ("api.toml", "api", &["src/api/**"]),
            ("unused.toml", "unused", &["src/unused/**"]),
        ]);
        let changed = [diff("src/calc.js")];
        let findings = [
            finding("src/calc.js", Source::Static),
            finding("src/api/routes/users.ts", Source::Llm),
            // Reproduction results are not source paths and must not select.
            finding("docs/guide.md", Source::Repro),
            finding("src/unused/../../api/secret.ts", Source::Llm),
            finding("../outside/src/api/secret.ts", Source::Llm),
        ];
        let selected = fx.select(&changed, &findings).unwrap();
        assert_eq!(selected, [fx.plan.join("calc.toml")]);

        // Findings, including AI findings, never widen the changed-path scope.
        let selected = fx
            .select(&[], &[finding("src/api/a.ts", Source::Llm)])
            .unwrap();
        assert_eq!(selected, Vec::<PathBuf>::new());
        let selected = fx
            .select(&[], &[finding("src/calc.js", Source::Static)])
            .unwrap();
        assert_eq!(selected, Vec::<PathBuf>::new());

        // Deleted paths are passed explicitly by the caller and do select.
        let deleted = [diff("src/api/removed.ts")];
        let selected = fx.select(&deleted, &[]).unwrap();
        assert_eq!(selected, [fx.plan.join("api.toml")]);
    }

    #[test]
    fn globs_do_not_cross_directory_boundaries_without_double_star() {
        let fx = Fixture::new(&[
            ("flat.toml", "flat", &["src/*.ts"]),
            ("deep.toml", "deep", &["src/**/*.ts"]),
            ("root.toml", "root", &["**/*.md"]),
        ]);
        let selected = fx.select(&[diff("src/deep/a.ts")], &[]).unwrap();
        assert_eq!(selected, [fx.plan.join("deep.toml")]);

        let selected = fx.select(&[diff("src/a.ts")], &[]).unwrap();
        assert_eq!(
            selected,
            [fx.plan.join("flat.toml"), fx.plan.join("deep.toml")]
        );

        let selected = fx.select(&[diff("README.md")], &[]).unwrap();
        assert_eq!(selected, [fx.plan.join("root.toml")]);
    }

    #[test]
    fn invalid_finding_paths_are_ignored() {
        let fx = Fixture::new(&[("all.toml", "all", &["**"])]);
        let findings = [
            finding("../escape.js", Source::Llm),
            finding("/etc/passwd", Source::Llm),
            finding("src\\calc.js", Source::Llm),
            finding("src/./calc.js", Source::Llm),
            finding("src//calc.js", Source::Llm),
            finding("src/calc.js\0", Source::Llm),
            finding("", Source::Llm),
        ];
        assert_eq!(fx.select(&[], &findings).unwrap(), Vec::<PathBuf>::new());
    }

    #[test]
    fn empty_plan_selects_nothing() {
        let fx = Fixture::new(&[]);
        assert_eq!(
            fx.select(&[diff("src/calc.js")], &[]).unwrap(),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn duplicate_paths_and_patterns_return_each_spec_once() {
        let fx = Fixture::new(&[
            ("both.toml", "both", &["src/**", "src/calc.js", "src/**"]),
            ("calc.toml", "calc", &["src/calc.js"]),
        ]);
        let files = [diff("src/calc.js"), diff("src/calc.js")];
        let findings = [finding("src/calc.js", Source::Llm)];
        let selected = fx.select(&files, &findings).unwrap();
        assert_eq!(
            selected,
            [fx.plan.join("both.toml"), fx.plan.join("calc.toml")]
        );
    }

    #[test]
    fn plan_and_specs_must_live_outside_the_worktree() {
        let temp = TempDir::new("inside");
        let root = temp.dir("repo").canonicalize().unwrap();
        temp.write("repo/trusted/plan.toml", &plan(&[]));
        let err = select_plan_in(&temp.path.join("repo/trusted"), &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("außerhalb des Git-Arbeitsbaums"));
        let err = select_plan_in(&temp.path.join("repo"), &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("außerhalb des Git-Arbeitsbaums"));
    }

    #[test]
    fn missing_or_malformed_plan_is_reported_clearly() {
        let temp = TempDir::new("badplan");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan").canonicalize().unwrap();
        let err = select_plan_in(&temp.path.join("missing"), &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("Testplan-Verzeichnis fehlt"));

        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("plan.toml"));

        for (name, body, needle) in [
            ("unknown", "version = 1\ntests = []\nextra = true\n", "TOML"),
            ("version", "version = 2\ntests = []\n", "Version"),
            ("missing_version", "tests = []\n", "TOML"),
            ("bad_type", "version = 1\ntests = \"plan.toml\"\n", "TOML"),
            (
                "absolute",
                "version = 1\ntests = [\"/etc/passwd.toml\"]\n",
                "Testdateipfad",
            ),
            (
                "traversal",
                "version = 1\ntests = [\"../plan.toml\"]\n",
                "Testdateipfad",
            ),
            (
                "backslash",
                "version = 1\ntests = [\"sub\\\\a.toml\"]\n",
                "Testdateipfad",
            ),
            (
                "extension",
                "version = 1\ntests = [\"plan.txt\"]\n",
                ".toml",
            ),
            (
                "duplicate",
                "version = 1\ntests = [\"a.toml\", \"a.toml\"]\n",
                "doppelt",
            ),
        ] {
            temp.write("plan/plan.toml", body);
            let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
            let text = format!("{err:#}");
            assert!(text.contains(needle), "{name}: {text}");
        }

        let too_many = (0..=MAX_PLAN_TESTS)
            .map(|i| format!("\"t{i}.toml\""))
            .collect::<Vec<_>>()
            .join(", ");
        temp.write(
            "plan/plan.toml",
            &format!("version = 1\ntests = [{too_many}]\n"),
        );
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("höchstens 64"));

        let big = format!("# {}\nversion = 1\ntests = []\n", "x".repeat(33 * 1024));
        temp.write("plan/plan.toml", &big);
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("max. 32 KiB"));
    }

    #[test]
    fn broken_unselected_spec_still_fails_the_plan() {
        let temp = TempDir::new("broken");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        temp.write("plan/plan.toml", &plan(&["a.toml", "b.toml"]));
        temp.write("plan/a.toml", &spec("a", &["src/a.js"]));
        temp.write("plan/b.toml", "id = 'b'\n");
        let err = select_plan_in(&plan_dir, &[diff("src/a.js")], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("Repro-TOML"));
    }

    #[test]
    fn spec_entries_need_patterns_unique_ids_and_limits() {
        let temp = TempDir::new("specs");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        let run = || select_plan_in(&plan_dir, &[diff("src/a.js")], &[], &root);

        temp.write("plan/plan.toml", &plan(&["a.toml"]));
        temp.write("plan/a.toml", &spec("a", &[]));
        let err = run().unwrap_err();
        assert!(format!("{err:#}").contains("mindestens ein Pfadmuster"));

        temp.write("plan/a.toml", &spec("a", &["src/a.js"]));
        temp.write("plan/b.toml", &spec("a", &["src/b.js"]));
        temp.write("plan/plan.toml", &plan(&["a.toml", "b.toml"]));
        let err = run().unwrap_err();
        assert!(format!("{err:#}").contains("Doppelte Repro-ID"));

        for bad in [
            "../outside.js",
            "/abs.js",
            "src\\a.js",
            "!src/a.js",
            "src//a.js",
            "src/./a.js",
            "src/../a.js",
            "",
            "[unclosed",
        ] {
            temp.write("plan/b.toml", &spec("b", &[bad]));
            let err = run().unwrap_err();
            assert!(
                format!("{err:#}").contains("Pfadmuster")
                    || format!("{err:#}").contains("Ungültige Repro"),
                "pattern {bad:?}: {err:#}"
            );
        }
        let long = format!("{}.js", "a".repeat(MAX_PATTERN_BYTES));
        temp.write("plan/b.toml", &spec("b", &[&long]));
        assert!(run().is_err());

        let many: Vec<String> = (0..=MAX_PATTERNS_PER_TEST)
            .map(|i| format!("\"src/{i}.js\""))
            .collect();
        let paths = format!("[{}]", many.join(", "));
        temp.write(
            "plan/b.toml",
            &format!("id = \"b\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = {paths}\nscript = \"true\"\n"),
        );
        let err = run().unwrap_err();
        assert!(format!("{err:#}").contains("Zu viele Pfadmuster"));
    }

    #[test]
    fn explicit_rules_are_validated_and_bounded() {
        let fx = Fixture::new(&[("calc.toml", "calc", &["src/calc.js"])]);
        let write_spec = |rules: &[&str]| {
            let rules = toml_paths(rules);
            fx._temp.write(
                "trusted/plan/calc.toml",
                &format!(
                    "id = \"calc\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = [\"src/calc.js\"]\nrules = {rules}\nscript = \"true\"\n"
                ),
            );
        };

        write_spec(&["ai.missing-await", "ai.some-rule_1.2"]);
        assert_eq!(
            fx.select(&[diff("src/calc.js")], &[]).unwrap(),
            [fx.plan.join("calc.toml")]
        );
        write_spec(&[]);
        assert_eq!(
            fx.select(&[diff("src/calc.js")], &[]).unwrap(),
            [fx.plan.join("calc.toml")]
        );

        for bad in [
            "",
            "ai.",
            "missing-await",
            "AI.missing",
            "ai.missing await",
            "ai.missing/await",
            "ai.-leading",
            "ai.trailing-",
            "ai.ä",
        ] {
            write_spec(&[bad]);
            let err = fx.select(&[diff("src/calc.js")], &[]).unwrap_err();
            assert!(
                format!("{err:#}").contains("Regelzuordnung"),
                "rule {bad:?}: {err:#}"
            );
        }
        let too_long = format!("ai.{}", "a".repeat(126));
        assert!(too_long.len() > 128);
        write_spec(&[&too_long]);
        assert!(fx.select(&[diff("src/calc.js")], &[]).is_err());

        write_spec(&["ai.missing-await", "ai.missing-await"]);
        let err = fx.select(&[diff("src/calc.js")], &[]).unwrap_err();
        assert!(format!("{err:#}").contains("Doppelte Regelzuordnung"));

        let max_rules: Vec<String> = (0..=16).map(|i| format!("ai.rule-{i}")).collect();
        let max_refs: Vec<&str> = max_rules.iter().map(String::as_str).collect();
        write_spec(&max_refs);
        let err = fx.select(&[diff("src/calc.js")], &[]).unwrap_err();
        assert!(format!("{err:#}").contains("Zu viele Regeln pro Test"));

        // Wrong TOML type is a parse error, not a silent ignore.
        fx._temp.write(
            "trusted/plan/calc.toml",
            &format!(
                "id = \"calc\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = [\"src/calc.js\"]\nrules = \"ai.some-rule\"\nscript = \"true\"\n"
            ),
        );
        assert!(fx.select(&[diff("src/calc.js")], &[]).is_err());
    }

    #[test]
    fn total_rule_assignments_across_the_plan_are_limited() {
        let temp = TempDir::new("rules-total");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        let mut entries = Vec::new();
        for test in 0..17 {
            let name = format!("t{test}.toml");
            let rules: Vec<String> = (0..16).map(|i| format!("\"ai.rule-{test}-{i}\"")).collect();
            temp.write(
                &format!("plan/{name}"),
                &format!(
                    "id = \"t{test}\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = [\"src/a.js\"]\nrules = [{}]\nscript = \"true\"\n",
                    rules.join(", ")
                ),
            );
            entries.push(format!("\"{name}\""));
        }
        temp.write(
            "plan/plan.toml",
            &format!("version = 1\ntests = [{}]\n", entries.join(", ")),
        );
        // 17 * 16 = 272 rule assignments exceed the plan limit of 256.
        let err = select_plan_in(&plan_dir, &[diff("src/a.js")], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("zu viele Regelzuordnungen"));
    }

    #[test]
    fn total_pattern_count_is_limited() {
        let temp = TempDir::new("total");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        let mut entries = Vec::new();
        for test in 0..17 {
            let name = format!("t{test}.toml");
            let patterns: Vec<String> = (0..32)
                .map(|i| format!("\"src/t{test}/p{i}.js\""))
                .collect();
            let paths = format!("[{}]", patterns.join(", "));
            temp.write(
                &format!("plan/{name}"),
                &format!("id = \"t{test}\"\nimage = \"node@sha256:{DIGEST}\"\ntimeout_seconds = 5\npaths = {paths}\nscript = \"true\"\n"),
            );
            entries.push(format!("\"{name}\""));
        }
        temp.write(
            "plan/plan.toml",
            &format!("version = 1\ntests = [{}]\n", entries.join(", ")),
        );
        let err = select_plan_in(&plan_dir, &[diff("src/t0/p0.js")], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("zu viele Pfadmuster"));
    }

    #[test]
    fn missing_and_oversized_spec_files_fail_before_selection() {
        let temp = TempDir::new("files");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        temp.write("plan/plan.toml", &plan(&["missing.toml"]));
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("fehlt im Testplan"));

        temp.write("plan/plan.toml", &plan(&["big.toml"]));
        let big = format!(
            "# {}\n{}",
            "x".repeat(33 * 1024),
            spec("big", &["src/a.js"])
        );
        temp.write("plan/big.toml", &big);
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("max. 32 KiB"));

        temp.write("plan/plan.toml", &plan(&["sub.toml"]));
        temp.dir("plan/sub.toml");
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("reguläre Datei"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_inside_the_plan_are_rejected() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new("links");
        let root = temp.dir("repo").canonicalize().unwrap();
        let plan_dir = temp.dir("plan");
        temp.write("outside.toml", &spec("outside", &["src/a.js"]));

        symlink(
            temp.path.join("outside.toml"),
            temp.path.join("plan/link.toml"),
        )
        .unwrap();
        temp.write("plan/plan.toml", &plan(&["link.toml"]));
        let err = select_plan_in(&plan_dir, &[diff("src/a.js")], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("Symlink"));

        // A symlinked directory component must not be followed either.
        fs::remove_file(temp.path.join("plan/link.toml")).unwrap();
        symlink(&plan_dir, temp.path.join("plan/dir")).unwrap();
        temp.write("plan/plan.toml", &plan(&["dir/plan.toml"]));
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("Symlink"));

        fs::remove_file(temp.path.join("plan/dir")).unwrap();
        symlink(
            temp.path.join("outside.toml"),
            temp.path.join("plan/real.toml"),
        )
        .unwrap();
        temp.write("plan/plan.toml", &plan(&["real.toml"]));
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("Symlink"));

        // plan.toml itself must not be a symlink.
        let plan_real = temp.path.join("plan/plan-real.toml");
        fs::write(&plan_real, plan(&[])).unwrap();
        fs::remove_file(temp.path.join("plan/plan.toml")).unwrap();
        symlink(&plan_real, temp.path.join("plan/plan.toml")).unwrap();
        let err = select_plan_in(&plan_dir, &[], &[], &root).unwrap_err();
        assert!(format!("{err:#}").contains("kein Symlink"));
    }

    #[test]
    fn affected_path_count_is_limited() {
        let fx = Fixture::new(&[("all.toml", "all", &["src/**"])]);
        let files: Vec<String> = (0..MAX_AFFECTED_PATHS)
            .map(|i| diff(&format!("src/file{i}.js")))
            .collect();
        let selected = fx.select(&files, &[]).unwrap();
        assert_eq!(selected, [fx.plan.join("all.toml")]);

        let mut files = files;
        files.push(diff("src/one-too-many.js"));
        let err = fx.select(&files, &[]).unwrap_err();
        assert!(format!("{err:#}").contains("Zu viele betroffene Pfade"));
    }
}
