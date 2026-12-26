//! Deliberately limited, non-causal hints between reproduction results and AI
//! findings.
//!
//! Two relations are distinguished, both from trusted spec data only:
//!
//! * **explicit**: the spec lists the finding's exact AI rule in `rules` and
//!   its `paths` (or explicit result location) covers the finding's file;
//! * **path-only**: only the file path matches, as for specs without `rules`.
//!
//! Explicit assignments are mentioned first. Neither kind claims that a test
//! reproduces, proves or causes the AI finding, including when the test
//! reports a regression. Coverage and rules come from the structured
//! comparison result, never from the user-facing finding message. Static
//! findings are left untouched.
//!
//! Hints are deduplicated only within one `correlate` call via local state.
//! The finding message itself is never searched for markers: model-authored
//! text can imitate a hint prefix but can never suppress a real test hint.

use super::{plan::pattern_matcher, valid_repo_path};
use crate::model::{Finding, Source};
use globset::GlobMatcher;
use std::collections::HashSet;

/// At most this many results are mentioned on one finding.
const MAX_HINTS_PER_FINDING: usize = 2;
/// Keeps the copied result summary short even if a report message is huge.
const MAX_SUMMARY_CHARS: usize = 240;
const PATH_HINT_PREFIX: &str = "Hinweis: Pfadbezogener Regressionstest";
const EXPLICIT_HINT_PREFIX: &str = "Hinweis: Ausdrücklich zugeordneter Regressionstest";
const PATH_ONLY_NOTE: &str = "Weitere pfadbezogene Regressionstests";
const MIXED_NOTE: &str = "Weitere zugeordnete oder pfadbezogene Regressionstests";

/// Structured, trusted coverage of one reproduction result. Never serialized
/// into a finding or report.
#[derive(Clone)]
pub(super) struct TestCoverage {
    pub paths: Vec<String>,
    pub rules: Vec<String>,
}

struct ResultHint<'a> {
    rule: &'a str,
    summary: &'a str,
    patterns: Vec<GlobMatcher>,
    exact_path: Option<&'a str>,
    assigned_rules: &'a [String],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchKind {
    Explicit,
    PathOnly,
}

impl ResultHint<'_> {
    fn covers(&self, path: &str) -> bool {
        self.exact_path == Some(path) || self.patterns.iter().any(|pattern| pattern.is_match(path))
    }

    fn kind_for(&self, finding: &Finding) -> MatchKind {
        if self.assigned_rules.iter().any(|rule| rule == &finding.rule) {
            MatchKind::Explicit
        } else {
            MatchKind::PathOnly
        }
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn hint_prefix(kind: MatchKind, result_rule: &str, finding_rule: &str) -> String {
    match kind {
        MatchKind::Explicit => {
            format!("{EXPLICIT_HINT_PREFIX} {result_rule} für Regel {finding_rule} ")
        }
        MatchKind::PathOnly => format!("{PATH_HINT_PREFIX} {result_rule} "),
    }
}

fn hint_sentence(kind: MatchKind, result_rule: &str, finding_rule: &str, summary: &str) -> String {
    match kind {
        MatchKind::Explicit => format!(
            " {EXPLICIT_HINT_PREFIX} {result_rule} für Regel {finding_rule} ({summary}). Die Zuordnung stammt aus der vertrauenswürdigen Regel- und Pfadangabe des Testplans; sie belegt weder Ursache noch Reproduktion genau dieses KI-Befunds, auch eine Regression ist kein Kausalnachweis."
        ),
        MatchKind::PathOnly => format!(
            " {PATH_HINT_PREFIX} {result_rule} ({summary}). Kein Beleg für Ursache oder Reproduktion genau dieses KI-Befunds; Zuordnung nur über den Dateipfad. Auch eine Regression ist kein Kausalnachweis."
        ),
    }
}

/// Appends short hints from `results` to matching AI findings.
///
/// `coverage[i]` holds the trusted path globs and explicit AI rules of
/// `results[i]`. A result with a matching rule and path is an explicit
/// assignment and is mentioned before path-only results, regardless of their
/// order. Only findings with `Source::Llm`, a valid repository-relative
/// `path` and at most [`MAX_HINTS_PER_FINDING`] hints are annotated.
///
/// Deduplication uses local state for this call only. Existing message text
/// (including a model-written lookalike hint or note) is never treated as a
/// reason to skip a real hint, because in production `correlate` runs once
/// per comparison.
pub(super) fn correlate(findings: &mut [Finding], results: &[Finding], coverage: &[TestCoverage]) {
    if findings.is_empty() || results.is_empty() {
        return;
    }
    // Compile each trusted glob once per correlation, not once per finding.
    let hints: Vec<ResultHint<'_>> = results
        .iter()
        .zip(coverage)
        .filter_map(|(result, coverage)| {
            if !matches!(result.source, Source::Repro)
                || !result.rule.starts_with("repro.")
                || result.rule == "repro.setup"
            {
                return None;
            }
            let patterns: Vec<GlobMatcher> = coverage
                .paths
                .iter()
                .filter_map(|pattern| pattern_matcher(pattern))
                .collect();
            // Plain specs without `paths` may still carry their explicit
            // result location; the generic fallback is never treated as a
            // repository path.
            let exact_path = if patterns.is_empty() && result.path != "Reproduktion" {
                Some(result.path.as_str())
            } else {
                None
            };
            Some(ResultHint {
                rule: &result.rule,
                summary: &result.message,
                patterns,
                exact_path,
                assigned_rules: &coverage.rules,
            })
        })
        .collect();
    if hints.is_empty() {
        return;
    }
    for finding in findings.iter_mut() {
        if !matches!(finding.source, Source::Llm) || !valid_repo_path(&finding.path) {
            continue;
        }
        let mut matching: Vec<(MatchKind, &ResultHint<'_>)> = hints
            .iter()
            .filter(|hint| hint.covers(&finding.path))
            .map(|hint| (hint.kind_for(finding), hint))
            .collect();
        if matching.is_empty() {
            continue;
        }
        // Stable sort: explicit rule-and-path assignments first, path-only
        // results keep their plan order afterwards.
        matching.sort_by_key(|(kind, _)| matches!(kind, MatchKind::PathOnly));
        let has_explicit = matching
            .iter()
            .any(|(kind, _)| matches!(kind, MatchKind::Explicit));

        // Purely call-local deduplication. Never inspect `finding.message`:
        // model text may contain lookalike prefixes or notes and must not be
        // able to suppress real hints.
        let mut seen_prefixes: HashSet<String> = HashSet::new();
        let mut mentioned = 0usize;
        for (kind, hint) in &matching {
            let prefix = hint_prefix(*kind, hint.rule, &finding.rule);
            if !seen_prefixes.insert(prefix) {
                continue;
            }
            if mentioned >= MAX_HINTS_PER_FINDING {
                break;
            }
            let summary = truncate_chars(hint.summary.trim_end_matches('.'), MAX_SUMMARY_CHARS);
            let sentence = hint_sentence(*kind, hint.rule, &finding.rule, &summary);
            finding
                .test_notes_start
                .get_or_insert(finding.message.len());
            finding.message.push_str(&sentence);
            mentioned += 1;
        }
        if matching.len() > MAX_HINTS_PER_FINDING {
            let note = if has_explicit {
                MIXED_NOTE
            } else {
                PATH_ONLY_NOTE
            };
            finding.message.push_str(&format!(
                " {note} ({} insgesamt) sind nicht aufgeführt.",
                matching.len()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Severity;

    fn finding(path: &str, source: Source, message: &str) -> Finding {
        Finding {
            path: path.into(),
            line: 3,
            severity: Severity::Warning,
            rule: "ai.missing-check".into(),
            message: message.into(),
            suggestion: None,
            source,
            verification: None,
            test_notes_start: None,
        }
    }

    fn result(id: &str, path: &str, summary: &str) -> Finding {
        Finding {
            path: path.into(),
            line: u32::from(path != "Reproduktion"),
            severity: Severity::Info,
            rule: format!("repro.{id}"),
            message: format!("{summary} Test-ID: 0123456789ab"),
            suggestion: None,
            source: Source::Repro,
            verification: None,
            test_notes_start: None,
        }
    }

    fn coverage(paths: &[&str], rules: &[&str]) -> TestCoverage {
        TestCoverage {
            paths: paths.iter().map(|item| (*item).to_owned()).collect(),
            rules: rules.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    #[test]
    fn path_only_hint_without_rules_keeps_behavior() {
        let mut findings = [
            finding(
                "src/api/users.ts",
                Source::Llm,
                "Fehler wird nicht behandelt.",
            ),
            finding("src/api/users.ts", Source::Static, "statisch"),
            finding("src/other.ts", Source::Llm, "anderer Pfad"),
        ];
        let original = findings[1].message.clone();
        let results = [result(
            "api",
            "Reproduktion",
            "Behoben laut Test: aaaaaaaaaaaa FAIL → bbbbbbbbbbbb PASS.",
        )];
        correlate(&mut findings, &results, &[coverage(&["src/api/**"], &[])]);

        let message = &findings[0].message;
        assert!(message.starts_with("Fehler wird nicht behandelt. Hinweis: Pfadbezogener Regressionstest repro.api (Behoben laut Test: aaaaaaaaaaaa FAIL → bbbbbbbbbbbb PASS. Test-ID: 0123456789ab)."));
        assert!(
            message.contains("Kein Beleg für Ursache oder Reproduktion genau dieses KI-Befunds")
        );
        assert!(message.contains("Zuordnung nur über den Dateipfad"));
        assert!(message.contains("Auch eine Regression ist kein Kausalnachweis"));
        assert!(!message.contains("verursacht"));
        assert!(!message.contains("Ausdrücklich zugeordneter"));
        assert_eq!(findings[1].message, original);
        assert_eq!(findings[2].message, "anderer Pfad");
    }

    #[test]
    fn explicit_rule_and_path_is_worded_differently_and_regression_is_no_proof() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let results = [result(
            "a",
            "Reproduktion",
            "Regression laut Test: aaaaaaaaaaaa PASS → bbbbbbbbbbbb FAIL.",
        )];
        correlate(
            &mut findings,
            &results,
            &[coverage(&["src/a.ts"], &["ai.missing-check"])],
        );
        let message = &findings[0].message;
        assert!(message.contains(
            "Hinweis: Ausdrücklich zugeordneter Regressionstest repro.a für Regel ai.missing-check"
        ));
        assert!(message.contains("Regression laut Test"));
        assert!(message.contains("vertrauenswürdigen Regel- und Pfadangabe des Testplans"));
        assert!(message.contains("auch eine Regression ist kein Kausalnachweis"));
        assert!(!message.contains("Pfadbezogener Regressionstest"));
        assert!(!message.contains("verursacht"));
    }

    #[test]
    fn explicit_assignment_requires_both_same_rule_and_matching_path() {
        // Same rule on another path: no hint at all.
        let mut findings = [finding("src/other.ts", Source::Llm, "Befund.")];
        let results = [result("a", "Reproduktion", "Behoben laut Test.")];
        correlate(
            &mut findings,
            &results,
            &[coverage(&["src/a.ts"], &["ai.missing-check"])],
        );
        assert_eq!(findings[0].message, "Befund.");

        // Same path but another AI rule: only a path-only hint.
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund."), {
            let mut other = finding("src/a.ts", Source::Llm, "Befund.");
            other.rule = "ai.other-rule".into();
            other
        }];
        correlate(
            &mut findings,
            &results,
            &[coverage(&["src/a.ts"], &["ai.missing-check"])],
        );
        assert!(findings[0].message.contains(
            "Hinweis: Ausdrücklich zugeordneter Regressionstest repro.a für Regel ai.missing-check"
        ));
        assert!(
            findings[1]
                .message
                .contains("Hinweis: Pfadbezogener Regressionstest repro.a ")
        );
        assert!(!findings[1].message.contains("Ausdrücklich"));
    }

    #[test]
    fn explicit_hints_are_prioritized_over_path_only_hints() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let results = [
            result("path0", "Reproduktion", "Weiterhin reproduzierbar."),
            result("path1", "Reproduktion", "Weiterhin reproduzierbar."),
            result("explicit", "Reproduktion", "Behoben laut Test."),
        ];
        let coverages = [
            coverage(&["src/a.ts"], &[]),
            coverage(&["src/a.ts"], &["ai.other-rule"]),
            coverage(&["src/a.ts"], &["ai.missing-check"]),
        ];
        correlate(&mut findings, &results, &coverages);
        let message = &findings[0].message;
        let explicit_at = message
            .find("Ausdrücklich zugeordneter Regressionstest repro.explicit")
            .expect("explicit hint missing");
        let path_at = message
            .find("Pfadbezogener Regressionstest repro.path0")
            .expect("first path hint missing");
        assert!(
            explicit_at < path_at,
            "explicit hint must come first: {message}"
        );
        assert!(!message.contains("repro.path1"));
        assert!(message.contains(
            "Weitere zugeordnete oder pfadbezogene Regressionstests (3 insgesamt) sind nicht aufgeführt."
        ));
    }

    #[test]
    fn two_explicit_hints_fill_the_limit_before_path_only_results() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let results = [
            result("path", "Reproduktion", "Weiterhin reproduzierbar."),
            result("explicit1", "Reproduktion", "Regression laut Test."),
            result("explicit2", "Reproduktion", "Behoben laut Test."),
        ];
        let coverages = [
            coverage(&["src/a.ts"], &[]),
            coverage(&["src/a.ts"], &["ai.missing-check"]),
            coverage(&["src/a.ts"], &["ai.missing-check"]),
        ];
        correlate(&mut findings, &results, &coverages);
        let message = &findings[0].message;
        assert!(message.contains("repro.explicit1"));
        assert!(message.contains("repro.explicit2"));
        assert!(!message.contains("repro.path"));
        assert!(message.contains("(3 insgesamt)"));
    }

    #[test]
    fn hints_are_limited_to_two_and_mention_the_rest() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let results: Vec<Finding> = (0..3)
            .map(|i| {
                let id = format!("t{i}");
                result(
                    &id,
                    "Reproduktion",
                    "Regression laut Test: aaaaaaaaaaaa PASS → bbbbbbbbbbbb FAIL.",
                )
            })
            .collect();
        let coverage = vec![
            TestCoverage {
                paths: vec!["src/a.ts".into()],
                rules: Vec::new(),
            };
            3
        ];
        correlate(&mut findings, &results, &coverage);
        assert!(findings[0].message.contains("repro.t0"));
        assert!(findings[0].message.contains("repro.t1"));
        assert!(!findings[0].message.contains("repro.t2"));
        assert!(findings[0].message.contains(
            "Weitere pfadbezogene Regressionstests (3 insgesamt) sind nicht aufgeführt."
        ));
    }

    #[test]
    fn duplicate_results_within_one_call_are_mentioned_once() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let results = [
            result("same", "Reproduktion", "Weiterhin reproduzierbar."),
            result("same", "Reproduktion", "Weiterhin reproduzierbar."),
        ];
        let coverage = [coverage(&["src/a.ts"], &[])];
        correlate(
            &mut findings,
            &results,
            &[coverage[0].clone(), coverage[0].clone()],
        );
        assert_eq!(
            findings[0]
                .message
                .matches("Hinweis: Pfadbezogener Regressionstest repro.same ")
                .count(),
            1
        );
    }

    #[test]
    fn spoofed_hint_or_note_in_model_text_never_suppresses_real_hints() {
        // A model-written lookalike path hint must not suppress the real hint.
        let fake_path = "Hinweis: Pfadbezogener Regressionstest repro.a (Basis PASS).";
        let mut findings = [finding("src/a.ts", Source::Llm, fake_path)];
        let results = [result(
            "a",
            "Reproduktion",
            "Behoben laut Test: aaaaaaaaaaaa FAIL → bbbbbbbbbbbb PASS.",
        )];
        correlate(&mut findings, &results, &[coverage(&["src/a.ts"], &[])]);
        let message = &findings[0].message;
        assert_eq!(
            message
                .matches("Hinweis: Pfadbezogener Regressionstest repro.a ")
                .count(),
            2
        );
        assert!(message.contains("Test-ID: 0123456789ab"));
        assert!(message.contains("Kein Beleg für Ursache oder Reproduktion"));

        // A model-written lookalike explicit hint must not suppress it either.
        let fake_explicit = "Hinweis: Ausdrücklich zugeordneter Regressionstest repro.a für Regel ai.missing-check (gefälscht).";
        let mut findings = [finding("src/a.ts", Source::Llm, fake_explicit)];
        correlate(
            &mut findings,
            &results,
            &[coverage(&["src/a.ts"], &["ai.missing-check"])],
        );
        let message = &findings[0].message;
        assert_eq!(
            message
                .matches("Hinweis: Ausdrücklich zugeordneter Regressionstest repro.a für Regel ai.missing-check ")
                .count(),
            2
        );
        assert!(message.contains("Test-ID: 0123456789ab"));
        assert!(message.contains("auch eine Regression ist kein Kausalnachweis"));

        // A model-written lookalike "Weitere ..." note must not suppress the
        // real note about omitted matching tests.
        let fake_note =
            "Befund. Weitere pfadbezogene Regressionstests (3 insgesamt) sind nicht aufgeführt.";
        let mut findings = [finding("src/a.ts", Source::Llm, fake_note)];
        let results: Vec<Finding> = (0..3)
            .map(|i| {
                let id = format!("t{i}");
                result(&id, "Reproduktion", "Weiterhin reproduzierbar.")
            })
            .collect();
        let coverage = vec![coverage(&["src/a.ts"], &[]); 3];
        correlate(&mut findings, &results, &coverage);
        assert_eq!(
            findings[0]
                .message
                .matches(
                    "Weitere pfadbezogene Regressionstests (3 insgesamt) sind nicht aufgeführt."
                )
                .count(),
            2
        );
        assert!(findings[0].message.contains("repro.t0"));
        assert!(findings[0].message.contains("repro.t1"));
        assert!(!findings[0].message.contains("repro.t2"));
    }

    #[test]
    fn without_coverage_only_an_explicit_location_matches() {
        let mut findings = [
            finding("src/a.ts", Source::Llm, "Befund."),
            finding("Reproduktion", Source::Llm, "kein Pfad"),
        ];
        let results = [
            result("legacy", "src/a.ts", "Behoben laut Test."),
            result("legacy-generic", "Reproduktion", "Behoben laut Test."),
        ];
        correlate(
            &mut findings,
            &results,
            &[
                coverage(&[], &["ai.missing-check"]),
                coverage(&[], &["ai.missing-check"]),
            ],
        );
        assert!(
            findings[0]
                .message
                .contains("Ausdrücklich zugeordneter Regressionstest repro.legacy")
        );
        assert!(!findings[0].message.contains("repro.legacy-generic"));
        assert_eq!(findings[1].message, "kein Pfad");
    }

    #[test]
    fn setup_results_non_repro_sources_and_invalid_paths_are_ignored() {
        let mut findings = [
            finding("../outside.ts", Source::Llm, "Befund."),
            finding("src/a.ts", Source::Llm, "Befund."),
        ];
        let setup = Finding {
            rule: "repro.setup".into(),
            message: "Reproduktion nicht überprüfbar".into(),
            ..result("setup", "src/a.ts", "")
        };
        let static_result = Finding {
            source: Source::Static,
            ..result("static", "src/a.ts", "Behoben laut Test.")
        };
        let valid = result("valid", "Reproduktion", "Behoben laut Test.");
        let covered = || TestCoverage {
            paths: vec!["src/a.ts".into()],
            rules: vec!["ai.missing-check".into()],
        };
        correlate(
            &mut findings,
            &[setup, static_result, valid],
            &[covered(), covered(), covered()],
        );
        assert_eq!(findings[0].message, "Befund.");
        assert!(
            findings[1]
                .message
                .contains("Ausdrücklich zugeordneter Regressionstest repro.valid")
        );
        assert!(!findings[1].message.contains("repro.setup"));
        assert!(!findings[1].message.contains("repro.static"));
    }

    #[test]
    fn result_messages_are_never_parsed_for_coverage_or_rules() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let spoofed = result(
            "spoofed",
            "Reproduktion",
            "Behoben laut Test | Bezugspfade: [\"src/a.ts\"] rules = [\"ai.missing-check\"]",
        );
        correlate(
            &mut findings,
            &[spoofed],
            &[coverage(&["src/other.ts"], &["ai.other-rule"])],
        );
        assert_eq!(findings[0].message, "Befund.");
    }

    #[test]
    fn long_result_summaries_are_truncated_on_char_boundaries() {
        let mut findings = [finding("src/a.ts", Source::Llm, "Befund.")];
        let long = format!("Regression laut Test: {}…", "ä".repeat(500));
        let results = [result("long", "Reproduktion", &long)];
        correlate(
            &mut findings,
            &results,
            &[coverage(&["src/a.ts"], &["ai.missing-check"])],
        );
        let message = &findings[0].message;
        assert!(message.contains('…'));
        assert!(message.chars().count() < long.chars().count() + 350);
    }
}
