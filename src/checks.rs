mod js_syntax;

use crate::model::*;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

const JS: u8 = 1 << 0;
const TS: u8 = 1 << 1;
const PHP: u8 = 1 << 2;
const RUST: u8 = 1 << 3;
const JS_TS: u8 = JS | TS;

/// All rule IDs known to the static checker, in reporting order.
pub const RULES: &[&str] = &[
    "js.no-debugger",
    "js.no-console",
    "js.no-var",
    "js.no-eval",
    "js.no-loose-equality",
    "ts.no-explicit-any",
    "ts.no-ts-ignore",
    "php.no-debug",
    "php.no-eval",
    "php.no-loose-equality",
    "php.no-error-suppression",
    "php.no-create-function",
    "rust.no-unwrap",
    "rust.no-dbg",
    "rust.no-todo",
    "rust.no-unsafe",
    "rust.no-panic",
];

static PHP_DEBUG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^>:\w$])(?:var_dump|var_export|print_r|debug_zval_dump|debug_print_backtrace|xdebug_break|xdebug_info|dd|dump)\s*\(").unwrap()
});
static PHP_EVAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^>:\w$])eval\s*\(").unwrap());
static PHP_CREATE_FUNCTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^>:\w$])create_function\s*\(").unwrap());
static PHP_ERROR_SUPPRESSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w$])@\s*[A-Za-z_$\\(]").unwrap());
static RUST_UNWRAP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.\s*unwrap\s*\(\s*\)").unwrap());
static RUST_DBG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bdbg!\s*[\(\[\{]").unwrap());
static RUST_TODO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:TODO|FIXME|HACK|XXX)\b").unwrap());
static RUST_UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bunsafe\b").unwrap());
static RUST_PANIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:panic|todo|unimplemented|unreachable)!\s*[\(\[\{]").unwrap()
});
static LOOSE_EQUALITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"===|!==|<=>|==|!=|<>").unwrap());
static HUNK_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").unwrap());

#[derive(Clone, Copy)]
enum Check {
    /// Matching happens against code with strings and comments blanked out.
    Code(&'static LazyLock<Regex>),
    /// Matching happens against comments only (directives and markers).
    Comment(&'static LazyLock<Regex>),
    /// Loose equality operators, with language-specific operator sets.
    LooseEquality,
    /// A rule evaluated by the syntax-aware JS/TS analyzer.
    Js(u8),
}

struct RuleSpec {
    id: &'static str,
    langs: u8,
    default: Severity,
    check: Check,
    message: &'static str,
    suggestion: &'static str,
}

static SPECS: &[RuleSpec] = &[
    RuleSpec {
        id: "js.no-debugger",
        langs: JS_TS,
        default: Severity::Error,
        check: Check::Js(js_syntax::RULE_DEBUGGER),
        message: "Eine `debugger`-Anweisung bleibt im Code und kann die Ausführung im Browser oder in Node anhalten.",
        suggestion: "Entferne `debugger` vor dem Commit; nutze bei Bedarf einen bedingten Breakpoint in der Entwicklerkonsole oder der IDE.",
    },
    RuleSpec {
        id: "js.no-console",
        langs: JS_TS,
        default: Severity::Warning,
        check: Check::Js(js_syntax::RULE_CONSOLE),
        message: "Ein `console`-Aufruf ist eine Debug-Ausgabe, die in die Produktion gelangen kann.",
        suggestion: "Entferne den `console`-Aufruf oder verwende den Logger des Projekts mit passendem Log-Level.",
    },
    RuleSpec {
        id: "js.no-var",
        langs: JS_TS,
        default: Severity::Warning,
        check: Check::Js(js_syntax::RULE_VAR),
        message: "`var` ist funktions- statt blockgebunden; Hoisting und mehrfache Deklarationen führen leicht zu Fehlern.",
        suggestion: "Ersetze `var` durch `let` oder – wenn der Wert nicht neu zugewiesen wird – durch `const`.",
    },
    RuleSpec {
        id: "js.no-eval",
        langs: JS_TS,
        default: Severity::Error,
        check: Check::Js(js_syntax::RULE_EVAL),
        message: "`eval` bzw. `new Function` führt dynamischen Code aus und gefährdet Sicherheit und Vorhersagbarkeit.",
        suggestion: "Entferne die dynamische Ausführung und nutze explizite Funktionen, `JSON.parse` oder eine feste Zuordnung erlaubter Handler.",
    },
    RuleSpec {
        id: "js.no-loose-equality",
        langs: JS_TS,
        default: Severity::Warning,
        check: Check::Js(js_syntax::RULE_LOOSE_EQUALITY),
        message: "Der lockere Vergleich `==`/`!=` wandelt Typen implizit um und kann zu überraschenden Ergebnissen führen (z. B. `'' == 0`).",
        suggestion: "Verwende den strikten Vergleich `===` bzw. `!==` und für `NaN`-Sonderfälle `Object.is`.",
    },
    RuleSpec {
        id: "ts.no-explicit-any",
        langs: TS,
        default: Severity::Warning,
        check: Check::Js(js_syntax::RULE_TS_ANY),
        message: "Explizites `any` schaltet die Typprüfung ab und verdeckt Fehler zur Kompilierzeit.",
        suggestion: "Verwende einen konkreten Typ, ein Interface, ein Generikum oder `unknown` mit anschließender Typprüfung.",
    },
    RuleSpec {
        id: "ts.no-ts-ignore",
        langs: TS,
        default: Severity::Warning,
        check: Check::Js(js_syntax::RULE_TS_IGNORE),
        message: "`@ts-ignore`/`@ts-nocheck` unterdrückt TypeScript-Fehler, statt die Ursache zu beheben.",
        suggestion: "Behebe den Typfehler; falls er unvermeidbar ist, nutze `@ts-expect-error` mit einer kurzen Begründung, damit die Stelle geprüft bleibt.",
    },
    RuleSpec {
        id: "php.no-debug",
        langs: PHP,
        default: Severity::Warning,
        check: Check::Code(&PHP_DEBUG),
        message: "Ein Debug-Aufruf wie `var_dump`, `print_r` oder `dd` gibt interne Daten direkt aus.",
        suggestion: "Entferne die Debug-Ausgabe oder schreibe sie über einen konfigurierten Logger in eine Logdatei, die nicht im Browser erscheint.",
    },
    RuleSpec {
        id: "php.no-eval",
        langs: PHP,
        default: Severity::Error,
        check: Check::Code(&PHP_EVAL),
        message: "`eval()` führt dynamischen PHP-Code aus und ist ein Sicherheits- und Wartungsrisiko.",
        suggestion: "Ersetze `eval()` durch explizite Logik, zum Beispiel eine Zuordnung erlaubter Callbacks, eine Closure oder `match`.",
    },
    RuleSpec {
        id: "php.no-loose-equality",
        langs: PHP,
        default: Severity::Warning,
        check: Check::LooseEquality,
        message: "Der lockere Vergleich `==`/`!=`/`<>` wandelt Typen implizit um und führt in PHP leicht zu falschen Vergleichen.",
        suggestion: "Verwende `===` bzw. `!==`; wenn eine Umwandlung gewünscht ist, konvertiere die Werte vorher explizit mit `(int)` oder `intval()`.",
    },
    RuleSpec {
        id: "php.no-error-suppression",
        langs: PHP,
        default: Severity::Warning,
        check: Check::Code(&PHP_ERROR_SUPPRESSION),
        message: "Der `@`-Operator unterdrückt Fehler stillschweigend und verschleiert die eigentliche Ursache.",
        suggestion: "Entferne `@` und behandle Fehler explizit mit `try`/`catch`, Rückgabewertprüfungen oder `null`-sicheren Abfragen.",
    },
    RuleSpec {
        id: "php.no-create-function",
        langs: PHP,
        default: Severity::Warning,
        check: Check::Code(&PHP_CREATE_FUNCTION),
        message: "`create_function()` ist veraltet und seit PHP 8 entfernt; der Aufruf führt dort zu einem fatalen Fehler.",
        suggestion: "Ersetze `create_function()` durch eine anonyme Funktion (`function (...) use (...) { ... }`) oder eine benannte Funktion.",
    },
    RuleSpec {
        id: "rust.no-unwrap",
        langs: RUST,
        default: Severity::Warning,
        check: Check::Code(&RUST_UNWRAP),
        message: "`unwrap()` löst bei `None` oder `Err` eine Panik aus und beendet das Programm.",
        suggestion: "Gib den Fehler mit `?` weiter oder behandle den Fall explizit mit `unwrap_or`, `unwrap_or_else`, `match` bzw. `if let`.",
    },
    RuleSpec {
        id: "rust.no-dbg",
        langs: RUST,
        default: Severity::Warning,
        check: Check::Code(&RUST_DBG),
        message: "Das `dbg!`-Makro hinterlässt Debug-Ausgaben auf `stderr` und wird leicht versehentlich ausgeliefert.",
        suggestion: "Entferne `dbg!` oder ersetze es durch `tracing`/`log` mit passendem Log-Level.",
    },
    RuleSpec {
        id: "rust.no-todo",
        langs: RUST,
        default: Severity::Warning,
        check: Check::Comment(&RUST_TODO),
        message: "Ein Kommentar markiert unvollständige oder fehlerhafte Arbeit mit `TODO`, `FIXME`, `HACK` oder `XXX`.",
        suggestion: "Erledige die offene Arbeit oder lege ein Ticket mit Kontext an und entferne den Platzhalter aus dem Code.",
    },
    RuleSpec {
        id: "rust.no-unsafe",
        langs: RUST,
        default: Severity::Warning,
        check: Check::Code(&RUST_UNSAFE),
        message: "`unsafe` hebt die Speichersicherheitsgarantien von Rust auf und verlagert die Korrektheit in manuelle Prüfungen.",
        suggestion: "Vermeide `unsafe`; falls es unvermeidbar ist, kapsle den Block klein ein, dokumentiere die Invarianten mit `// SAFETY:` und teste ihn gründlich.",
    },
    RuleSpec {
        id: "rust.no-panic",
        langs: RUST,
        default: Severity::Warning,
        check: Check::Code(&RUST_PANIC),
        message: "`panic!`, `todo!`, `unimplemented!` oder `unreachable!` beendet das Programm zur Laufzeit.",
        suggestion: "Gib bei erwartbaren Fehlern `Result` mit `?` zurück und implementiere alle Fälle; nutze Panics nur für echte Programmierfehler.",
    },
];

fn language_bit(language: Language) -> u8 {
    match language {
        Language::JavaScript => JS,
        Language::TypeScript => TS,
        Language::Php => PHP,
        Language::Rust => RUST,
        Language::Unknown => 0,
    }
}

fn resolve_severity(spec: &RuleSpec, standards: &Standards) -> Option<Severity> {
    let Some(raw) = standards.rules.get(spec.id) else {
        return Some(spec.default);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => None,
        "info" => Some(Severity::Info),
        "warning" => Some(Severity::Warning),
        "error" => Some(Severity::Error),
        // Unknown values must not silently disable a rule.
        _ => Some(spec.default),
    }
}

fn loose_equality_hit(code: &str, language: Language) -> bool {
    LOOSE_EQUALITY.find_iter(code).any(|m| match m.as_str() {
        "==" | "!=" => matches!(
            language,
            Language::JavaScript | Language::TypeScript | Language::Php
        ),
        "<>" => matches!(language, Language::Php),
        _ => false,
    })
}

/// Replays the new side of every hunk in `file.patch` to capture the lexer
/// state (open block comment, template/raw string, heredoc, PHP mode) just
/// before each added line. This lets added lines inherit comments or strings
/// that were opened by unchanged context lines earlier in the hunk.
fn hunk_entry_states(file: &FileDiff) -> HashMap<u32, ScanState> {
    let mut states = HashMap::new();
    if file.patch.is_empty() {
        return states;
    }
    let mut state = ScanState::new();
    let mut in_hunk = false;
    let mut new_line: u32 = 0;

    for raw in file.patch.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(captures) = HUNK_HEADER.captures(line) {
            new_line = captures[1].parse().unwrap_or(1);
            state.reset();
            in_hunk = true;
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.is_empty() {
            // Tolerate tooling that stripped the single space of a blank context line.
            state.last_line = Some(new_line);
            new_line = new_line.saturating_add(1);
            continue;
        }
        let content = &line[1..];
        match line.as_bytes()[0] {
            b'+' => {
                states.insert(new_line, state.clone());
                state.last_line = Some(new_line);
                let _ = mask_line(file.language, content, &mut state);
                new_line = new_line.saturating_add(1);
            }
            b' ' => {
                state.last_line = Some(new_line);
                let _ = mask_line(file.language, content, &mut state);
                new_line = new_line.saturating_add(1);
            }
            // Removed lines and "\ No newline at end of file" consume no new-side line.
            b'-' | b'\\' => {}
            _ => {}
        }
    }
    states
}

fn make_finding(file: &FileDiff, line: u32, spec: &RuleSpec, severity: Severity) -> Finding {
    Finding {
        path: file.path.clone(),
        line,
        severity,
        rule: spec.id.to_string(),
        message: spec.message.to_string(),
        suggestion: Some(spec.suggestion.to_string()),
        source: Source::Static,
        verification: None,
        test_notes_start: None,
    }
}

/// Run all static checks against the added lines of `files`.
///
/// `standards.rules` may map any rule ID to `off`, `info`, `warning` or
/// `error` to override its default severity. This variant has no access to the
/// full target files and uses the best local heuristics for incomplete hunks.
pub fn run(files: &[FileDiff], standards: &Standards) -> Vec<Finding> {
    run_with_source(files, standards, |_| None)
}

/// Like [`run`], but `load` may return the complete target-state source for a
/// file path. The source is loaded lazily and only used locally for JS/TS
/// hunks whose template context is uncertain. Before use, its lines are
/// validated against the hunk and only added lines can produce findings.
pub fn run_with_source(
    files: &[FileDiff],
    standards: &Standards,
    load: impl Fn(&str) -> Option<String>,
) -> Vec<Finding> {
    run_impl(files, standards, &load)
}

fn run_impl<F: Fn(&str) -> Option<String>>(
    files: &[FileDiff],
    standards: &Standards,
    load: &F,
) -> Vec<Finding> {
    let active: Vec<Option<Severity>> = SPECS
        .iter()
        .map(|spec| resolve_severity(spec, standards))
        .collect();
    let mut findings = Vec::new();

    for file in files {
        let lang_bit = language_bit(file.language);
        if lang_bit == 0 {
            continue;
        }
        let any_active = SPECS
            .iter()
            .zip(&active)
            .any(|(spec, severity)| severity.is_some() && spec.langs & lang_bit != 0);
        if !any_active {
            continue;
        }

        let mut per_file: Vec<(u32, usize, Finding)> = Vec::new();

        if matches!(file.language, Language::JavaScript | Language::TypeScript) {
            let hits = js_syntax::analyze_with_loader(file, load);
            for line in &file.added {
                let Some(&mask) = hits.get(&line.number) else {
                    continue;
                };
                for (index, (spec, severity)) in SPECS.iter().zip(&active).enumerate() {
                    let Some(severity) = *severity else {
                        continue;
                    };
                    if spec.langs & lang_bit == 0 {
                        continue;
                    }
                    let Check::Js(bit) = spec.check else {
                        continue;
                    };
                    if mask & bit != 0 {
                        per_file.push((
                            line.number,
                            index,
                            make_finding(file, line.number, spec, severity),
                        ));
                    }
                }
            }
            per_file.sort_by_key(|(line, index, _)| (*line, *index));
            findings.extend(per_file.into_iter().map(|(_, _, finding)| finding));
            continue;
        }

        let entry_states = hunk_entry_states(file);
        let mut state = ScanState::new();

        for line in &file.added {
            if let Some(saved) = entry_states.get(&line.number) {
                state = saved.clone();
            } else if state
                .last_line
                .is_some_and(|previous| previous.saturating_add(1) != line.number)
            {
                state.reset();
            }
            state.last_line = Some(line.number);

            let masked = mask_line(file.language, &line.text, &mut state);

            for (index, (spec, severity)) in SPECS.iter().zip(&active).enumerate() {
                let Some(severity) = *severity else {
                    continue;
                };
                if spec.langs & lang_bit == 0 {
                    continue;
                }
                let matched = match spec.check {
                    Check::Code(regex) => regex.is_match(&masked.code),
                    Check::Comment(regex) => regex.is_match(&masked.comments),
                    Check::LooseEquality => loose_equality_hit(&masked.code, file.language),
                    Check::Js(_) => false,
                };
                if matched {
                    per_file.push((
                        line.number,
                        index,
                        make_finding(file, line.number, spec, severity),
                    ));
                }
            }
        }

        per_file.sort_by_key(|(line, index, _)| (*line, *index));
        findings.extend(per_file.into_iter().map(|(_, _, finding)| finding));
    }

    findings
}

struct MaskedLine {
    /// Source with string literals and comments replaced by spaces.
    code: String,
    /// Comment contents only, with everything outside comments blanked out.
    comments: String,
}

#[derive(Clone)]
struct ScanState {
    last_line: Option<u32>,
    block_depth: usize,
    quote: Option<char>,
    rust_raw_hashes: Option<usize>,
    in_php: bool,
    php_heredoc: Option<String>,
}

impl ScanState {
    fn new() -> Self {
        Self {
            last_line: None,
            block_depth: 0,
            quote: None,
            rust_raw_hashes: None,
            in_php: true,
            php_heredoc: None,
        }
    }

    fn reset(&mut self) {
        self.block_depth = 0;
        self.quote = None;
        self.rust_raw_hashes = None;
        self.in_php = true;
        self.php_heredoc = None;
    }
}

fn is_js_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_' || ch == '$'
}

fn is_js_ident_continue(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

fn scan_js_regex(c: &[char], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < c.len() {
        match c[i] {
            '\\' => {
                i += 2;
                continue;
            }
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '/' if !in_class => return Some(i + 1),
            '\n' | '\r' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Length of a Rust character literal starting at `i`, or `None` for lifetimes.
fn rust_char_literal_len(c: &[char], i: usize) -> Option<usize> {
    if c.get(i) != Some(&'\'') {
        return None;
    }
    let next = *c.get(i + 1)?;
    if next == '\\' {
        // Skip the backslash and the escaped character, then look for the
        // closing quote (handles '\n', '\'', '\x7f' and '\u{1F600}').
        let mut j = i + 3;
        let limit = (i + 16).min(c.len());
        while j < limit {
            if c[j] == '\'' {
                return Some(j - i + 1);
            }
            if c[j] == '\n' || c[j] == '\r' {
                return None;
            }
            j += 1;
        }
        None
    } else if c.get(i + 2) == Some(&'\'') {
        Some(3)
    } else {
        None
    }
}

/// Recognises `r"..."`, `r#"..."#`, `br#"..."#` and `cr#"..."#` openers.
fn rust_raw_open(c: &[char], i: usize) -> Option<(usize, usize)> {
    let n = c.len();
    let r_pos = if c[i] == 'r' {
        i
    } else if (c[i] == 'b' || c[i] == 'c') && i + 1 < n && c[i + 1] == 'r' {
        i + 1
    } else {
        return None;
    };
    let mut j = r_pos + 1;
    let mut hashes = 0;
    while j < n && c[j] == '#' {
        hashes += 1;
        j += 1;
    }
    if j < n && c[j] == '"' {
        Some((j - i + 1, hashes))
    } else {
        None
    }
}

/// Parses `<<<LABEL`, `<<<"LABEL"` or `<<<'LABEL'` and returns label and end offset.
fn php_heredoc_open(c: &[char], i: usize) -> Option<(String, usize)> {
    let n = c.len();
    if i + 2 >= n || c[i] != '<' || c[i + 1] != '<' || c[i + 2] != '<' {
        return None;
    }
    let mut j = i + 3;
    while j < n && (c[j] == ' ' || c[j] == '\t') {
        j += 1;
    }
    let quote = match c.get(j) {
        Some('\'') | Some('"') => {
            let q = c[j];
            j += 1;
            Some(q)
        }
        _ => None,
    };
    let start = j;
    match c.get(j) {
        Some(ch) if ch.is_alphabetic() || *ch == '_' => j += 1,
        _ => return None,
    }
    while j < n && (c[j].is_alphanumeric() || c[j] == '_') {
        j += 1;
    }
    let label: String = c[start..j].iter().collect();
    if let Some(q) = quote {
        if c.get(j) != Some(&q) {
            return None;
        }
        j += 1;
    }
    Some((label, j))
}

fn mask_line(lang: Language, text: &str, state: &mut ScanState) -> MaskedLine {
    let c: Vec<char> = text.chars().collect();
    let n = c.len();
    let mut code = String::with_capacity(text.len());
    let mut comments = String::new();
    let mut i = 0;
    let mut regex_ok = true;

    if lang == Language::Php
        && let Some(label) = state.php_heredoc.clone()
    {
        let trimmed: String = c.iter().collect::<String>().trim_start().to_string();
        let closes = trimmed.strip_prefix(&label).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_'))
        });
        for _ in 0..n {
            code.push(' ');
        }
        if closes {
            state.php_heredoc = None;
        }
        return MaskedLine { code, comments };
    }

    while i < n {
        // Block comment continued from a previous line.
        if state.block_depth > 0 {
            if lang == Language::Rust && c[i] == '/' && i + 1 < n && c[i + 1] == '*' {
                state.block_depth += 1;
                code.push(' ');
                code.push(' ');
                comments.push(' ');
                comments.push(' ');
                i += 2;
                continue;
            }
            if c[i] == '*' && i + 1 < n && c[i + 1] == '/' {
                state.block_depth -= 1;
                code.push(' ');
                code.push(' ');
                comments.push(' ');
                comments.push(' ');
                i += 2;
                continue;
            }
            code.push(' ');
            comments.push(c[i]);
            i += 1;
            continue;
        }

        // Continuation of a Rust raw string literal.
        if lang == Language::Rust
            && let Some(hashes) = state.rust_raw_hashes
        {
            let mut closes = c[i] == '"';
            if closes {
                for k in 0..hashes {
                    if i + 1 + k >= n || c[i + 1 + k] != '#' {
                        closes = false;
                        break;
                    }
                }
            }
            if closes {
                for _ in 0..1 + hashes {
                    code.push(' ');
                }
                i += 1 + hashes;
                state.rust_raw_hashes = None;
            } else {
                code.push(' ');
                i += 1;
            }
            continue;
        }

        // Continuation of a quoted string or template literal.
        if let Some(q) = state.quote {
            if c[i] == '\\' && i + 1 < n {
                code.push(' ');
                code.push(' ');
                i += 2;
                continue;
            }
            if c[i] == q {
                code.push(' ');
                i += 1;
                state.quote = None;
                regex_ok = false;
                continue;
            }
            code.push(' ');
            i += 1;
            continue;
        }

        let ch = c[i];
        match lang {
            Language::JavaScript | Language::TypeScript => {
                if ch == '/' && i + 1 < n {
                    match c[i + 1] {
                        '/' => {
                            for &comment_ch in &c[i + 2..] {
                                comments.push(comment_ch);
                            }
                            break;
                        }
                        '*' => {
                            code.push(' ');
                            code.push(' ');
                            state.block_depth = 1;
                            i += 2;
                            continue;
                        }
                        _ if regex_ok => {
                            if let Some(end) = scan_js_regex(&c, i) {
                                for _ in i..end {
                                    code.push(' ');
                                }
                                i = end;
                                while i < n && is_js_ident_continue(c[i]) {
                                    code.push(' ');
                                    i += 1;
                                }
                                regex_ok = false;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    code.push('/');
                    i += 1;
                    regex_ok = true;
                    continue;
                }
                if ch == '"' || ch == '\'' || ch == '`' {
                    code.push(' ');
                    state.quote = Some(ch);
                    i += 1;
                    regex_ok = false;
                    continue;
                }
                if is_js_ident_start(ch) {
                    let start = i;
                    while i < n && is_js_ident_continue(c[i]) {
                        code.push(c[i]);
                        i += 1;
                    }
                    let word: String = c[start..i].iter().collect();
                    regex_ok = matches!(
                        word.as_str(),
                        "return"
                            | "case"
                            | "throw"
                            | "else"
                            | "do"
                            | "typeof"
                            | "instanceof"
                            | "in"
                            | "of"
                            | "new"
                            | "delete"
                            | "void"
                            | "yield"
                            | "await"
                    );
                    continue;
                }
                if ch.is_ascii_digit() {
                    while i < n
                        && (c[i].is_ascii_alphanumeric()
                            || c[i] == '_'
                            || (c[i] == '.' && c.get(i + 1) != Some(&'.')))
                    {
                        code.push(c[i]);
                        i += 1;
                    }
                    regex_ok = false;
                    continue;
                }
                if ch.is_whitespace() {
                    // Whitespace must not change whether a following `/` starts a regex.
                    code.push(ch);
                    i += 1;
                    continue;
                }
                code.push(ch);
                i += 1;
                regex_ok = !matches!(ch, ')' | ']' | '.');
                continue;
            }
            Language::Rust => {
                if ch == '/' && i + 1 < n {
                    match c[i + 1] {
                        '/' => {
                            for &comment_ch in &c[i + 2..] {
                                comments.push(comment_ch);
                            }
                            break;
                        }
                        '*' => {
                            code.push(' ');
                            code.push(' ');
                            state.block_depth = 1;
                            i += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
                if let Some((open_len, hashes)) = rust_raw_open(&c, i) {
                    for _ in 0..open_len {
                        code.push(' ');
                    }
                    state.rust_raw_hashes = Some(hashes);
                    i += open_len;
                    continue;
                }
                if ch == '"' {
                    code.push(' ');
                    state.quote = Some('"');
                    i += 1;
                    continue;
                }
                if ch == '\'' {
                    if let Some(len) = rust_char_literal_len(&c, i) {
                        for _ in 0..len {
                            code.push(' ');
                        }
                        i += len;
                    } else {
                        code.push('\'');
                        i += 1;
                    }
                    continue;
                }
                code.push(ch);
                i += 1;
                continue;
            }
            Language::Php => {
                if !state.in_php {
                    if ch == '<' && i + 1 < n && c[i + 1] == '?' {
                        let xml = i + 5 <= n
                            && c[i + 2..i + 5]
                                .iter()
                                .collect::<String>()
                                .eq_ignore_ascii_case("xml");
                        if !xml {
                            let is_php = i + 5 <= n
                                && c[i + 2..i + 5]
                                    .iter()
                                    .collect::<String>()
                                    .eq_ignore_ascii_case("php");
                            let len = if is_php {
                                5
                            } else if c.get(i + 2) == Some(&'=') {
                                3
                            } else {
                                2
                            };
                            for _ in 0..len {
                                code.push(' ');
                            }
                            i += len;
                            state.in_php = true;
                            continue;
                        }
                    }
                    code.push(' ');
                    i += 1;
                    continue;
                }
                if ch == '?' && i + 1 < n && c[i + 1] == '>' {
                    code.push(' ');
                    code.push(' ');
                    i += 2;
                    state.in_php = false;
                    continue;
                }
                if ch == '/' && i + 1 < n {
                    match c[i + 1] {
                        '/' => {
                            for &comment_ch in &c[i + 2..] {
                                comments.push(comment_ch);
                            }
                            break;
                        }
                        '*' => {
                            code.push(' ');
                            code.push(' ');
                            state.block_depth = 1;
                            i += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
                if ch == '#' && c.get(i + 1) != Some(&'[') {
                    for &comment_ch in &c[i + 1..] {
                        comments.push(comment_ch);
                    }
                    break;
                }
                if ch == '<'
                    && i + 2 < n
                    && c[i + 1] == '<'
                    && c[i + 2] == '<'
                    && let Some((label, _)) = php_heredoc_open(&c, i)
                {
                    for _ in i..n {
                        code.push(' ');
                    }
                    state.php_heredoc = Some(label);
                    break;
                }
                if ch == '\'' || ch == '"' || ch == '`' {
                    code.push(' ');
                    state.quote = Some(ch);
                    i += 1;
                    continue;
                }
                code.push(ch);
                i += 1;
                continue;
            }
            Language::Unknown => {
                code.push(ch);
                i += 1;
            }
        }
    }

    // JavaScript single/double quoted strings cannot span raw newlines.
    // An unclosed one is most likely an apostrophe in JSX text; do not let it
    // swallow the following lines.
    if matches!(lang, Language::JavaScript | Language::TypeScript)
        && matches!(state.quote, Some('\'') | Some('"'))
    {
        state.quote = None;
    }

    MaskedLine { code, comments }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, language: Language, lines: &[&str]) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            language,
            added: lines
                .iter()
                .enumerate()
                .map(|(index, text)| AddedLine {
                    number: index as u32 + 1,
                    text: (*text).to_string(),
                })
                .collect(),
            patch: String::new(),
        }
    }

    fn numbered(language: Language, lines: &[(u32, &str)]) -> FileDiff {
        FileDiff {
            path: "test".to_string(),
            language,
            added: lines
                .iter()
                .map(|(number, text)| AddedLine {
                    number: *number,
                    text: (*text).to_string(),
                })
                .collect(),
            patch: String::new(),
        }
    }

    fn file_in_hunk(
        path: &str,
        language: Language,
        added: &[(u32, &str)],
        patch: &str,
    ) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            language,
            added: added
                .iter()
                .map(|(number, text)| AddedLine {
                    number: *number,
                    text: (*text).to_string(),
                })
                .collect(),
            patch: patch.to_string(),
        }
    }

    fn standards(overrides: &[(&str, &str)]) -> Standards {
        Standards {
            instructions: String::new(),
            rules: overrides
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        }
    }

    fn rules_for(f: &FileDiff) -> Vec<String> {
        run(std::slice::from_ref(f), &Standards::default())
            .into_iter()
            .map(|finding| finding.rule)
            .collect()
    }

    #[test]
    fn rules_are_unique_and_match_specs() {
        let mut ids: Vec<&str> = SPECS.iter().map(|spec| spec.id).collect();
        let listed = RULES.to_vec();
        assert_eq!(ids, listed);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), RULES.len());
        for expected in [
            "js.no-debugger",
            "js.no-console",
            "js.no-var",
            "ts.no-explicit-any",
            "ts.no-ts-ignore",
            "php.no-debug",
            "php.no-eval",
            "rust.no-unwrap",
            "rust.no-dbg",
            "rust.no-todo",
        ] {
            assert!(RULES.contains(&expected), "missing {expected}");
        }
    }

    #[test]
    fn demo_snippets_report_expected_rules_and_severities() {
        let ts = file(
            "src/users.ts",
            Language::TypeScript,
            &["console.log(user)", "return (user as any).name"],
        );
        let findings = run(&[ts], &Standards::default());
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].rule, "js.no-console");
        assert_eq!(findings[0].line, 1);
        assert_eq!(findings[0].severity, Severity::Warning);
        assert_eq!(findings[1].rule, "ts.no-explicit-any");
        assert_eq!(findings[1].line, 2);
        for finding in &findings {
            assert!(matches!(finding.source, Source::Static));
            assert!(!finding.message.is_empty());
            let suggestion = finding.suggestion.as_deref().unwrap();
            assert!(suggestion.contains("Verwende") || suggestion.contains("Entferne"));
        }

        let js = file(
            "web/cart.js",
            Language::JavaScript,
            &["debugger;", "if (cart.items == 0) return;"],
        );
        let findings = run(&[js], &Standards::default());
        let map: Vec<(&str, Severity)> = findings
            .iter()
            .map(|f| (f.rule.as_str(), f.severity))
            .collect();
        assert_eq!(
            map,
            vec![
                ("js.no-debugger", Severity::Error),
                ("js.no-loose-equality", Severity::Warning),
            ]
        );

        let rust = file(
            "src/import.rs",
            Language::Rust,
            &[
                "let data = std::fs::read_to_string(path).unwrap();",
                "dbg!(data);",
            ],
        );
        let rules = rules_for(&rust);
        assert_eq!(rules, vec!["rust.no-unwrap", "rust.no-dbg"]);

        let php = file(
            "app/Order.php",
            Language::Php,
            &["var_dump($status);", "return $status == 1;"],
        );
        let findings = run(&[php], &Standards::default());
        let map: Vec<(&str, Severity)> = findings
            .iter()
            .map(|f| (f.rule.as_str(), f.severity))
            .collect();
        assert_eq!(
            map,
            vec![
                ("php.no-debug", Severity::Warning),
                ("php.no-loose-equality", Severity::Warning),
            ]
        );
    }

    #[test]
    fn language_boundaries_are_respected() {
        let code = "debugger; console.log(x); var y = 1; eval(x);";
        assert_eq!(
            rules_for(&file("a.js", Language::JavaScript, &[code])),
            vec!["js.no-debugger", "js.no-console", "js.no-var", "js.no-eval"]
        );
        // TypeScript also receives the shared js.* rules.
        assert_eq!(
            rules_for(&file("a.ts", Language::TypeScript, &[code])),
            vec!["js.no-debugger", "js.no-console", "js.no-var", "js.no-eval"]
        );
        // ts.* rules only apply to TypeScript, never plain JavaScript.
        let ts_only = "const x: any = 1; // @ts-ignore";
        assert_eq!(
            rules_for(&file("a.js", Language::JavaScript, &[ts_only])),
            Vec::<String>::new()
        );
        assert_eq!(
            rules_for(&file("a.ts", Language::TypeScript, &[ts_only])),
            vec!["ts.no-explicit-any", "ts.no-ts-ignore"]
        );
        // Unknown languages are ignored.
        assert!(rules_for(&file("a.txt", Language::Unknown, &[code])).is_empty());
        // A js-only rule does not leak into PHP/Rust.
        assert!(rules_for(&file("a.php", Language::Php, &["console.log(x);"])).is_empty());
        assert!(rules_for(&file("a.rs", Language::Rust, &["console.log(x);"])).is_empty());
    }

    #[test]
    fn js_rules_ignore_strings_comments_regex_and_templates() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                r#"const s = "console.log(x); debugger; var y = 1; eval(x)";"#,
                "// debugger; console.log(x); var y = 1; eval(x);",
                "/* debugger; console.log(x); var y = 1; eval(x); */",
                "const r = /console\\.log\\(x\\)|debugger|var y|eval\\(/;",
                "const t = `debugger; console.log(x); var y = 1; eval(x)`;",
                "const x = a / b / c;",
            ],
        );
        assert!(run(&[f], &Standards::default()).is_empty());
    }

    #[test]
    fn js_multiline_template_and_comments_are_masked() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "const t = `start",
                "debugger; console.log(x); var y = 1;",
                "still string`;",
                "/* block",
                "debugger; var z = 2;",
                "*/ console.warn(z);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 6);
        assert_eq!(findings[0].rule, "js.no-console");
    }

    #[test]
    fn rust_rules_ignore_strings_raw_strings_and_lifetimes() {
        let f = file(
            "a.rs",
            Language::Rust,
            &[
                r#"let s = "unwrap() dbg!(x) TODO";"#,
                r##"let raw = r#"dbg!(x); TODO; x.unwrap()"#;"##,
                "// dbg!(x); x.unwrap(); TODO: fix this",
                "/* block x.unwrap() dbg!(x) FIXME */",
                "fn f<'a>(x: &'a str) -> &'a str { x }",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(3, "rust.no-todo"), (4, "rust.no-todo")]
        );
    }

    #[test]
    fn rust_char_literals_do_not_hide_code_but_unwrap_is_found() {
        let f = file(
            "a.rs",
            Language::Rust,
            &[
                r"let q = '\''; let n = '\n'; let u = '\u{1F600}';",
                "fn f<'a>(v: &'a str) { let x: Result<(), ()> = Ok(()); x.unwrap(); }",
                "let c = 'a'; dbg!(c);",
                "let multi = r#\"start",
                "dbg!(hidden); TODO hidden",
                "end\"#;",
                "dbg!(visible);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (2, "rust.no-unwrap"),
                (3, "rust.no-dbg"),
                (7, "rust.no-dbg"),
            ]
        );
    }

    #[test]
    fn rust_nested_block_comments_are_handled() {
        let f = file(
            "a.rs",
            Language::Rust,
            &[
                "/* outer /* inner TODO */ still comment dbg!(x)",
                "*/ let x = 1;",
                "/* comment */ dbg!(x);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, "rust.no-todo"), (3, "rust.no-dbg")]
        );
    }

    #[test]
    fn rust_correctness_rules() {
        let f = file(
            "a.rs",
            Language::Rust,
            &[
                "unsafe { ptr.read() };",
                "panic!(\"kaputt\");",
                "let value = ok(); // keine Panik",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, "rust.no-unsafe"), (2, "rust.no-panic")]
        );
    }

    #[test]
    fn php_rules_ignore_strings_comments_and_html() {
        let f = file(
            "a.php",
            Language::Php,
            &[
                "$a = 'var_dump($x); eval($y); ==';",
                "$b = \"print_r($x) @foo\";",
                "// var_dump($x); eval($y); $a == $b;",
                "# eval($y); @foo();",
                "/* var_dump($x); create_function('', ''); */",
                "?>",
                "<div>var_dump($x) eval($y) == @foo</div>",
                "<?php var_dump($x);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(8, "php.no-debug")]
        );
    }

    #[test]
    fn php_heredoc_and_attributes_are_handled() {
        let f = file(
            "a.php",
            Language::Php,
            &[
                "$text = <<<EOT",
                "var_dump($x); eval($y); $a == $b",
                "EOT;",
                "#[Attribute] function f() { @foo(); }",
                "var_dump($real);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(4, "php.no-error-suppression"), (5, "php.no-debug"),]
        );
    }

    #[test]
    fn php_debug_eval_and_correctness_rules() {
        let f = file(
            "a.php",
            Language::Php,
            &[
                "var_dump($a);",
                "print_r($a);",
                "eval($code);",
                "create_function('', 'return 1;');",
                "if ($a == $b || $c != $d || $e <> $f) {}",
                "if ($a === $b || $c !== $d || $e <=> $f) {}",
                "$fn = fn($x) => $x;",
                "return @foo($bar);",
                "$obj->dump(); Foo::eval($x);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                (1, "php.no-debug", Severity::Warning),
                (2, "php.no-debug", Severity::Warning),
                (3, "php.no-eval", Severity::Error),
                (4, "php.no-create-function", Severity::Warning),
                (5, "php.no-loose-equality", Severity::Warning),
                (8, "php.no-error-suppression", Severity::Warning),
            ]
        );
    }

    #[test]
    fn ts_any_patterns_and_ts_ignore_in_strings() {
        let f = file(
            "a.ts",
            Language::TypeScript,
            &[
                "const s = 'any @ts-ignore';",
                "// @ts-ignore",
                "/* @ts-nocheck */",
                "// @ts-expect-error ist erlaubt",
                "let a: any;",
                "let b = x as any;",
                "let c: Array<any> = [];",
                "let d: any[] = [];",
                "function g<T = any>() {}",
                "type X = any;",
                "const anyValue = 1;",
                "const obj = { any: 1 };",
                "const y = any;",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (2, "ts.no-ts-ignore"),
                (3, "ts.no-ts-ignore"),
                (5, "ts.no-explicit-any"),
                (6, "ts.no-explicit-any"),
                (7, "ts.no-explicit-any"),
                (8, "ts.no-explicit-any"),
                (9, "ts.no-explicit-any"),
                (10, "ts.no-explicit-any"),
                (13, "ts.no-explicit-any"),
            ]
        );
    }

    #[test]
    fn overrides_off_info_warning_error_are_honored() {
        let f = file(
            "a.ts",
            Language::TypeScript,
            &["debugger; console.log(x); let a: any; // @ts-ignore"],
        );
        let findings = run(
            std::slice::from_ref(&f),
            &standards(&[
                ("js.no-debugger", "off"),
                ("js.no-console", "info"),
                ("ts.no-explicit-any", "error"),
                ("ts.no-ts-ignore", "warning"),
            ]),
        );
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                ("js.no-console", Severity::Info),
                ("ts.no-explicit-any", Severity::Error),
                ("ts.no-ts-ignore", Severity::Warning),
            ]
        );

        // Case and surrounding whitespace are tolerated.
        let findings = run(
            std::slice::from_ref(&f),
            &standards(&[
                ("js.no-console", " OFF "),
                ("js.no-debugger", "Error"),
                ("ts.no-ts-ignore", "Info"),
            ]),
        );
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                ("js.no-debugger", Severity::Error),
                ("ts.no-explicit-any", Severity::Warning),
                ("ts.no-ts-ignore", Severity::Info),
            ]
        );

        // Invalid override values keep the default severity.
        let f = file("a.js", Language::JavaScript, &["debugger;"]);
        let findings = run(
            std::slice::from_ref(&f),
            &standards(&[("js.no-debugger", "bogus")]),
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Error);

        // Turning every rule off yields no findings.
        let all_off: Vec<(&str, &str)> = RULES.iter().map(|rule| (*rule, "off")).collect();
        assert!(
            run(
                &[file(
                    "a.ts",
                    Language::TypeScript,
                    &[
                        "debugger; console.log(x); let a: any; // @ts-ignore",
                        "let b = 'TODO';"
                    ]
                )],
                &standards(&all_off)
            )
            .is_empty()
        );
        assert!(run(&[f], &standards(&all_off)).is_empty());
    }

    #[test]
    fn overrides_apply_to_error_rules_and_all_languages() {
        let files = vec![
            file("a.js", Language::JavaScript, &["debugger;"]),
            file("b.php", Language::Php, &["eval($x);"]),
            file("c.rs", Language::Rust, &["dbg!(x);"]),
        ];
        let overrides = &[
            ("js.no-debugger", "warning"),
            ("php.no-eval", "info"),
            ("rust.no-dbg", "error"),
        ];
        let findings = run(&files, &standards(overrides));
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.path.as_str(), f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                ("a.js", "js.no-debugger", Severity::Warning),
                ("b.php", "php.no-eval", Severity::Info),
                ("c.rs", "rust.no-dbg", Severity::Error),
            ]
        );
    }

    #[test]
    fn only_added_lines_are_reported_in_line_order() {
        let f = numbered(
            Language::Rust,
            &[
                (10, "dbg!(x);"),
                (3, "x.unwrap();"),
                (5, "/* unclosed on purpose in gap"),
                (9, "dbg!(y);"),
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (3, "rust.no-unwrap"),
                (9, "rust.no-dbg"),
                (10, "rust.no-dbg"),
            ]
        );
    }

    #[test]
    fn state_resets_across_line_number_gaps() {
        let f = numbered(
            Language::Rust,
            &[
                (1, "let s = r#\"open"),
                (5, "dbg!(after_gap);"),
                (6, "end\"#;"),
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(5, "rust.no-dbg")]
        );
    }

    #[test]
    fn js_eval_skips_property_calls_and_detects_new_function() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "obj.eval('1');",
                "eval('1 + 1');",
                "const f = new Function('a', 'return a');",
                "const g = Function('return 1');",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                (2, "js.no-eval", Severity::Error),
                (3, "js.no-eval", Severity::Error),
            ]
        );
    }

    #[test]
    fn js_debugger_skips_property_names_and_detects_statement_forms() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "obj.debugger;",
                "if (ready) debugger;",
                "debugger",
                "{ debugger; }",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (2, "js.no-debugger"),
                (3, "js.no-debugger"),
                (4, "js.no-debugger"),
            ]
        );
    }

    #[test]
    fn all_findings_reference_listed_rules_and_have_suggestions() {
        let files = vec![
            file(
                "a.ts",
                Language::TypeScript,
                &[
                    "debugger; console.log(x); var y = 1; eval(z);",
                    "if (a == b) {} let q: any; // @ts-ignore",
                ],
            ),
            file(
                "b.php",
                Language::Php,
                &["var_dump($a); eval($b); @foo(); if ($a == $b) {} create_function('', '');"],
            ),
            file(
                "c.rs",
                Language::Rust,
                &["x.unwrap(); dbg!(x); unsafe { panic!(); } // TODO"],
            ),
        ];
        let findings = run(&files, &Standards::default());
        assert!(!findings.is_empty());
        for finding in &findings {
            assert!(RULES.contains(&finding.rule.as_str()));
            assert!(!finding.message.is_empty());
            assert!(finding.suggestion.as_deref().is_some_and(|s| !s.is_empty()));
            assert!(matches!(finding.source, Source::Static));
        }
        // At least one finding per language is produced.
        for path in ["a.ts", "b.php", "c.rs"] {
            assert!(findings.iter().any(|f| f.path == path));
        }
    }
    #[test]
    fn js_added_line_inside_context_block_comment_is_not_flagged() {
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -1,2 +1,4 @@\n /* open comment\n+debugger; console.log(hidden); var x = 1;\n+still comment\n end */\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[
                (2, "debugger; console.log(hidden); var x = 1;"),
                (3, "still comment"),
            ],
            patch,
        );
        assert!(run(&[f], &Standards::default()).is_empty());
    }

    #[test]
    fn js_added_line_can_close_context_comment_and_continue_checking() {
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -1,2 +1,3 @@\n /* open comment\n+*/ debugger; console.log(shown);\n end */\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(2, "*/ debugger; console.log(shown);")],
            patch,
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str(), f.severity))
                .collect::<Vec<_>>(),
            vec![
                (2, "js.no-debugger", Severity::Error),
                (2, "js.no-console", Severity::Warning),
            ]
        );
    }

    #[test]
    fn js_context_tracking_works_for_later_added_lines_and_hunks() {
        // The first added line opens a comment that hides the second added line.
        // A new hunk starts lexer state afresh, so its added line is checked.
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -5,1 +5,3 @@\n+const marker = /* opened here\n+debugger;\n@@ -20,2 +22,3 @@\n const kept = 1;\n+console.log(visible);\n const tail = 2;\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[
                (5, "const marker = /* opened here"),
                (6, "debugger;"),
                (23, "console.log(visible);"),
            ],
            patch,
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(23, "js.no-console")]
        );
    }

    #[test]
    fn js_whitespace_does_not_reset_regex_eligibility() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "const ratio = total / eval(input) / divisor;",
                "const spaced = total   /   eval(other)   /   divisor;",
                "const safe = total / 2 / divisor;",
                "const re = /eval(hidden)/;",
                "return /eval(hidden2)/.test(input);",
                "const x = total / (eval(third) / divisor);",
                "const y = total / /eval(hidden3)/.test(input);",
            ],
        );
        let findings = run(&[f], &Standards::default());
        assert_eq!(
            findings
                .iter()
                .map(|f| (f.line, f.rule.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, "js.no-eval"), (2, "js.no-eval"), (6, "js.no-eval"),]
        );
    }

    fn line_rules(findings: &[Finding]) -> Vec<(u32, &str)> {
        findings
            .iter()
            .map(|finding| (finding.line, finding.rule.as_str()))
            .collect()
    }

    #[test]
    fn js_debugger_property_keys_and_class_members_are_not_flagged() {
        let js = file(
            "a.js",
            Language::JavaScript,
            &[
                "const config = { debugger: false };",
                "const { debugger: enabled } = flags;",
                "class Options { debugger = false; debuggerMethod() {} }",
                "const nested = { inner: { debugger: true } };",
                "obj.debugger;",
                "obj?.debugger;",
            ],
        );
        assert!(run(&[js], &Standards::default()).is_empty());

        let ts = file(
            "a.ts",
            Language::TypeScript,
            &[
                "interface Options { debugger: boolean; }",
                "type Flags = { debugger?: false };",
                "const options: Options = { debugger: false };",
                "if (ready) debugger;",
            ],
        );
        assert_eq!(
            line_rules(&run(&[ts], &Standards::default())),
            vec![(4, "js.no-debugger")]
        );
    }

    #[test]
    fn js_eval_inside_template_interpolations_is_detected() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "const safe = `debugger; console.log(x); eval(y); var z = 1;`;",
                "const msg = `value: ${eval(input)}`;",
                "const nested = `outer ${`inner ${eval(deep)}`}`;",
                r"const escaped = `literal \${eval(notCode)}`;",
                r#"const str = "${eval(notCode)}";"#,
                "const method = `obj.eval(nope) ${obj.eval(nope)}`;",
                "const ordinary = `call ${lookup(input)}`;",
            ],
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![(2, "js.no-eval"), (3, "js.no-eval")]
        );
    }

    #[test]
    fn js_multiline_console_access_is_detected_and_anchored() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &[
                "console",
                "  .log(value);",
                "console",
                "  ?.warn(value);",
                "window.console",
                "  .error(value);",
                "console.log(",
                "  value,",
                ");",
                "const log = console",
                "  .info;",
                "const text = `console",
                "  .log(hidden)`;",
                "const ratio = total",
                "  / eval(input)",
                "  / divisor;",
            ],
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![
                (1, "js.no-console"),
                (3, "js.no-console"),
                (5, "js.no-console"),
                (7, "js.no-console"),
                (10, "js.no-console"),
                (15, "js.no-eval"),
            ]
        );
    }

    #[test]
    fn js_multiline_console_with_context_maps_to_added_line() {
        let added_console = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -10,2 +10,3 @@\n+console\n .log(value);\n const tail = 1;\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(10, "console")],
            added_console,
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![(10, "js.no-console")]
        );

        let added_property = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -20,1 +22,2 @@\n console\n+  .log(value);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(23, "  .log(value);")],
            added_property,
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![(23, "js.no-console")]
        );
    }

    #[test]
    fn js_strings_comments_regex_and_jsx_text_respect_tokens() {
        let js = file(
            "a.js",
            Language::JavaScript,
            &[
                r#"const a = "console\n  .log(x); eval(y); debugger;";"#,
                "// console",
                "//   .log(x); eval(y); debugger;",
                "/* console",
                "   .log(x); eval(y); debugger; */",
                r"const re = /console\s*\.log|eval\(|debugger|==/;",
                "const b = `console",
                "  .log(x); eval(y); debugger;`;",
                "const ok = /console\\.log/.test(text);",
            ],
        );
        assert!(run(&[js], &Standards::default()).is_empty());

        let tsx = file(
            "a.tsx",
            Language::TypeScript,
            &[
                "export function View() {",
                "  return (",
                "    <p>",
                "      debugger; console.log(x); eval(y);",
                "    </p>",
                "  );",
                "}",
            ],
        );
        assert!(run(&[tsx], &Standards::default()).is_empty());
    }

    #[test]
    fn js_incomplete_hunk_falls_back_to_syntax_tokens() {
        let lines = [
            (12, "  const options = { debugger: false };"),
            (13, "  const message = `value: ${eval(input)}`;"),
            (14, "  console"),
            (15, "    .log(message);"),
            (16, "  const bad = left == right;"),
            (
                17,
                "  const pattern = /debugger; console\\.log\\(x\\); eval\\(y\\); ==/;",
            ),
            (
                18,
                "  const text = \"debugger; console.log(x); eval(y); ==\";",
            ),
        ];
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -10,2 +10,9 @@\n function run(input) {\n   const a = 1;\n+  const options = { debugger: false };\n+  const message = `value: ${eval(input)}`;\n+  console\n+    .log(message);\n+  const bad = left == right;\n+  const pattern = /debugger; console\\.log\\(x\\); eval\\(y\\); ==/;\n+  const text = \"debugger; console.log(x); eval(y); ==\";\n";
        let f = file_in_hunk("a.js", Language::JavaScript, &lines, patch);
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![
                (13, "js.no-eval"),
                (14, "js.no-console"),
                (16, "js.no-loose-equality"),
            ]
        );
    }

    #[test]
    fn js_incomplete_hunk_respects_open_template_and_comment() {
        let template_patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -20,1 +20,2 @@\n const t = `start\n+debugger; eval(x); console.log(y); var z = 1;\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(21, "debugger; eval(x); console.log(y); var z = 1;")],
            template_patch,
        );
        assert!(run(&[f], &Standards::default()).is_empty());

        let comment_patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -30,1 +30,2 @@\n /*\n+debugger; eval(x); console.log(y);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(31, "debugger; eval(x); console.log(y);")],
            comment_patch,
        );
        assert!(run(&[f], &Standards::default()).is_empty());

        let closing_patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -40,2 +40,3 @@\n function broken() {\n /*\n+*/ debugger; console.log(x);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(42, "*/ debugger; console.log(x);")],
            closing_patch,
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![(42, "js.no-debugger"), (42, "js.no-console")]
        );
    }

    #[test]
    fn ts_incomplete_hunk_fallback_handles_any_and_ts_ignore() {
        let patch = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1,2 +1,4 @@\n class Service {\n   run(input: any) {\n+    const x = input as any; // @ts-ignore\n+    const y: any = input;\n";
        let f = file_in_hunk(
            "a.ts",
            Language::TypeScript,
            &[
                (3, "    const x = input as any; // @ts-ignore"),
                (4, "    const y: any = input;"),
            ],
            patch,
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![
                (3, "ts.no-explicit-any"),
                (3, "ts.no-ts-ignore"),
                (4, "ts.no-explicit-any"),
            ]
        );
    }

    #[test]
    fn js_diff_mapping_ignores_removed_lines_and_keeps_new_numbers() {
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -5,3 +5,4 @@\n const before = 1;\n-debugger; console.log(old);\n+console\n+  .log(next);\n const after = 2;\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(6, "console"), (7, "  .log(next);")],
            patch,
        );
        assert_eq!(
            line_rules(&run(&[f], &Standards::default())),
            vec![(6, "js.no-console")]
        );
    }

    #[test]
    fn js_added_comment_between_member_and_call_operator_is_not_flagged() {
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -10,4 +10,6 @@\n console\n+// use .log here\n .log(value);\n eval\n+// call (input)\n (input);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(11, "// use .log here"), (14, "// call (input)")],
            patch,
        );
        assert!(run(&[f], &Standards::default()).is_empty());
    }

    #[test]
    fn js_hunk_starting_mid_template_uses_source_for_closing_backtick() {
        let source = [
            "const footer = `",
            "line one",
            "line two",
            "`;",
            "debugger;",
            "console.log(\"after template\");",
            "eval(input);",
        ]
        .join("\n");
        let patch = "diff --git a/web/a.js b/web/a.js\n--- a/web/a.js\n+++ b/web/a.js\n@@ -3,1 +3,5 @@\n line two\n+`;\n+debugger;\n+console.log(\"after template\");\n+eval(input);\n";
        let f = file_in_hunk(
            "web/a.js",
            Language::JavaScript,
            &[
                (4, "`;"),
                (5, "debugger;"),
                (6, "console.log(\"after template\");"),
                (7, "eval(input);"),
            ],
            patch,
        );
        let calls = std::cell::Cell::new(0);
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |path| {
            calls.set(calls.get() + 1);
            (path == "web/a.js").then(|| source.clone())
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(
            line_rules(&findings),
            vec![
                (5, "js.no-debugger"),
                (6, "js.no-console"),
                (7, "js.no-eval"),
            ]
        );

        // Without a source callback the heuristic still closes the template at
        // the first backtick instead of treating it as a new opener.
        let findings = run(std::slice::from_ref(&f), &Standards::default());
        assert_eq!(
            line_rules(&findings),
            vec![
                (5, "js.no-debugger"),
                (6, "js.no-console"),
                (7, "js.no-eval"),
            ]
        );
    }

    #[test]
    fn js_loaded_source_suppresses_code_that_is_only_template_text() {
        let source = [
            "const doc = `",
            "let value = 1;",
            "debugger;",
            "console.log(value);",
            "still raw text",
            "`;",
        ]
        .join("\n");
        // The hunk alone parses as valid top-level JavaScript, so without
        // context it cannot know that its lines are template text.
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -2,1 +2,3 @@\n let value = 1;\n+debugger;\n+console.log(value);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(3, "debugger;"), (4, "console.log(value);")],
            patch,
        );
        let calls = std::cell::Cell::new(0);
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |path| {
            calls.set(calls.get() + 1);
            (path == "a.js").then(|| source.clone())
        });
        assert_eq!(calls.get(), 1);
        assert!(findings.is_empty());
    }

    #[test]
    fn js_loaded_source_is_validated_before_use() {
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -2,1 +2,3 @@\n let value = 1;\n+debugger;\n+console.log(value);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(3, "debugger;"), (4, "console.log(value);")],
            patch,
        );

        // Wrong target state: lines do not match, so the callback result is
        // ignored and the best local heuristic result is kept.
        let calls = std::cell::Cell::new(0);
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |_| {
            calls.set(calls.get() + 1);
            Some("stale\ncontent\n".to_string())
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(
            line_rules(&findings),
            vec![(3, "js.no-debugger"), (4, "js.no-console")]
        );

        // CRLF endings are tolerated when validating the same logical lines.
        let source = "const doc = `\r\nlet value = 1;\r\ndebugger;\r\nconsole.log(value);\r\nstill raw text\r\n`;\r\n";
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |_| {
            Some(source.to_string())
        });
        assert!(findings.is_empty());
    }

    #[test]
    fn js_run_with_source_caches_per_file_and_reports_only_added_lines() {
        let source = [
            "debugger;",
            "const x = 1;",
            "console.log(x);",
            "const a = 2;",
            "const b = 3;",
            "const c = 4;",
            "const d = 5;",
            "const e = 6;",
            "const f = 7;",
            "const z = 3;",
            "eval(z);",
            "const done = true;",
        ]
        .join("\n");
        let patch = "diff --git a/a.js b/a.js\n--- a/a.js\n+++ b/a.js\n@@ -2,1 +2,2 @@\n const x = 1;\n+console.log(x);\n@@ -10,1 +10,2 @@\n const z = 3;\n+eval(z);\n";
        let f = file_in_hunk(
            "a.js",
            Language::JavaScript,
            &[(3, "console.log(x);"), (11, "eval(z);")],
            patch,
        );
        let calls = std::cell::Cell::new(0);
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |_| {
            calls.set(calls.get() + 1);
            Some(source.clone())
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(
            line_rules(&findings),
            vec![(3, "js.no-console"), (11, "js.no-eval")]
        );
    }

    #[test]
    fn js_plain_hunk_does_not_load_source() {
        let f = file(
            "a.js",
            Language::JavaScript,
            &["const value = 1;", "const next = value + 1;"],
        );
        let calls = std::cell::Cell::new(0);
        let findings = run_with_source(std::slice::from_ref(&f), &Standards::default(), |_| {
            calls.set(calls.get() + 1);
            Some("const value = 1;\nconst next = value + 1;".to_string())
        });
        assert_eq!(calls.get(), 0);
        assert!(findings.is_empty());
    }
}
