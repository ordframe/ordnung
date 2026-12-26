//! Syntax-aware analysis of JavaScript and TypeScript additions.
//!
//! Diff hunks are parsed with Oxc's AST parser. When a hunk is only a fragment
//! of a file (for example a method body without its class header), a few
//! synthetic wrappers are tried before falling back to a tokenizer that
//! understands comments, strings, template interpolations and regex literals.

use crate::model::{AddedLine, FileDiff, Language};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BinaryExpression, BinaryOperator, CallExpression, Comment, ComputedMemberExpression,
    DebuggerStatement, Expression as Expr, IdentifierReference, NewExpression,
    StaticMemberExpression, TSAnyKeyword, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType, Span};
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

pub const RULE_DEBUGGER: u8 = 1 << 0;
pub const RULE_CONSOLE: u8 = 1 << 1;
pub const RULE_VAR: u8 = 1 << 2;
pub const RULE_EVAL: u8 = 1 << 3;
pub const RULE_LOOSE_EQUALITY: u8 = 1 << 4;
pub const RULE_TS_ANY: u8 = 1 << 5;
pub const RULE_TS_IGNORE: u8 = 1 << 6;

/// Rule bit masks keyed by new-side line number, only for added lines.
pub type RuleHits = BTreeMap<u32, u8>;

static HUNK_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").unwrap());
static TS_IGNORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@ts-(?:ignore|nocheck)\b").unwrap());

#[derive(Clone, Copy)]
struct LineRef<'a> {
    number: u32,
    added: bool,
    text: &'a str,
}

/// Analyze `file`, lazily consulting `load` for the full target source when
/// the local hunk context leaves the template state uncertain. Loaded source
/// must match the hunk's new-side lines before it is used, and only added
/// lines can contribute hits.
pub fn analyze_with_loader<F: Fn(&str) -> Option<String>>(file: &FileDiff, load: &F) -> RuleHits {
    let mut hits = RuleHits::new();
    if file.added.is_empty() {
        return hits;
    }
    let source_type = source_type_for(file);
    let is_ts = matches!(file.language, Language::TypeScript);
    let mut cache = SourceCache::new(load, file, source_type, is_ts);

    let hunks = patch_hunks(&file.patch);
    let mut covered: HashSet<u32> = HashSet::new();
    for hunk in &hunks {
        for line in hunk {
            if line.added {
                covered.insert(line.number);
            }
        }
        if hunk.iter().any(|line| line.added) {
            process_segment(hunk, &mut cache, &mut hits);
        }
    }

    // `FileDiff`s without a patch (tests, synthetic input) or added lines that
    // do not appear in a hunk are analyzed as consecutive runs. A line-number
    // gap starts a fresh run so surrounding context cannot leak across it.
    let mut orphans: Vec<&AddedLine> = file
        .added
        .iter()
        .filter(|line| !covered.contains(&line.number))
        .collect();
    orphans.sort_by_key(|line| line.number);
    orphans.dedup_by_key(|line| line.number);
    let mut run: Vec<LineRef<'_>> = Vec::new();
    for line in orphans {
        if run
            .last()
            .is_some_and(|previous| previous.number.saturating_add(1) != line.number)
            && !run.is_empty()
        {
            process_segment(&run, &mut cache, &mut hits);
            run.clear();
        }
        run.push(LineRef {
            number: line.number,
            added: true,
            text: &line.text,
        });
    }
    if !run.is_empty() {
        process_segment(&run, &mut cache, &mut hits);
    }

    hits
}

fn process_segment<F: Fn(&str) -> Option<String>>(
    segment: &[LineRef<'_>],
    cache: &mut SourceCache<'_, F>,
    hits: &mut RuleHits,
) {
    let outcome = analyze_segment(segment, cache.source_type, cache.is_ts);
    if outcome.needs_source
        && cache.validates(segment)
        && let Some(full_hits) = cache.full_hits()
    {
        merge_segment_hits(segment, full_hits, hits);
        return;
    }
    merge_hits(&outcome.hits, hits);
}

fn merge_hits(source: &RuleHits, target: &mut RuleHits) {
    for (&line, &mask) in source {
        *target.entry(line).or_insert(0) |= mask;
    }
}

fn merge_segment_hits(segment: &[LineRef<'_>], full: &RuleHits, target: &mut RuleHits) {
    for line in segment.iter().filter(|line| line.added) {
        if let Some(&mask) = full.get(&line.number) {
            *target.entry(line.number).or_insert(0) |= mask;
        }
    }
}

/// A loaded target source is cached for the duration of one file analysis:
/// the callback and the full-file AST parse run at most once per file. Each
/// hunk is validated separately before the cached hits are used for it.
struct SourceCache<'a, F: Fn(&str) -> Option<String>> {
    load: &'a F,
    file: &'a FileDiff,
    source_type: SourceType,
    is_ts: bool,
    source: Option<Option<String>>,
    line_ranges: Vec<(usize, usize)>,
    full_hits: Option<Option<RuleHits>>,
}

impl<'a, F: Fn(&str) -> Option<String>> SourceCache<'a, F> {
    fn new(load: &'a F, file: &'a FileDiff, source_type: SourceType, is_ts: bool) -> Self {
        Self {
            load,
            file,
            source_type,
            is_ts,
            source: None,
            line_ranges: Vec::new(),
            full_hits: None,
        }
    }

    fn ensure_loaded(&mut self) {
        if self.source.is_some() {
            return;
        }
        let loaded = (self.load)(&self.file.path);
        if let Some(text) = &loaded {
            self.line_ranges = line_ranges(text);
        }
        self.source = Some(loaded);
    }

    fn validates(&mut self, segment: &[LineRef<'_>]) -> bool {
        if segment.is_empty() {
            return false;
        }
        self.ensure_loaded();
        let Some(source) = self.source.as_ref().and_then(|source| source.as_deref()) else {
            return false;
        };
        segment.iter().all(|line| {
            let Some(index) = (line.number as usize).checked_sub(1) else {
                return false;
            };
            let Some(&(start, end)) = self.line_ranges.get(index) else {
                return false;
            };
            let Some(text) = source.get(start..end) else {
                return false;
            };
            text.strip_suffix('\r').unwrap_or(text) == line.text
        })
    }

    fn full_hits(&mut self) -> Option<&RuleHits> {
        self.ensure_loaded();
        if self.full_hits.is_none() {
            let parsed = match self.source.as_ref().and_then(|source| source.as_deref()) {
                Some(source) => {
                    analyze_full_source(source, self.file, self.source_type, self.is_ts)
                }
                None => None,
            };
            self.full_hits = Some(parsed);
        }
        self.full_hits.as_ref().and_then(|hits| hits.as_ref())
    }
}

fn line_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push((start, index));
            start = index + 1;
        }
    }
    ranges.push((start, source.len()));
    ranges
}

fn analyze_full_source(
    source: &str,
    file: &FileDiff,
    source_type: SourceType,
    is_ts: bool,
) -> Option<RuleHits> {
    if source.len() >= (u32::MAX as usize).saturating_sub(256) {
        return None;
    }
    let allocator = Allocator::default();
    let options = ParseOptions {
        allow_return_outside_function: true,
        ..ParseOptions::default()
    };
    let parsed = Parser::new(&allocator, source, source_type)
        .with_options(options)
        .parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return None;
    }

    let added: HashSet<u32> = file.added.iter().map(|line| line.number).collect();
    let mut lines = Vec::new();
    for (index, text) in source.split('\n').enumerate() {
        let number = u32::try_from(index.checked_add(1)?).ok()?;
        lines.push(LineRef {
            number,
            added: added.contains(&number),
            text: text.strip_suffix('\r').unwrap_or(text),
        });
    }
    let line_map = LineMap::new(source);
    let mut hits = RuleHits::new();
    let mut visitor = AstVisitor {
        source,
        lines: &lines,
        line_map: &line_map,
        prefix_lines: 0,
        is_ts,
        hits: &mut hits,
    };
    visitor.visit_program(&parsed.program);
    collect_comment_hits(
        &parsed.program.comments,
        source,
        &line_map,
        0,
        &lines,
        &mut hits,
    );
    Some(hits)
}

fn source_type_for(file: &FileDiff) -> SourceType {
    match SourceType::from_path(&file.path) {
        Ok(source_type)
            if (file.language == Language::TypeScript) == source_type.is_typescript() =>
        {
            source_type
        }
        _ => match file.language {
            Language::TypeScript => SourceType::ts(),
            _ => SourceType::mjs(),
        },
    }
}

/// Extract the new side of every hunk. Removed lines consume no new-side line.
fn patch_hunks(patch: &str) -> Vec<Vec<LineRef<'_>>> {
    let mut hunks: Vec<Vec<LineRef<'_>>> = Vec::new();
    let mut current: Option<Vec<LineRef<'_>>> = None;
    let mut in_hunk = false;
    let mut new_line: u32 = 0;

    let raw_lines: Vec<&str> = patch.split('\n').collect();
    let last_index = raw_lines.len().saturating_sub(1);
    for (index, raw) in raw_lines.into_iter().enumerate() {
        if index == last_index && raw.is_empty() && patch.ends_with('\n') {
            // The terminator of the final patch line is not a new context line.
            continue;
        }
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(captures) = HUNK_HEADER.captures(line) {
            if let Some(hunk) = current.take()
                && !hunk.is_empty()
            {
                hunks.push(hunk);
            }
            new_line = captures[1].parse().unwrap_or(1);
            current = Some(Vec::new());
            in_hunk = true;
            continue;
        }
        if line.starts_with("diff --git ") {
            if let Some(hunk) = current.take()
                && !hunk.is_empty()
            {
                hunks.push(hunk);
            }
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        let Some(hunk) = current.as_mut() else {
            continue;
        };
        if line.is_empty() {
            // Tolerate tooling that stripped the single space of a blank context line.
            hunk.push(LineRef {
                number: new_line,
                added: false,
                text: "",
            });
            new_line = new_line.saturating_add(1);
            continue;
        }
        let content = line.get(1..).unwrap_or("");
        match line.as_bytes()[0] {
            b'+' => {
                hunk.push(LineRef {
                    number: new_line,
                    added: true,
                    text: content,
                });
                new_line = new_line.saturating_add(1);
            }
            b' ' => {
                hunk.push(LineRef {
                    number: new_line,
                    added: false,
                    text: content,
                });
                new_line = new_line.saturating_add(1);
            }
            b'-' | b'\\' => {}
            _ => {}
        }
    }
    if let Some(hunk) = current
        && !hunk.is_empty()
    {
        hunks.push(hunk);
    }
    hunks
}

struct SegmentOutcome {
    hits: RuleHits,
    needs_source: bool,
}

fn analyze_segment(lines: &[LineRef<'_>], source_type: SourceType, is_ts: bool) -> SegmentOutcome {
    if lines.is_empty() || !lines.iter().any(|line| line.added) {
        return SegmentOutcome {
            hits: RuleHits::new(),
            needs_source: false,
        };
    }
    let mut source = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            source.push('\n');
        }
        source.push_str(line.text);
    }

    let has_backtick = source.contains('`');
    let mut attempts: Vec<(&str, &str)> = vec![
        ("", ""),
        ("async function* __ordnung__() {\n", "\n}"),
        ("class __ordnung__ {\n", "\n}"),
        // One stray closing brace, e.g. a hunk that starts inside a block.
        ("function __ordnung__() {\n{\n", "\n}"),
    ];
    if source_type.is_jsx() {
        attempts.push(("const __ordnung__ = (\n<>\n", "\n</>\n);"));
    }

    for (prefix, suffix) in attempts {
        let wrapped;
        let text = if prefix.is_empty() && suffix.is_empty() {
            source.as_str()
        } else {
            wrapped = format!("{prefix}{source}{suffix}");
            wrapped.as_str()
        };
        let allocator = Allocator::default();
        let options = ParseOptions {
            allow_return_outside_function: true,
            ..ParseOptions::default()
        };
        let parsed = Parser::new(&allocator, text, source_type)
            .with_options(options)
            .parse();
        if parsed.fatal_error || !parsed.diagnostics.is_empty() {
            continue;
        }
        let prefix_lines = prefix.bytes().filter(|byte| *byte == b'\n').count();
        let line_map = LineMap::new(text);
        let mut hits = RuleHits::new();
        let mut visitor = AstVisitor {
            source: text,
            lines,
            line_map: &line_map,
            prefix_lines,
            is_ts,
            hits: &mut hits,
        };
        visitor.visit_program(&parsed.program);
        collect_comment_hits(
            &parsed.program.comments,
            text,
            &line_map,
            prefix_lines,
            lines,
            &mut hits,
        );
        let needs_source = has_backtick || !hits.is_empty();
        return SegmentOutcome { hits, needs_source };
    }

    let mut hits = RuleHits::new();
    scan_fallback(&source, is_ts, lines, &mut hits);
    // A hunk that could not be parsed locally is exactly where a template,
    // comment or fragment started before the hunk can change the outcome.
    SegmentOutcome {
        hits,
        needs_source: true,
    }
}

struct LineMap {
    starts: Vec<usize>,
}

impl LineMap {
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        for (index, byte) in source.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(index + 1);
            }
        }
        Self { starts }
    }

    fn line_index(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        }
    }
}

fn collect_comment_hits(
    comments: &[Comment],
    source: &str,
    line_map: &LineMap,
    prefix_lines: usize,
    lines: &[LineRef<'_>],
    hits: &mut RuleHits,
) {
    for comment in comments {
        let Some(text) = source.get(comment.span.start as usize..comment.span.end as usize) else {
            continue;
        };
        for found in TS_IGNORE.find_iter(text) {
            let offset = comment.span.start as usize + found.start();
            let source_line = line_map.line_index(offset);
            let Some(index) = source_line.checked_sub(prefix_lines) else {
                continue;
            };
            record_line(lines, hits, RULE_TS_IGNORE, index);
        }
    }
}

struct AstVisitor<'a, 'h> {
    source: &'a str,
    lines: &'a [LineRef<'a>],
    line_map: &'a LineMap,
    prefix_lines: usize,
    is_ts: bool,
    hits: &'h mut RuleHits,
}

impl AstVisitor<'_, '_> {
    fn line_index(&self, offset: u32) -> Option<usize> {
        let source_line = self.line_map.line_index(offset as usize);
        source_line.checked_sub(self.prefix_lines)
    }

    fn hit_offset(&mut self, bit: u8, offset: u32) {
        if let Some(index) = self.line_index(offset) {
            record_line(self.lines, self.hits, bit, index);
        }
    }

    /// Record `bit` on the first candidate line that is an added line.
    fn hit_first(&mut self, bit: u8, offsets: &[u32]) -> bool {
        for &offset in offsets {
            if let Some(index) = self.line_index(offset)
                && let Some(line) = self.lines.get(index)
                && line.added
            {
                *self.hits.entry(line.number).or_insert(0) |= bit;
                return true;
            }
        }
        false
    }

    /// Offset of the first token between `start` and `end`, skipping
    /// whitespace and comments. Used to locate `.`, `?.`, `(` and `[`
    /// operators between two AST nodes without being fooled by comments.
    fn gap_operator_offset(&self, start: u32, end: u32) -> Option<u32> {
        let bytes = self.source.as_bytes();
        let mut index = start as usize;
        let end = (end as usize).min(bytes.len());
        while index < end {
            match bytes[index] {
                byte if byte.is_ascii_whitespace() => index += 1,
                b'/' if index + 1 < end && bytes[index + 1] == b'/' => {
                    index += 2;
                    while index < end && bytes[index] != b'\n' {
                        index += 1;
                    }
                }
                b'/' if index + 1 < end && bytes[index + 1] == b'*' => {
                    index += 2;
                    while index + 1 < end && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                        index += 1;
                    }
                    index = (index + 2).min(end);
                }
                _ => return Some(index as u32),
            }
        }
        None
    }
}

fn unwrap_expr<'a>(mut expression: &'a Expr<'a>) -> &'a Expr<'a> {
    loop {
        match expression {
            Expr::ParenthesizedExpression(inner) => expression = &inner.expression,
            Expr::TSNonNullExpression(inner) => expression = &inner.expression,
            Expr::TSAsExpression(inner) => expression = &inner.expression,
            Expr::TSTypeAssertion(inner) => expression = &inner.expression,
            Expr::TSSatisfiesExpression(inner) => expression = &inner.expression,
            Expr::TSInstantiationExpression(inner) => expression = &inner.expression,
            _ => return expression,
        }
    }
}

fn string_literal_value<'a>(expression: &'a Expr<'a>) -> Option<&'a str> {
    match unwrap_expr(expression) {
        Expr::StringLiteral(literal) => Some(literal.value.as_str()),
        _ => None,
    }
}

/// Returns the span of the `console` object at the end of an expression chain,
/// e.g. the `console` in `console`, `window.console` or `window["console"]`.
fn console_anchor(expression: &Expr<'_>) -> Option<Span> {
    match unwrap_expr(expression) {
        Expr::Identifier(identifier) if identifier.name == "console" => Some(identifier.span),
        Expr::StaticMemberExpression(member) if member.property.name == "console" => {
            Some(member.property.span)
        }
        Expr::ComputedMemberExpression(member)
            if string_literal_value(&member.expression) == Some("console") =>
        {
            Some(member.expression.span())
        }
        _ => None,
    }
}

impl<'ast> Visit<'ast> for AstVisitor<'_, '_> {
    fn visit_debugger_statement(&mut self, statement: &DebuggerStatement) {
        self.hit_offset(RULE_DEBUGGER, statement.span.start);
        walk::walk_debugger_statement(self, statement);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'ast>) {
        if let Expr::Identifier(identifier) = unwrap_expr(&call.callee)
            && identifier.name == "eval"
        {
            let mut candidates = vec![identifier.span.start];
            let gap_start = call.callee.span().end;
            let first_argument = call
                .arguments
                .first()
                .map_or(call.span.end, |argument| argument.span().start);
            let gap_end = first_argument.min(call.span.end);
            if let Some(operator) = self.gap_operator_offset(gap_start, gap_end) {
                candidates.push(operator);
            }
            self.hit_first(RULE_EVAL, &candidates);
        }
        walk::walk_call_expression(self, call);
    }

    fn visit_new_expression(&mut self, new_expression: &NewExpression<'ast>) {
        if let Expr::Identifier(identifier) = unwrap_expr(&new_expression.callee)
            && identifier.name == "Function"
        {
            self.hit_first(
                RULE_EVAL,
                &[new_expression.span.start, identifier.span.start],
            );
        }
        walk::walk_new_expression(self, new_expression);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'ast>) {
        if let Some(anchor) = console_anchor(&member.object) {
            let mut candidates = vec![anchor.start, member.property.span.start];
            if let Some(operator) =
                self.gap_operator_offset(member.object.span().end, member.property.span.start)
            {
                candidates.push(operator);
            }
            self.hit_first(RULE_CONSOLE, &candidates);
        }
        walk::walk_static_member_expression(self, member);
    }

    fn visit_computed_member_expression(&mut self, member: &ComputedMemberExpression<'ast>) {
        if let Some(anchor) = console_anchor(&member.object) {
            let mut candidates = vec![anchor.start, member.expression.span().start];
            if let Some(operator) =
                self.gap_operator_offset(member.object.span().end, member.expression.span().start)
            {
                candidates.push(operator);
            }
            self.hit_first(RULE_CONSOLE, &candidates);
        }
        walk::walk_computed_member_expression(self, member);
    }

    fn visit_variable_declaration(&mut self, declaration: &VariableDeclaration<'ast>) {
        if declaration.kind == VariableDeclarationKind::Var {
            let end = declaration
                .declarations
                .first()
                .map_or(declaration.span.end, |declarator| declarator.span.start);
            let var_start = self
                .source
                .get(declaration.span.start as usize..end as usize)
                .and_then(|text| text.find("var"))
                .map_or(declaration.span.start, |offset| {
                    declaration.span.start + offset as u32
                });
            self.hit_offset(RULE_VAR, var_start);
        }
        walk::walk_variable_declaration(self, declaration);
    }

    fn visit_binary_expression(&mut self, binary: &BinaryExpression<'ast>) {
        if matches!(
            binary.operator,
            BinaryOperator::Equality | BinaryOperator::Inequality
        ) {
            let operator = self
                .gap_operator_offset(binary.left.span().end, binary.right.span().start)
                .unwrap_or(binary.span.start);
            self.hit_first(RULE_LOOSE_EQUALITY, &[operator, binary.span.start]);
        }
        walk::walk_binary_expression(self, binary);
    }

    fn visit_ts_any_keyword(&mut self, keyword: &TSAnyKeyword) {
        self.hit_offset(RULE_TS_ANY, keyword.span.start);
        walk::walk_ts_any_keyword(self, keyword);
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'ast>) {
        // `any` in a type position is a TSAnyKeyword. An identifier reference
        // named `any` is normally a variable, but the rule also reports the
        // expression-like uses in `= any`, `(any)`, `foo(any)` and `<any>`.
        if self.is_ts && identifier.name == "any" {
            let previous = self.source.as_bytes()[..identifier.span.start as usize]
                .iter()
                .rev()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace());
            if previous
                .is_some_and(|byte| matches!(byte, b'=' | b'(' | b'<' | b',' | b'|' | b'&' | b'['))
            {
                self.hit_offset(RULE_TS_ANY, identifier.span.start);
            }
        }
        walk::walk_identifier_reference(self, identifier);
    }
}

fn record_line(lines: &[LineRef<'_>], hits: &mut RuleHits, bit: u8, index: usize) {
    if let Some(line) = lines.get(index)
        && line.added
    {
        *hits.entry(line.number).or_insert(0) |= bit;
    }
}

// ---------------------------------------------------------------------------
// Fallback tokenizer for hunks that cannot be parsed as a complete program.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Number,
    String,
    Regex,
    Template,
    Punct,
}

#[derive(Clone, Copy)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
    line: usize,
}

impl Token {
    fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }
}

#[derive(Clone, Copy)]
enum TemplateFrame {
    Raw,
    Expression { brace_depth: usize },
}

struct Lexed {
    tokens: Vec<Token>,
    comments: Vec<(usize, usize)>,
    ends_in_template: bool,
}

fn scan_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            byte if byte == quote => return index + 1,
            b'\n' | b'\r' => return index,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn scan_regex(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
    let mut in_class = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                if index + 1 >= bytes.len() || matches!(bytes[index + 1], b'\n' | b'\r') {
                    return None;
                }
                index += 2;
            }
            b'\n' | b'\r' => return None,
            b'[' => {
                in_class = true;
                index += 1;
            }
            b']' => {
                in_class = false;
                index += 1;
            }
            b'/' if !in_class => {
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'$'))
                {
                    index += 1;
                }
                return Some(index);
            }
            _ => index += 1,
        }
    }
    None
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        let exponent_sign =
            matches!(byte, b'+' | b'-') && index > start && matches!(bytes[index - 1], b'e' | b'E');
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.') || exponent_sign {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn is_ident_start(ch: char) -> bool {
    ch == '$' || ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '$' || ch == '_' || ch.is_alphanumeric() || matches!(ch, '\u{200c}' | '\u{200d}')
}

fn lex(source: &str, line_map: &LineMap, initial_templates: Vec<TemplateFrame>) -> Lexed {
    let bytes = source.as_bytes();
    let length = bytes.len();
    let mut tokens = Vec::new();
    let mut comments = Vec::new();
    let mut templates = initial_templates;
    let mut parens: Vec<bool> = Vec::new();
    let mut regex_ok = true;
    let mut index = 0;

    let push = |tokens: &mut Vec<Token>, kind: TokenKind, start: usize, end: usize| {
        tokens.push(Token {
            kind,
            start,
            end,
            line: line_map.line_index(start),
        });
    };

    while index < length {
        // Raw template text, including nested templates.
        if matches!(templates.last(), Some(TemplateFrame::Raw)) {
            match bytes[index] {
                b'\\' => index = (index + 2).min(length),
                b'`' => {
                    templates.pop();
                    index += 1;
                    regex_ok = false;
                }
                b'$' if index + 1 < length && bytes[index + 1] == b'{' => {
                    if let Some(frame) = templates.last_mut() {
                        *frame = TemplateFrame::Expression { brace_depth: 0 };
                    }
                    index += 2;
                    regex_ok = true;
                }
                _ => index += 1,
            }
            continue;
        }

        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }

        match byte {
            b'/' => {
                if index + 1 < length && bytes[index + 1] == b'/' {
                    let start = index + 2;
                    let mut end = start;
                    while end < length && bytes[end] != b'\n' {
                        end += 1;
                    }
                    comments.push((start, end));
                    index = end;
                    continue;
                }
                if index + 1 < length && bytes[index + 1] == b'*' {
                    let start = index + 2;
                    let mut end = start;
                    while end + 1 < length && !(bytes[end] == b'*' && bytes[end + 1] == b'/') {
                        end += 1;
                    }
                    if end + 1 < length {
                        comments.push((start, end));
                        index = end + 2;
                    } else {
                        comments.push((start, length));
                        index = length;
                    }
                    continue;
                }
                if regex_ok && let Some(end) = scan_regex(bytes, index) {
                    push(&mut tokens, TokenKind::Regex, index, end);
                    index = end;
                    regex_ok = false;
                    continue;
                }
                let end = if index + 1 < length && bytes[index + 1] == b'=' {
                    index + 2
                } else {
                    index + 1
                };
                push(&mut tokens, TokenKind::Punct, index, end);
                index = end;
                regex_ok = true;
            }
            b'\'' | b'"' => {
                let end = scan_quoted(bytes, index);
                push(&mut tokens, TokenKind::String, index, end);
                index = end;
                regex_ok = false;
            }
            b'`' => {
                push(&mut tokens, TokenKind::Template, index, index + 1);
                templates.push(TemplateFrame::Raw);
                index += 1;
                regex_ok = false;
            }
            b'{' => {
                if let Some(TemplateFrame::Expression { brace_depth }) = templates.last_mut() {
                    *brace_depth += 1;
                }
                push(&mut tokens, TokenKind::Punct, index, index + 1);
                index += 1;
                regex_ok = true;
            }
            b'}' => {
                let mut closes_interpolation = false;
                if let Some(TemplateFrame::Expression { brace_depth }) = templates.last_mut() {
                    if *brace_depth == 0 {
                        closes_interpolation = true;
                    } else {
                        *brace_depth -= 1;
                    }
                }
                if closes_interpolation {
                    if let Some(frame) = templates.last_mut() {
                        *frame = TemplateFrame::Raw;
                    }
                } else {
                    push(&mut tokens, TokenKind::Punct, index, index + 1);
                    regex_ok = true;
                }
                index += 1;
            }
            b'(' => {
                let control = tokens.last().is_some_and(|token| {
                    token.kind == TokenKind::Word
                        && matches!(
                            token.text(source),
                            "if" | "while" | "for" | "with" | "switch" | "catch"
                        )
                });
                parens.push(control);
                push(&mut tokens, TokenKind::Punct, index, index + 1);
                index += 1;
                regex_ok = true;
            }
            b')' => {
                let control = parens.pop().unwrap_or(false);
                push(&mut tokens, TokenKind::Punct, index, index + 1);
                index += 1;
                regex_ok = control;
            }
            b']' => {
                push(&mut tokens, TokenKind::Punct, index, index + 1);
                index += 1;
                regex_ok = false;
            }
            b'.' => {
                if index + 1 < length && bytes[index + 1].is_ascii_digit() {
                    let end = scan_number(bytes, index);
                    push(&mut tokens, TokenKind::Number, index, end);
                    index = end;
                } else {
                    push(&mut tokens, TokenKind::Punct, index, index + 1);
                    index += 1;
                }
                regex_ok = false;
            }
            b'?' => {
                let optional = index + 1 < length
                    && bytes[index + 1] == b'.'
                    && !(index + 2 < length && bytes[index + 2].is_ascii_digit());
                let end = if optional { index + 2 } else { index + 1 };
                push(&mut tokens, TokenKind::Punct, index, end);
                index = end;
                regex_ok = !optional;
            }
            b'=' => {
                let end =
                    if index + 2 < length && bytes[index + 1] == b'=' && bytes[index + 2] == b'=' {
                        index + 3
                    } else if index + 1 < length && matches!(bytes[index + 1], b'=' | b'>') {
                        index + 2
                    } else {
                        index + 1
                    };
                push(&mut tokens, TokenKind::Punct, index, end);
                index = end;
                regex_ok = true;
            }
            b'!' => {
                let end =
                    if index + 2 < length && bytes[index + 1] == b'=' && bytes[index + 2] == b'=' {
                        index + 3
                    } else if index + 1 < length && bytes[index + 1] == b'=' {
                        index + 2
                    } else {
                        index + 1
                    };
                push(&mut tokens, TokenKind::Punct, index, end);
                index = end;
                regex_ok = true;
            }
            b'+' | b'-' => {
                let doubled = index + 1 < length && bytes[index + 1] == byte;
                let end = if doubled { index + 2 } else { index + 1 };
                push(&mut tokens, TokenKind::Punct, index, end);
                index = end;
                regex_ok = !doubled;
            }
            b'0'..=b'9' => {
                let end = scan_number(bytes, index);
                push(&mut tokens, TokenKind::Number, index, end);
                index = end;
                regex_ok = false;
            }
            _ => {
                let ch = source[index..].chars().next().expect("valid char boundary");
                if is_ident_start(ch) {
                    let start = index;
                    index += ch.len_utf8();
                    while index < length {
                        let next = source[index..].chars().next().expect("valid char boundary");
                        if is_ident_continue(next) {
                            index += next.len_utf8();
                        } else {
                            break;
                        }
                    }
                    let word = &source[start..index];
                    push(&mut tokens, TokenKind::Word, start, index);
                    regex_ok = matches!(
                        word,
                        "return"
                            | "throw"
                            | "case"
                            | "delete"
                            | "void"
                            | "typeof"
                            | "instanceof"
                            | "in"
                            | "of"
                            | "new"
                            | "do"
                            | "else"
                            | "yield"
                            | "await"
                            | "default"
                            | "extends"
                    );
                } else if ch.is_whitespace() {
                    index += ch.len_utf8();
                } else {
                    let end = index + ch.len_utf8();
                    push(&mut tokens, TokenKind::Punct, index, end);
                    index = end;
                    regex_ok = true;
                }
            }
        }
    }

    Lexed {
        tokens,
        comments,
        ends_in_template: !templates.is_empty(),
    }
}

fn scan_fallback(source: &str, is_ts: bool, lines: &[LineRef<'_>], hits: &mut RuleHits) {
    let line_map = LineMap::new(source);
    let normal = lex(source, &line_map, Vec::new());
    let lexed =
        if !normal.ends_in_template || prefix_suggests_template_opener(source, &normal.tokens) {
            normal
        } else {
            // Without a loaded source, a hunk that leaves a template open may have
            // started inside raw template text. Retry with one already-open raw
            // template so that the first backtick closes it instead of opening a
            // new template that swallows the code after it.
            lex(source, &line_map, vec![TemplateFrame::Raw])
        };
    apply_lexed(source, is_ts, lines, hits, &line_map, lexed);
}

fn prefix_suggests_template_opener(source: &str, tokens: &[Token]) -> bool {
    let Some(first_template) = tokens
        .iter()
        .position(|token| token.kind == TokenKind::Template)
    else {
        return true;
    };
    let Some(previous_index) = first_template.checked_sub(1) else {
        return false;
    };
    let previous = &tokens[previous_index];
    let punct_opener = |text: &str| {
        matches!(
            text,
            "=" | "("
                | "["
                | "{"
                | ","
                | ":"
                | "?"
                | "=>"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "!"
                | "&"
                | "|"
                | "^"
                | "~"
                | "<"
                | ">"
        )
    };
    let word_opener = |text: &str| {
        matches!(
            text,
            "return"
                | "throw"
                | "case"
                | "yield"
                | "await"
                | "typeof"
                | "void"
                | "delete"
                | "new"
                | "in"
                | "of"
                | "default"
                | "else"
                | "do"
        )
    };
    match previous.kind {
        TokenKind::Punct => punct_opener(previous.text(source)),
        TokenKind::Word if word_opener(previous.text(source)) => true,
        // A tagged template: `tag\`...\`` or `obj.tag\`...\``.
        TokenKind::Word => previous_index.checked_sub(1).is_some_and(|index| {
            let before = &tokens[index];
            before.kind == TokenKind::Punct
                && (punct_opener(before.text(source)) || before.text(source) == ".")
        }),
        _ => false,
    }
}

fn apply_lexed(
    source: &str,
    is_ts: bool,
    lines: &[LineRef<'_>],
    hits: &mut RuleHits,
    line_map: &LineMap,
    lexed: Lexed,
) {
    let Lexed {
        tokens, comments, ..
    } = lexed;

    for (start, end) in comments {
        let Some(text) = source.get(start..end) else {
            continue;
        };
        for found in TS_IGNORE.find_iter(text) {
            let line = line_map.line_index(start + found.start());
            record_line(lines, hits, RULE_TS_IGNORE, line);
        }
    }

    let hit_tokens = |hits: &mut RuleHits, bit: u8, indices: &[usize]| -> bool {
        for &index in indices {
            if let Some(token) = tokens.get(index)
                && let Some(line) = lines.get(token.line)
                && line.added
            {
                *hits.entry(line.number).or_insert(0) |= bit;
                return true;
            }
        }
        false
    };

    for (index, token) in tokens.iter().enumerate() {
        let text = token.text(source);
        let previous = index.checked_sub(1).map(|position| &tokens[position]);
        let next = tokens.get(index + 1);

        match token.kind {
            TokenKind::Punct if matches!(text, "==" | "!=") => {
                record_line(lines, hits, RULE_LOOSE_EQUALITY, token.line);
            }
            TokenKind::Word => match text {
                "debugger" => {
                    let previous_property = previous.is_some_and(|previous| {
                        previous.kind == TokenKind::Punct
                            && matches!(previous.text(source), "." | "?." | "#")
                    });
                    let member_or_key = next.is_some_and(|next| {
                        next.kind == TokenKind::Punct
                            && matches!(next.text(source), ":" | "(" | "=" | "?" | "!")
                    });
                    if !previous_property && !member_or_key {
                        record_line(lines, hits, RULE_DEBUGGER, token.line);
                    }
                }
                "console" => {
                    let dot = next.is_some_and(|next| {
                        next.kind == TokenKind::Punct && matches!(next.text(source), "." | "?.")
                    });
                    if dot {
                        let property = tokens.get(index + 2);
                        if property.is_some_and(|property| property.kind == TokenKind::Word) {
                            hit_tokens(hits, RULE_CONSOLE, &[index, index + 2, index + 1]);
                        }
                    }
                }
                "var" => {
                    let previous_property = previous.is_some_and(|previous| {
                        previous.kind == TokenKind::Punct
                            && matches!(previous.text(source), "." | "?." | "#")
                    });
                    let declares = next.is_some_and(|next| {
                        next.kind == TokenKind::Word
                            || (next.kind == TokenKind::Punct
                                && matches!(next.text(source), "[" | "{"))
                    });
                    if !previous_property && declares {
                        record_line(lines, hits, RULE_VAR, token.line);
                    }
                }
                "eval" => {
                    let previous_property = previous.is_some_and(|previous| {
                        previous.kind == TokenKind::Punct
                            && matches!(previous.text(source), "." | "?." | "#")
                    });
                    if !previous_property {
                        let open = next
                            .filter(|next| next.text(source) == "(")
                            .map(|_| index + 1);
                        let optional_open = next
                            .filter(|next| {
                                next.kind == TokenKind::Punct && next.text(source) == "?."
                            })
                            .and_then(|_| tokens.get(index + 2))
                            .filter(|after| {
                                after.kind == TokenKind::Punct && after.text(source) == "("
                            })
                            .map(|_| index + 2);
                        if let Some(open) = open.or(optional_open) {
                            hit_tokens(hits, RULE_EVAL, &[index, open]);
                        }
                    }
                }
                "new" => {
                    let function = tokens.get(index + 1).filter(|next| {
                        next.kind == TokenKind::Word && next.text(source) == "Function"
                    });
                    let open = tokens
                        .get(index + 2)
                        .filter(|next| next.kind == TokenKind::Punct && next.text(source) == "(");
                    if function.is_some() && open.is_some() {
                        hit_tokens(hits, RULE_EVAL, &[index, index + 1, index + 2]);
                    }
                }
                "any" if is_ts => {
                    let previous_property = previous.is_some_and(|previous| {
                        previous.kind == TokenKind::Punct
                            && matches!(previous.text(source), "." | "?." | "#")
                    });
                    let key_or_binding = next.is_some_and(|next| {
                        next.kind == TokenKind::Punct && next.text(source) == ":"
                    });
                    if !previous_property && !key_or_binding {
                        let typeish = match previous {
                            Some(previous) if previous.kind == TokenKind::Punct => matches!(
                                previous.text(source),
                                "=" | ":" | "(" | "<" | "," | "|" | "&" | "["
                            ),
                            Some(previous) if previous.kind == TokenKind::Word => {
                                matches!(previous.text(source), "as" | "is" | "extends" | "keyof")
                            }
                            _ => false,
                        };
                        if typeish {
                            record_line(lines, hits, RULE_TS_ANY, token.line);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}
