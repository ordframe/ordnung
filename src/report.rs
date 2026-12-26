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
        out.push_str(&format!("  Quelle: {}\n", source_label(&finding.source)));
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
        let message = match finding
            .suggestion
            .as_deref()
            .filter(|suggestion| !suggestion.trim().is_empty())
        {
            Some(suggestion) => format!("{}\nVorschlag: {}", finding.message, suggestion.trim()),
            None => finding.message.clone(),
        };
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
    findings
        .iter()
        .filter(|finding| {
            finding.line != 0
                && !(matches!(finding.source, Source::Repro) && finding.severity == Severity::Info)
        })
        .map(|finding| GitlabFinding {
            description: match finding
                .suggestion
                .as_deref()
                .filter(|suggestion| !suggestion.trim().is_empty())
            {
                Some(suggestion) => {
                    format!("{} Vorschlag: {}", finding.message, suggestion.trim())
                }
                None => finding.message.clone(),
            },
            check_name: &finding.rule,
            fingerprint: gitlab_fingerprint(finding),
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
        })
        .collect()
}

/// Stable SHA-256 fingerprint over the rule, path and line.
///
/// The wording of the message or suggestion does not affect the fingerprint,
/// so a rephrased LLM finding at the same location stays the same GitLab issue.
fn gitlab_fingerprint(finding: &Finding) -> String {
    let mut hasher = Sha256::new();
    hasher.update(finding.rule.as_bytes());
    hasher.update([0]);
    hasher.update(finding.path.as_bytes());
    hasher.update([0]);
    hasher.update(finding.line.to_be_bytes());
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
    fn html_is_rejected_by_render() {
        let error = render(&[], Format::Html).unwrap_err();
        assert!(error.to_string().contains("HTML"));
    }
}
