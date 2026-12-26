use crate::{docker, model::*, snapshot};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

mod correlate;
mod plan;
use correlate::{TestCoverage, correlate};
pub use plan::select_plan;

/// Upper bound for a single trusted reproduction TOML file.
const MAX_SPEC_BYTES: u64 = 32 * 1024;
/// Upper bound for the repository path globs of one test.
const MAX_PATTERNS_PER_TEST: usize = 32;
/// Upper bound for explicit AI rule assignments of one test.
const MAX_RULES_PER_TEST: usize = 16;
/// Upper bound for one explicitly assigned AI rule ID.
const MAX_RULE_BYTES: usize = 128;
/// Upper bound for a repository path in a spec, pattern or finding.
const MAX_REPO_PATH_BYTES: usize = 4096;
/// Global container-time budget for one `compare` call. Every individual
/// container timeout is clamped to the remaining time, and no container is
/// started once the budget is exhausted. This bounds a plan run to 10 minutes
/// instead of `plan size * repeats * per-spec timeout`.
const TOTAL_CONTAINER_BUDGET_SECONDS: u64 = 600;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    id: String,
    image: String,
    script: String,
    timeout_seconds: u64,
    path: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    rules: Vec<String>,
}

/// Repository-relative path without traversal, absolute or control parts.
fn valid_repo_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_REPO_PATH_BYTES
        && !path.contains('\\')
        && !path.chars().any(|c| c.is_control())
        && !path.starts_with('/')
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// An explicit test assignment names a normalized AI finding rule exactly:
/// `ai.` plus a slug of ASCII letters, digits, `.`, `_` and `-`. It only
/// affects hint wording, never test selection or execution.
fn valid_ai_rule(rule: &str) -> bool {
    let Some(slug) = rule.strip_prefix("ai.") else {
        return false;
    };
    !slug.is_empty()
        && rule.len() <= MAX_RULE_BYTES
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && slug
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && slug
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn parse_spec(text: &str) -> Result<Spec> {
    let spec: Spec =
        toml::from_str(text).map_err(|_| anyhow::anyhow!("Ungültige Repro-TOML-Datei"))?;
    ensure!(
        !spec.id.is_empty()
            && spec.id.len() <= 64
            && spec
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "Ungültige Repro-ID"
    );
    ensure!(
        regex::Regex::new(r"^[a-z0-9][a-z0-9./:_-]*@sha256:[a-f0-9]{64}$")?.is_match(&spec.image),
        "Docker-Image mit SHA-256-Digest erforderlich"
    );
    ensure!(
        (1..=300).contains(&spec.timeout_seconds),
        "Timeout muss zwischen 1 und 300 Sekunden liegen"
    );
    ensure!(
        !spec.script.trim().is_empty() && !spec.script.contains('\0'),
        "Testskript fehlt oder ist ungültig"
    );
    if let Some(p) = &spec.path {
        ensure!(valid_repo_path(p), "Ungültiger relativer Testpfad");
    }
    ensure!(
        spec.paths.len() <= MAX_PATTERNS_PER_TEST,
        "Zu viele Pfadmuster pro Test (max. {MAX_PATTERNS_PER_TEST})"
    );
    for pattern in &spec.paths {
        plan::validate_pattern(pattern)?;
    }
    ensure!(
        spec.rules.len() <= MAX_RULES_PER_TEST,
        "Zu viele Regeln pro Test (max. {MAX_RULES_PER_TEST})"
    );
    let mut seen_rules = HashSet::new();
    for rule in &spec.rules {
        ensure!(
            valid_ai_rule(rule),
            "Ungültige Regelzuordnung im Test (erwartet ai.<slug>, max. {MAX_RULE_BYTES} Bytes)"
        );
        ensure!(
            seen_rules.insert(rule.as_str()),
            "Doppelte Regelzuordnung im Test"
        );
    }
    Ok(spec)
}

/// Loads a trusted reproduction spec and returns its canonical path. The
/// canonical path lets callers deduplicate identical specs without accepting
/// two different specs that claim the same ID.
fn load(path: &Path, root: &Path) -> Result<(PathBuf, Spec)> {
    let path = path.canonicalize().context("Repro-Datei fehlt")?;
    ensure!(
        !path.starts_with(root),
        "Repro-Datei muss außerhalb des Git-Arbeitsbaums liegen"
    );
    ensure!(
        path.is_file() && path.metadata()?.len() <= MAX_SPEC_BYTES,
        "Ungültige Repro-Datei (max. 32 KiB)"
    );
    let text = fs::read_to_string(&path).context("Repro-Datei nicht lesbar")?;
    let spec = parse_spec(&text)?;
    Ok((path, spec))
}

pub(super) fn git_root() -> Result<PathBuf> {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("Git nicht verfügbar")?;
    ensure!(root.status.success(), "Git-Arbeitsbaum fehlt");
    Path::new(String::from_utf8(root.stdout)?.trim_end_matches(['\n', '\r']))
        .canonicalize()
        .context("Git-Arbeitsbaum nicht lesbar")
}

fn verdict(before: bool, after: bool) -> (&'static str, Severity) {
    match (before, after) {
        (false, true) => ("Behoben laut Test", Severity::Info),
        (true, false) => ("Regression laut Test", Severity::Error),
        (false, false) => ("Weiterhin reproduzierbar", Severity::Error),
        (true, true) => ("Nicht reproduziert", Severity::Info),
    }
}

fn check_pair(
    old: &[u8],
    new: &[u8],
    mut run: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<(bool, bool)> {
    let a = run(old).context("Basis")?;
    let b = run(new).context("HEAD")?;
    // Repeat changes of state in fresh containers before claiming a fix/regression.
    if a != b {
        ensure!(
            run(old).context("Basis (Wiederholung)")? == a
                && run(new).context("HEAD (Wiederholung)")? == b,
            "Widersprüchliche Wiederholung"
        );
    }
    Ok((a, b))
}

/// Runs one container invocation within the global budget. The per-call
/// timeout is the spec timeout clamped to the remaining whole seconds. If the
/// budget is exhausted (or less than one second remains), the container is
/// not started at all.
fn run_with_budget(
    deadline: Instant,
    now: Instant,
    requested_seconds: u64,
    run: impl FnOnce(u64) -> Result<bool>,
) -> Result<bool> {
    let remaining = deadline.saturating_duration_since(now).as_secs();
    if remaining == 0 {
        bail!(
            "Gesamtzeitlimit von {TOTAL_CONTAINER_BUDGET_SECONDS} Sekunden erreicht; Test wurde nicht gestartet"
        );
    }
    let budget = requested_seconds.min(remaining);
    if budget < requested_seconds {
        run(budget).with_context(|| {
            format!(
                "Gesamtzeitlimit von {TOTAL_CONTAINER_BUDGET_SECONDS} Sekunden erreicht (Testbudget {budget} s)"
            )
        })
    } else {
        run(budget)
    }
}

/// Runs every given trusted spec against the merge-base and the reviewed
/// commit. Nothing is cached: every call re-reads the specs, re-archives both
/// commits and starts fresh containers. Identical paths in `paths` are only
/// run once; distinct specs with the same ID are rejected.
///
/// All container runs of one call share a global budget of
/// [`TOTAL_CONTAINER_BUDGET_SECONDS`]. Once it is exhausted, remaining tests
/// are reported as `Nicht überprüfbar` without starting another container.
///
/// Trusted path coverage and optional explicit `rules` stay in a structured
/// internal result. The returned reproduction findings carry only the
/// unchanged user-facing verdict message and `Test-ID`; before returning,
/// short non-causal hints are appended to matching AI findings in `findings`
/// (see [`correlate`]). Explicit rule-and-path assignments are prioritized
/// over path-only hints.
pub fn compare(
    paths: &[PathBuf],
    commits: &(String, String),
    findings: &mut [Finding],
) -> Result<(Vec<Finding>, bool)> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(TOTAL_CONTAINER_BUDGET_SECONDS))
        .context("Gesamtzeitlimit nicht darstellbar")?;
    let root = git_root()?;
    let mut seen_paths = HashSet::new();
    let mut ids = HashSet::new();
    let mut specs = Vec::new();
    for path in paths {
        let (canonical, spec) = load(path, &root)?;
        if !seen_paths.insert(canonical) {
            continue;
        }
        ensure!(
            ids.insert(spec.id.clone()),
            "Doppelte Repro-ID: {}",
            spec.id
        );
        specs.push(spec);
    }

    let (before, after) = commits;
    let old = snapshot::archive(before)?;
    let new = snapshot::archive(after)?;
    let mut results = Vec::new();
    let mut coverage = Vec::with_capacity(specs.len());
    let mut failed = false;
    for spec in specs {
        let run = |tar: &[u8]| {
            run_with_budget(deadline, Instant::now(), spec.timeout_seconds, |budget| {
                docker::run(&spec.image, &spec.script, tar, budget)
            })
        };
        let pair = check_pair(&old, &new, run);
        let label = |ok| if ok { "PASS" } else { "FAIL" };
        let (message, severity) = match pair {
            Ok((a, b)) => {
                let (status, level) = verdict(a, b);
                (
                    format!(
                        "{status}: {} {} → {} {}.",
                        &before[..12],
                        label(a),
                        &after[..12],
                        label(b)
                    ),
                    level,
                )
            }
            Err(error) => {
                failed = true;
                (format!("Nicht überprüfbar: {error:#}"), Severity::Warning)
            }
        };
        let fingerprint = Sha256::digest(format!("{}\0{}", spec.image, spec.script));
        results.push(Finding {
            line: u32::from(spec.path.is_some()),
            path: spec.path.unwrap_or_else(|| "Reproduktion".into()),
            severity,
            rule: format!("repro.{}", spec.id),
            message: format!("{message} Test-ID: {:.12}", format!("{fingerprint:x}")),
            suggestion: None,
            source: Source::Repro,
            verification: None,
            test_notes_start: None,
        });
        coverage.push(TestCoverage {
            paths: spec.paths,
            rules: spec.rules,
        });
    }
    correlate(findings, &results, &coverage);
    Ok((results, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flaky_fix_is_not_confirmed() {
        let mut statuses = [false, true, false, false].into_iter();
        assert!(check_pair(b"old", b"new", |_| Ok(statuses.next().unwrap())).is_err());
    }

    #[test]
    fn stable_fix_repeats_identical_snapshots() {
        let mut calls = Vec::new();
        let pair = check_pair(b"old", b"new", |input| {
            calls.push(input.to_owned());
            Ok(input == b"new")
        })
        .unwrap();
        assert_eq!(calls, [b"old", b"new", b"old", b"new"]);
        assert_eq!(pair, (false, true));
    }

    #[test]
    fn global_budget_clamps_timeouts_and_blocks_late_starts() {
        let deadline = Instant::now() + Duration::from_secs(TOTAL_CONTAINER_BUDGET_SECONDS);

        // Plenty of time left: the spec timeout is passed through unchanged.
        let mut seen = None;
        run_with_budget(
            deadline,
            deadline - Duration::from_secs(TOTAL_CONTAINER_BUDGET_SECONDS),
            30,
            |budget| {
                seen = Some(budget);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(seen, Some(30));

        // Little time left: the per-call timeout is clamped to remaining time.
        run_with_budget(deadline, deadline - Duration::from_secs(12), 30, |budget| {
            assert_eq!(budget, 12);
            bail!("container timed out after 12 seconds")
        })
        .map_err(|error| {
            let text = format!("{error:#}");
            assert!(
                text.contains("Gesamtzeitlimit von 600 Sekunden erreicht"),
                "{text}"
            );
            assert!(
                text.contains("container timed out after 12 seconds"),
                "{text}"
            );
            error
        })
        .unwrap_err();

        // At, after or within the last second of the deadline no container starts.
        for now in [
            deadline - Duration::from_millis(999),
            deadline,
            deadline + Duration::from_secs(5),
        ] {
            let mut started = false;
            let error = run_with_budget(deadline, now, 30, |_| {
                started = true;
                Ok(true)
            })
            .unwrap_err();
            assert!(!started, "container started at {now:?}");
            let text = format!("{error:#}");
            assert!(text.contains("Test wurde nicht gestartet"), "{text}");
        }
    }

    #[test]
    fn example_is_a_valid_spec_with_a_digest() {
        let template = include_str!("../examples/repro.toml");
        let spec =
            parse_spec(&template.replace("REPLACE_WITH_LOCAL_IMAGE_DIGEST", &"a".repeat(64)))
                .unwrap();
        assert!(spec.script.contains("ORDNUNG:PASS"));
        assert!(spec.script.contains("ORDNUNG:FAIL"));
        assert_eq!(spec.id, "add-zero");
        assert!(spec.paths.is_empty());
    }

    #[test]
    fn example_specs_without_digest_parse_after_replacement() {
        for (template, placeholder) in [
            (
                include_str!("../examples/e2e/api.toml"),
                "node@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST",
            ),
            (
                include_str!("../examples/e2e/browser.toml"),
                "mcr.microsoft.com/playwright@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST",
            ),
        ] {
            assert!(
                parse_spec(template).is_err(),
                "placeholder must not validate"
            );
            let spec = parse_spec(
                &template.replace(placeholder, &format!("node@sha256:{}", "a".repeat(64))),
            )
            .unwrap();
            assert_eq!(spec.paths, ["src/calc.js"]);
        }
    }

    #[test]
    fn spec_paths_are_validated_before_use() {
        let template = include_str!("../examples/e2e/api.toml").replace(
            "node@sha256:REPLACE_WITH_LOCAL_IMAGE_DIGEST",
            &format!("node@sha256:{}", "a".repeat(64)),
        );
        for bad in [
            "../secret",
            "/etc/passwd",
            "src\\calc.js",
            "",
            "src//calc.js",
            "src/./calc.js",
            "!src/calc.js",
            "[unclosed",
        ] {
            let mutated = template.replace(
                "\"src/calc.js\"",
                &format!("\"{}\"", bad.replace('\\', "\\\\")),
            );
            assert!(
                parse_spec(&mutated).is_err(),
                "should reject pattern {bad:?}"
            );
        }
        let many = (0..=MAX_PATTERNS_PER_TEST)
            .map(|i| format!("\"src/{i}.js\""))
            .collect::<Vec<_>>()
            .join(", ");
        let too_many = template.replace("\"src/calc.js\"", &many);
        assert!(parse_spec(&too_many).is_err(), "pattern count limit");
    }
}
