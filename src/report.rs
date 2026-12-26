use crate::model::*;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Output format for `ordnung check`.
///
/// `Html` is rendered by the dedicated HTML report module; [`render`] rejects it.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
    Github,
    Gitlab,
    Html,
}

/// Render findings in the requested CI or console format.
///
/// Findings are kept in the order given by the caller. JSON and GitLab reports
/// are pretty-printed. GitHub annotations are emitted one per line; an empty
/// finding list produces no output. The returned text has no trailing newline,
/// so callers can print it with `println!`/`writeln!`.
pub fn render(findings: &[Finding], format: Format) -> anyhow::Result<String> {
    match format {
        Format::Text => Ok(render_text(findings)),
        Format::Json => Ok(serde_json::to_string_pretty(findings)?),
        Format::Github => Ok(render_github(findings)),
        Format::Gitlab => Ok(serde_json::to_string_pretty(&render_gitlab(findings))?),
        Format::Html => {
            anyhow::bail!("HTML-Berichte werden separat erzeugt und nicht von render()")
        }
    }
}

fn render_text(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return "Keine Beanstandungen gefunden.".to_string();
    }

    let errors = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    let warnings = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Warning)
        .count();
    let infos = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Info)
        .count();

    let mut out = String::new();
    out.push_str(&format!(
        "Ordnung-Bericht: {} ({}, {}, {})\n",
        pluralize(findings.len(), "Beanstandung", "Beanstandungen"),
        pluralize(errors, "Fehler", "Fehler"),
        pluralize(warnings, "Warnung", "Warnungen"),
        pluralize(infos, "Hinweis", "Hinweise"),
    ));

    for finding in findings {
        out.push('\n');
        if finding.line == 0 {
            out.push_str(&format!("{} [{}]\n", finding.path, finding.rule));
        } else {
            out.push_str(&format!(
                "{} in {}:{} [{}]\n",
                severity_label(finding.severity),
                finding.path,
                finding.line,
                finding.rule
            ));
        }
        push_indented(&mut out, "  ", &finding.message);
        if let Some(suggestion) = finding
            .suggestion
            .as_deref()
            .filter(|suggestion| !suggestion.trim().is_empty())
        {
            out.push_str("  Vorschlag:\n");
            push_indented(&mut out, "    ", suggestion.trim());
        }
        out.push_str(&format!("  Quelle: {}", source_label(&finding.source)));
        if let Some(label) = verification_label(finding) {
            out.push_str(" · ");
            out.push_str(label);
        }
        out.push('\n');
    }
    out.pop();
    out
}

fn pluralize(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "Hinweis",
        Severity::Warning => "Warnung",
        Severity::Error => "Fehler",
    }
}

fn source_label(source: &Source) -> &'static str {
    match source {
        Source::Static => "statisch",
        Source::Llm => "LLM",
        Source::Repro => "Reproduktion",
    }
}

/// Model review status, deliberately distinct from a test reproduction.
fn verification_label(finding: &Finding) -> Option<&'static str> {
    finding.verification.map(|verification| match verification {
        AiVerification::Confirmed => "KI-Gegenprüfung bestätigt",
        AiVerification::Unverified => "KI ohne Gegenprüfung",
    })
}

/// Message body with optional suggestion and verification note appended.
fn finding_message(
    finding: &Finding,
    suggestion_prefix: &str,
    verification_separator: &str,
) -> String {
    let mut message = match finding
        .suggestion
        .as_deref()
        .filter(|suggestion| !suggestion.trim().is_empty())
    {
        Some(suggestion) => format!(
            "{}{} {}",
            finding.message,
            suggestion_prefix,
            suggestion.trim()
        ),
        None => finding.message.clone(),
    };
    if let Some(label) = verification_label(finding) {
        message.push_str(verification_separator);
        message.push_str(label);
    }
    message
}

fn push_indented(out: &mut String, indent: &str, text: &str) {
    if text.is_empty() {
        out.push_str(indent);
        out.push('\n');
        return;
    }
    for line in text.lines() {
        out.push_str(indent);
        out.push_str(line);
        out.push('\n');
    }
}

fn render_github(findings: &[Finding]) -> String {
    let mut out = String::new();
    for (index, finding) in findings.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let level = match finding.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "notice",
        };
        let message = finding_message(finding, "\nVorschlag:", "\n");
        if finding.line == 0 {
            out.push_str(&format!(
                "::{level} title={}::{}",
                escape_github_property(&finding.rule),
                escape_github_data(&message)
            ));
            continue;
        }
        out.push_str(&format!(
            "::{level} file={},line={},title={}::{}",
            escape_github_property(&finding.path),
            finding.line,
            escape_github_property(&finding.rule),
            escape_github_data(&message),
        ));
    }
    out
}

/// Escape a workflow command message (`data`).
fn escape_github_data(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escape a workflow command property value (e.g. `file`, `title`).
fn escape_github_property(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            ':' => out.push_str("%3A"),
            ',' => out.push_str("%2C"),
            _ => out.push(ch),
        }
    }
    out
}

#[derive(Serialize)]
struct GitlabFinding<'a> {
    description: String,
    check_name: &'a str,
    fingerprint: String,
    severity: &'static str,
    location: GitlabLocation<'a>,
}

#[derive(Serialize)]
struct GitlabLocation<'a> {
    path: &'a str,
    lines: GitlabLines,
}

#[derive(Serialize)]
struct GitlabLines {
    begin: u32,
    end: u32,
}

fn render_gitlab(findings: &[Finding]) -> Vec<GitlabFinding<'_>> {
    let mut out = Vec::new();
    let mut occurrences: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    for finding in findings {
        if finding.line == 0
            || (matches!(finding.source, Source::Repro) && finding.severity == Severity::Info)
        {
            continue;
        }
        let base = gitlab_fingerprint(finding);
        let occurrence = occurrences.entry(base.clone()).or_insert(0);
        *occurrence += 1;
        let fingerprint = if *occurrence == 1 {
            base
        } else {
            gitlab_collision_fingerprint(finding, *occurrence)
        };
        out.push(GitlabFinding {
            description: finding_message(finding, " Vorschlag:", " "),
            check_name: &finding.rule,
            fingerprint,
            severity: match finding.severity {
                Severity::Info => "info",
                Severity::Warning => "minor",
                Severity::Error => "major",
            },
            location: GitlabLocation {
                path: &finding.path,
                lines: GitlabLines {
                    begin: finding.line,
                    end: finding.line,
                },
            },
        });
    }
    out
}

/// New, independently verified/reported AI findings carry their own identity
/// derived from rule, path, line and the normalized message. Their
/// suggestion and verification status are presentation details and do not
/// affect the identity. Tradeoff: rewording the message deliberately yields a
/// new GitLab issue (the old one can resolve and a new one opens), while
/// independent findings at the same location no longer inherit each other's
/// identity when findings are reordered or removed.
///
/// Legacy findings (no verification, static, repro) keep the historical
/// fingerprint over rule, path and line, where wording never affected the ID.
fn gitlab_fingerprint(finding: &Finding) -> String {
    let mut hasher = Sha256::new();
    hash_gitlab_identity(&mut hasher, finding);
    hex_encode(&hasher.finalize())
}

fn uses_message_identity(finding: &Finding) -> bool {
    finding.verification.is_some() && matches!(finding.source, Source::Llm)
}

fn normalized_message(message: &str) -> String {
    message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn hash_gitlab_identity(hasher: &mut Sha256, finding: &Finding) {
    if uses_message_identity(finding) {
        hasher.update(b"ordnung-ai-message-v1\0");
        hasher.update(finding.rule.as_bytes());
        hasher.update([0]);
        hasher.update(finding.path.as_bytes());
        hasher.update([0]);
        hasher.update(finding.line.to_be_bytes());
        hasher.update([0]);
        let body = finding
            .test_notes_start
            .and_then(|end| finding.message.get(..end))
            .unwrap_or(&finding.message);
        hasher.update(normalized_message(body).as_bytes());
    } else {
        hasher.update(finding.rule.as_bytes());
        hasher.update([0]);
        hasher.update(finding.path.as_bytes());
        hasher.update([0]);
        hasher.update(finding.line.to_be_bytes());
    }
}

/// Extra fingerprint for a later finding that shares its identity with an
/// earlier one. Domain-separated from [`gitlab_fingerprint`] and keyed by the
/// finding's running occurrence number, so the first finding keeps its
/// original ID and repeated reports stay stable.
fn gitlab_collision_fingerprint(finding: &Finding, occurrence: u64) -> String {
    let mut hasher = Sha256::new();
    hash_gitlab_identity(&mut hasher, finding);
    hasher.update(b"\0collision\0");
    hasher.update(occurrence.to_be_bytes());
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::ValueEnum;
    use serde_json::{Value, json};

    fn finding(
        severity: Severity,
        rule: &str,
        path: &str,
        line: u32,
        message: &str,
        suggestion: Option<&str>,
        source: Source,
    ) -> Finding {
        Finding {
            path: path.to_string(),
            line,
            severity,
            rule: rule.to_string(),
            message: message.to_string(),
            suggestion: suggestion.map(str::to_string),
            source,
            verification: None,
            test_notes_start: None,
        }
    }

    fn gitlab_report(findings: &[Finding]) -> Vec<Value> {
        let rendered = render(findings, Format::Gitlab).unwrap();
        serde_json::from_str(&rendered).unwrap()
    }

    #[test]
    fn formats_are_value_enum_variants() {
        assert_eq!(Format::from_str("text", false).unwrap(), Format::Text);
        assert_eq!(Format::from_str("json", false).unwrap(), Format::Json);
        assert_eq!(Format::from_str("github", false).unwrap(), Format::Github);
        assert_eq!(Format::from_str("gitlab", false).unwrap(), Format::Gitlab);
        assert_eq!(Format::from_str("html", false).unwrap(), Format::Html);
        assert!(Format::from_str("xml", false).is_err());
    }

    #[test]
    fn text_is_german_and_empty_has_clear_message() {
        assert_eq!(
            render(&[], Format::Text).unwrap(),
            "Keine Beanstandungen gefunden."
        );
    }

    #[test]
    fn text_lists_findings_in_german() {
        let findings = vec![
            finding(
                Severity::Error,
                "no-console",
                "src/users.ts",
                13,
                "console.log(user) gefunden.",
                Some("Aufruf entfernen."),
                Source::Static,
            ),
            finding(
                Severity::Warning,
                "any-cast",
                "src/users.ts",
                14,
                "Unsicherer Cast auf any.",
                None,
                Source::Llm,
            ),
        ];
        let rendered = render(&findings, Format::Text).unwrap();
        let expected = [
            "Ordnung-Bericht: 2 Beanstandungen (1 Fehler, 1 Warnung, 0 Hinweise)",
            "",
            "Fehler in src/users.ts:13 [no-console]",
            "  console.log(user) gefunden.",
            "  Vorschlag:",
            "    Aufruf entfernen.",
            "  Quelle: statisch",
            "",
            "Warnung in src/users.ts:14 [any-cast]",
            "  Unsicherer Cast auf any.",
            "  Quelle: LLM",
        ]
        .join("\n");
        assert_eq!(rendered, expected);
        assert!(!rendered.ends_with('\n'));
    }

    #[test]
    fn json_returns_serialized_findings_array() {
        let findings = vec![
            finding(
                Severity::Error,
                "no-console",
                "src/users.ts",
                13,
                "console.log(user)",
                Some("Entfernen."),
                Source::Static,
            ),
            finding(
                Severity::Info,
                "hint",
                "src/lib.rs",
                2,
                "Hinweis",
                None,
                Source::Llm,
            ),
        ];
        let rendered = render(&findings, Format::Json).unwrap();
        assert!(!rendered.ends_with('\n'));
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed, serde_json::to_value(&findings).unwrap());
        assert_eq!(parsed.as_array().unwrap().len(), 2);
        assert_eq!(parsed[0]["severity"], json!("error"));
        assert_eq!(parsed[0]["source"], json!("static"));
        assert_eq!(parsed[1]["suggestion"], Value::Null);
    }

    #[test]
    fn json_and_gitlab_render_empty_arrays() {
        assert_eq!(render(&[], Format::Json).unwrap(), "[]");
        assert_eq!(render(&[], Format::Gitlab).unwrap(), "[]");
        assert_eq!(render(&[], Format::Github).unwrap(), "");
    }

    #[test]
    fn github_maps_severities_and_includes_suggestion() {
        let findings = vec![
            finding(
                Severity::Error,
                "no-console",
                "src/users.ts",
                13,
                "console.log(user)",
                Some("Entfernen."),
                Source::Static,
            ),
            finding(
                Severity::Warning,
                "sql-injection",
                "app/Order.php",
                41,
                "Unsicheres SQL.",
                None,
                Source::Llm,
            ),
            finding(
                Severity::Info,
                "style",
                "web/cart.js",
                21,
                "Stilhinweis.",
                None,
                Source::Static,
            ),
        ];
        let rendered = render(&findings, Format::Github).unwrap();
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "::error file=src/users.ts,line=13,title=no-console::console.log(user)%0AVorschlag: Entfernen."
        );
        assert_eq!(
            lines[1],
            "::warning file=app/Order.php,line=41,title=sql-injection::Unsicheres SQL."
        );
        assert_eq!(
            lines[2],
            "::notice file=web/cart.js,line=21,title=style::Stilhinweis."
        );
        assert!(!rendered.ends_with('\n'));
    }

    #[test]
    fn github_escapes_properties_and_messages_against_injection() {
        let nasty = finding(
            Severity::Error,
            "regel: mit,komma%\nneu",
            "src/a:b,c%d\ne.ts",
            7,
            "100% sicher\n::error file=evil,line=1::pwn\r",
            Some("Zeile 1\nZeile 2"),
            Source::Static,
        );
        let rendered = render(&[nasty], Format::Github).unwrap();

        // Every annotation stays on a single physical line.
        assert_eq!(rendered.lines().count(), 1);
        assert!(!rendered.contains('\r'));
        assert!(rendered.starts_with(
            "::error file=src/a%3Ab%2Cc%25d%0Ae.ts,line=7,title=regel%3A mit%2Ckomma%25%0Aneu::"
        ));
        assert!(rendered.contains(
            "100%25 sicher%0A::error file=evil,line=1::pwn%0D%0AVorschlag: Zeile 1%0AZeile 2"
        ));
        assert!(!rendered.ends_with('\n'));
        // The injected payload is never at the start of a line.
        assert!(
            !rendered
                .lines()
                .any(|line| line.starts_with("::error file=evil"))
        );
    }

    #[test]
    fn gitlab_uses_code_quality_schema() {
        let findings = vec![
            finding(
                Severity::Error,
                "no-console",
                "src/users.ts",
                13,
                "console.log(user)",
                Some("Entfernen."),
                Source::Static,
            ),
            finding(
                Severity::Warning,
                "any-cast",
                "src/users.ts",
                14,
                "Unsicherer Cast.",
                None,
                Source::Llm,
            ),
            finding(
                Severity::Info,
                "style",
                "web/cart.js",
                21,
                "Stilhinweis.",
                None,
                Source::Static,
            ),
        ];
        let report = gitlab_report(&findings);
        assert_eq!(report.len(), 3);

        let first = &report[0];
        assert_eq!(
            first["description"],
            json!("console.log(user) Vorschlag: Entfernen.")
        );
        assert_eq!(first["check_name"], json!("no-console"));
        assert_eq!(first["severity"], json!("major"));
        assert_eq!(first["location"]["path"], json!("src/users.ts"));
        assert_eq!(first["location"]["lines"]["begin"], json!(13));
        assert_eq!(first["location"]["lines"]["end"], json!(13));
        let fingerprint = first["fingerprint"].as_str().unwrap();
        assert_eq!(fingerprint.len(), 64);
        assert!(
            fingerprint
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );

        assert_eq!(report[1]["severity"], json!("minor"));
        assert_eq!(report[1]["description"], json!("Unsicherer Cast."));
        assert_eq!(report[2]["severity"], json!("info"));
        assert_eq!(report[2]["check_name"], json!("style"));
        assert_eq!(report[2]["description"], json!("Stilhinweis."));
    }

    #[test]
    fn gitlab_fingerprint_is_stable_and_location_sensitive() {
        let original = finding(
            Severity::Error,
            "no-console",
            "src/users.ts",
            13,
            "console.log(user)",
            Some("Entfernen."),
            Source::Static,
        );
        let rewording = finding(
            Severity::Error,
            "no-console",
            "src/users.ts",
            13,
            "Andere Formulierung.",
            Some("Anderer Vorschlag."),
            Source::Llm,
        );
        let moved = finding(
            Severity::Error,
            "no-console",
            "src/users.ts",
            14,
            "console.log(user)",
            Some("Entfernen."),
            Source::Static,
        );
        let other_rule = finding(
            Severity::Error,
            "debugger",
            "src/users.ts",
            13,
            "console.log(user)",
            Some("Entfernen."),
            Source::Static,
        );
        let other_path = finding(
            Severity::Error,
            "no-console",
            "web/cart.js",
            13,
            "console.log(user)",
            Some("Entfernen."),
            Source::Static,
        );

        let fingerprint = |items: &[Finding]| {
            gitlab_report(items)[0]["fingerprint"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let base = fingerprint(std::slice::from_ref(&original));
        assert_eq!(base, fingerprint(std::slice::from_ref(&original)));
        assert_eq!(base, fingerprint(std::slice::from_ref(&rewording)));
        assert_ne!(base, fingerprint(std::slice::from_ref(&moved)));
        assert_ne!(base, fingerprint(std::slice::from_ref(&other_rule)));
        assert_ne!(base, fingerprint(std::slice::from_ref(&other_path)));
    }

    #[test]
    fn text_shows_ai_verification_status_distinctly() {
        let mut confirmed = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Unsicherer Cast.",
            None,
            Source::Llm,
        );
        confirmed.verification = Some(AiVerification::Confirmed);
        let mut unverified = confirmed.clone();
        unverified.verification = Some(AiVerification::Unverified);
        let mut legacy = confirmed.clone();
        legacy.verification = None;

        let confirmed_text = render(&[confirmed], Format::Text).unwrap();
        assert!(confirmed_text.contains("  Quelle: LLM · KI-Gegenprüfung bestätigt"));
        assert!(!confirmed_text.contains("ohne Gegenprüfung"));
        assert!(!confirmed_text.contains("Testnachweis"));

        let unverified_text = render(&[unverified], Format::Text).unwrap();
        assert!(unverified_text.contains("  Quelle: LLM · KI ohne Gegenprüfung"));
        assert!(!unverified_text.contains("KI-Gegenprüfung bestätigt"));
        assert!(!unverified_text.contains("Testnachweis"));

        let legacy_text = render(&[legacy], Format::Text).unwrap();
        assert!(legacy_text.ends_with("  Quelle: LLM"));
        assert!(!legacy_text.contains("Gegenprüfung"));
    }

    #[test]
    fn github_marks_ai_verification_without_changing_legacy_output() {
        let mut confirmed = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Unsicherer Cast.",
            Some("Typ angeben."),
            Source::Llm,
        );
        confirmed.verification = Some(AiVerification::Confirmed);
        let mut unverified = confirmed.clone();
        unverified.verification = Some(AiVerification::Unverified);
        let mut legacy = confirmed.clone();
        legacy.verification = None;

        let confirmed_line = render(&[confirmed], Format::Github).unwrap();
        assert_eq!(
            confirmed_line,
            "::warning file=src/users.ts,line=14,title=any-cast::Unsicherer Cast.%0AVorschlag: Typ angeben.%0AKI-Gegenprüfung bestätigt"
        );
        assert_eq!(confirmed_line.lines().count(), 1);

        let unverified_line = render(&[unverified], Format::Github).unwrap();
        assert_eq!(
            unverified_line,
            "::warning file=src/users.ts,line=14,title=any-cast::Unsicherer Cast.%0AVorschlag: Typ angeben.%0AKI ohne Gegenprüfung"
        );
        assert!(!unverified_line.contains("Testnachweis"));

        let legacy_line = render(&[legacy], Format::Github).unwrap();
        assert_eq!(
            legacy_line,
            "::warning file=src/users.ts,line=14,title=any-cast::Unsicherer Cast.%0AVorschlag: Typ angeben."
        );
    }

    #[test]
    fn gitlab_marks_ai_verification_and_separates_new_identity() {
        let mut confirmed = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Unsicherer Cast.",
            None,
            Source::Llm,
        );
        confirmed.verification = Some(AiVerification::Confirmed);
        let mut unverified = confirmed.clone();
        unverified.verification = Some(AiVerification::Unverified);
        let mut legacy = confirmed.clone();
        legacy.verification = None;

        let confirmed_report = gitlab_report(&[confirmed]);
        assert_eq!(
            confirmed_report[0]["description"],
            json!("Unsicherer Cast. KI-Gegenprüfung bestätigt")
        );
        let unverified_report = gitlab_report(&[unverified]);
        assert_eq!(
            unverified_report[0]["description"],
            json!("Unsicherer Cast. KI ohne Gegenprüfung")
        );
        assert!(
            !unverified_report[0]["description"]
                .as_str()
                .unwrap()
                .contains("Testnachweis")
        );
        let legacy_report = gitlab_report(&[legacy]);
        assert_eq!(legacy_report[0]["description"], json!("Unsicherer Cast."));
        // Gegenpruefungsstatus aendert die neue Identitaet nicht; alte Befunde
        // ohne Status behalten ihre bisherige Identitaet.
        assert_eq!(
            confirmed_report[0]["fingerprint"],
            unverified_report[0]["fingerprint"]
        );
        assert_ne!(
            confirmed_report[0]["fingerprint"],
            legacy_report[0]["fingerprint"]
        );
    }

    #[test]
    fn json_serializes_verification_lowercase_and_omits_none() {
        let mut confirmed = finding(
            Severity::Info,
            "hint",
            "src/lib.rs",
            2,
            "Hinweis",
            None,
            Source::Llm,
        );
        confirmed.verification = Some(AiVerification::Confirmed);
        let mut unverified = confirmed.clone();
        unverified.verification = Some(AiVerification::Unverified);
        let legacy = finding(
            Severity::Info,
            "hint",
            "src/lib.rs",
            2,
            "Hinweis",
            None,
            Source::Llm,
        );

        let parsed: Value =
            serde_json::from_str(&render(&[confirmed, unverified, legacy], Format::Json).unwrap())
                .unwrap();
        assert_eq!(parsed[0]["verification"], json!("confirmed"));
        assert_eq!(parsed[1]["verification"], json!("unverified"));
        assert!(parsed[2].get("verification").is_none());

        let old: Finding = serde_json::from_value(json!({
            "path": "src/users.ts",
            "line": 14,
            "severity": "warning",
            "rule": "any-cast",
            "message": "Unsicherer Cast.",
            "suggestion": null,
            "source": "llm"
        }))
        .unwrap();
        assert!(old.verification.is_none());
    }

    #[test]
    fn gitlab_collision_fingerprints_are_disambiguated_and_stable() {
        let first = finding(
            Severity::Error,
            "sql-injection",
            "app/Order.php",
            41,
            "Unsicheres SQL in Abfrage A.",
            None,
            Source::Llm,
        );
        let second = finding(
            Severity::Error,
            "sql-injection",
            "app/Order.php",
            41,
            "Unsicheres SQL in Abfrage B.",
            Some("Parametrisieren."),
            Source::Llm,
        );
        let third = finding(
            Severity::Warning,
            "sql-injection",
            "app/Order.php",
            41,
            "Unsicheres SQL in Abfrage C.",
            None,
            Source::Static,
        );
        let unique = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Unsicherer Cast.",
            None,
            Source::Llm,
        );

        let fingerprint = |items: &[Finding], index: usize| {
            gitlab_report(items)[index]["fingerprint"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let is_hex_sha256 = |value: &str| {
            value.len() == 64
                && value
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        };

        let baseline_first = fingerprint(std::slice::from_ref(&first), 0);
        let baseline_unique = fingerprint(std::slice::from_ref(&unique), 0);
        let items = vec![first.clone(), second.clone(), third.clone(), unique.clone()];
        let report = gitlab_report(&items);
        assert_eq!(report.len(), 4);
        let hashes: Vec<&str> = report
            .iter()
            .map(|item| item["fingerprint"].as_str().unwrap())
            .collect();
        assert!(hashes.iter().all(|hash| is_hex_sha256(hash)));
        assert_eq!(hashes[0], baseline_first);
        assert_eq!(hashes[3], baseline_unique);
        assert_ne!(hashes[1], hashes[0]);
        assert_ne!(hashes[2], hashes[0]);
        assert_ne!(hashes[2], hashes[1]);
        assert_eq!(hashes.len(), 4);
        let distinct: std::collections::HashSet<&str> = hashes.iter().copied().collect();
        assert_eq!(distinct.len(), 4);

        // Wiederholte Berichte und umformulierte Folgefunde behalten ihre IDs.
        let repeated = gitlab_report(&items);
        assert_eq!(repeated, report);
        let mut reworded = items.clone();
        reworded[1].message = "Andere Formulierung derselben Ursache.".into();
        assert_eq!(fingerprint(&reworded, 1), hashes[1]);
    }

    #[test]
    fn gitlab_new_ai_fingerprints_use_message_and_survive_reorder_and_removal() {
        let ai = |message: &str, suggestion: Option<&str>, verification: AiVerification| {
            let mut item = finding(
                Severity::Error,
                "sql-injection",
                "app/Order.php",
                41,
                message,
                suggestion,
                Source::Llm,
            );
            item.verification = Some(verification);
            item
        };
        let first = ai(
            "Unsicheres SQL in Abfrage A.",
            None,
            AiVerification::Confirmed,
        );
        let second = ai(
            "Unsicheres SQL in Abfrage B.",
            Some("Parametrisieren."),
            AiVerification::Unverified,
        );
        let third = ai(
            "Unsicheres SQL in Abfrage C.",
            None,
            AiVerification::Confirmed,
        );

        let fingerprint_of = |items: &[Finding], message: &str| -> String {
            let report = gitlab_report(items);
            let description_prefix = message.to_string();
            report
                .into_iter()
                .find(|item| {
                    item["description"]
                        .as_str()
                        .unwrap()
                        .starts_with(&description_prefix)
                })
                .unwrap()["fingerprint"]
                .as_str()
                .unwrap()
                .to_string()
        };

        // Jeder Befund hat auch allein dieselbe Identität wie in der Gruppe.
        let first_hash = fingerprint_of(std::slice::from_ref(&first), first.message.as_str());
        let second_hash = fingerprint_of(std::slice::from_ref(&second), second.message.as_str());
        let third_hash = fingerprint_of(std::slice::from_ref(&third), third.message.as_str());
        assert_ne!(first_hash, second_hash);
        assert_ne!(first_hash, third_hash);
        assert_ne!(second_hash, third_hash);

        let together = vec![first.clone(), second.clone(), third.clone()];
        assert_eq!(
            fingerprint_of(&together, first.message.as_str()),
            first_hash
        );
        assert_eq!(
            fingerprint_of(&together, second.message.as_str()),
            second_hash
        );
        assert_eq!(
            fingerprint_of(&together, third.message.as_str()),
            third_hash
        );

        // Umordnung ändert keine Identität.
        let mut annotated = first.clone();
        annotated.test_notes_start = Some(annotated.message.len());
        annotated
            .message
            .push_str(" Hinweis: Regression im zugeordneten Test.");
        assert_eq!(gitlab_fingerprint(&first), gitlab_fingerprint(&annotated));
        let reordered = vec![third.clone(), first.clone(), second.clone()];
        assert_eq!(
            fingerprint_of(&reordered, first.message.as_str()),
            first_hash
        );
        assert_eq!(
            fingerprint_of(&reordered, second.message.as_str()),
            second_hash
        );
        assert_eq!(
            fingerprint_of(&reordered, third.message.as_str()),
            third_hash
        );

        // Verschwindet der erste, erbt der zweite nicht dessen Identität.
        let without_first = vec![second.clone(), third.clone()];
        assert_eq!(
            fingerprint_of(&without_first, second.message.as_str()),
            second_hash
        );
        assert_eq!(
            fingerprint_of(&without_first, third.message.as_str()),
            third_hash
        );
        assert_eq!(
            fingerprint_of(std::slice::from_ref(&second), second.message.as_str()),
            second_hash
        );

        // Vorschlag und Gegenprüfungsstatus sind keine Identität.
        let other_suggestion = ai(
            second.message.as_str(),
            Some("Ganz anderer Vorschlag."),
            AiVerification::Unverified,
        );
        assert_eq!(
            fingerprint_of(
                std::slice::from_ref(&other_suggestion),
                second.message.as_str()
            ),
            second_hash
        );
        let other_status = ai(first.message.as_str(), None, AiVerification::Unverified);
        assert_eq!(
            fingerprint_of(std::slice::from_ref(&other_status), first.message.as_str()),
            first_hash
        );

        // Normalisierte Schreibweise (Leerraum/Groß-Klein) bleibt dieselbe Identität.
        let reformatted = ai(
            "  unsicheres\tSQL in   Abfrage A. \n",
            None,
            AiVerification::Confirmed,
        );
        assert_eq!(
            fingerprint_of(
                std::slice::from_ref(&reformatted),
                reformatted.message.as_str()
            ),
            first_hash
        );

        // Bewusster Tradeoff: Umformulierung ergibt eine neue Identität.
        let reworded = ai(
            "SQL-Abfrage A ist angreifbar.",
            None,
            AiVerification::Confirmed,
        );
        assert_ne!(
            fingerprint_of(std::slice::from_ref(&reworded), reworded.message.as_str()),
            first_hash
        );
    }

    #[test]
    fn gitlab_legacy_fingerprints_ignore_message_and_status() {
        let legacy_hash = |item: &Finding| {
            let mut hasher = Sha256::new();
            hasher.update(item.rule.as_bytes());
            hasher.update([0]);
            hasher.update(item.path.as_bytes());
            hasher.update([0]);
            hasher.update(item.line.to_be_bytes());
            hex_encode(&hasher.finalize())
        };
        let fingerprint = |item: &Finding| {
            gitlab_report(std::slice::from_ref(item))[0]["fingerprint"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let mut llm_none = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Unsicherer Cast.",
            None,
            Source::Llm,
        );
        assert!(llm_none.verification.is_none());

        let mut static_some = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Statische Meldung.",
            None,
            Source::Static,
        );
        static_some.verification = Some(AiVerification::Confirmed);

        let mut repro_some = finding(
            Severity::Warning,
            "any-cast",
            "src/users.ts",
            14,
            "Reproduktionsmeldung.",
            None,
            Source::Repro,
        );
        repro_some.verification = Some(AiVerification::Unverified);

        assert_eq!(fingerprint(&llm_none), legacy_hash(&llm_none));
        assert_eq!(fingerprint(&static_some), legacy_hash(&static_some));
        assert_eq!(fingerprint(&repro_some), legacy_hash(&repro_some));

        llm_none.message = "Umformulierte alte Meldung.".into();
        assert_eq!(fingerprint(&llm_none), legacy_hash(&llm_none));
    }

    #[test]
    fn html_is_rejected_by_render() {
        let error = render(&[], Format::Html).unwrap_err();
        assert!(error.to_string().contains("HTML"));
    }
}
