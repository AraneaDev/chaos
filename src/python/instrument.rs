//! Writes every mutant into one copy of the source, each behind a runtime switch.
//!
//! The syntax tree is only used to find positions. The output is the source text itself
//! with text inserted, so formatting, comments and unusual syntax survive.

use super::compiler::Compiler;
use super::find::is_string_statement;
use super::parse::{NoStack, is_broken, on_big_stack};
use crate::mutant::{Mutant, Mutator, Place, Span};
use ruff_python_ast::token::{Token, TokenKind, Tokens};
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, InterpolatedStringElement, Stmt, StringFlags};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrumented {
    pub source: String,
    /// `line_map[i]` is the original line of new line `i + 1`. Lines are counted the way
    /// Python does, so a lone carriage return ends one too.
    pub line_map: Vec<u32>,
    /// Mutants that are not in `source`, in id order. They must be counted as skipped.
    pub left_out: Vec<LeftOut>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub id: u32,
    pub reason: &'static str,
}

const TEMPLATE_STRING: &str = "inside a template string, which keeps its source text";
const OLD_F_STRING: &str = "cannot be written inside an f-string before Python 3.12";
const TOO_DEEP: &str = "nested too deeply for Python";
/// The only reason that is a fault of Chaos itself, so the text of a report names it.
pub(crate) const NOT_VALID: &str = "its change is not valid Python here";

/// Python refuses more than 200 open brackets. The rest is room for guards, which add one.
const MAX_BRACKETS: usize = 190;
/// What a switch puts around the original: its own parentheses and the original's.
const SWITCH_BRACKETS: usize = 2;

/// Puts `mutants` into `source`. Both must come from the same `find_mutants` call.
///
/// All mutants share one file, so one that breaks it would cost the whole audit. The result is
/// therefore parsed again, and a mutant without which it is valid is left out.
///
/// Gives an error when no thread with enough stack for the work can be made.
///
/// # Panics
///
/// When `source` is not valid Python, which `find_mutants` would have refused.
pub fn instrument(
    source: &str,
    mutants: &[Mutant],
    token: &str,
    runtime_dir: &Path,
) -> Result<Instrumented, NoStack> {
    on_big_stack(|| {
        let written = write(source, mutants, &[], token, runtime_dir);
        leave_out_broken(written, mutants, |left_out| {
            write(source, mutants, left_out, token, runtime_dir)
        })
    })
}

/// The same, and then also has the interpreter of the project compile the result: that knows
/// rules that the parser does not, and those of its own version.
pub fn instrument_for(
    compiler: Option<Compiler>,
    source: &str,
    mutants: &[Mutant],
    token: &str,
    runtime_dir: &Path,
) -> Result<Instrumented, NoStack> {
    let written = instrument(source, mutants, token, runtime_dir)?;
    let Some(mut compiler) = compiler else {
        return Ok(written);
    };
    // When it does not take the original either, no mutant is to blame.
    if compiler.accepts(&written.source) || !compiler.accepts(source) {
        return Ok(written);
    }
    on_big_stack(|| {
        leave_out(
            written,
            mutants,
            |left_out| write(source, mutants, left_out, token, runtime_dir),
            |text| compiler.accepts(text),
        )
    })
}

/// Writes the file once more, for another copy of the project, without what was left out of
/// the first one.
pub fn instrument_again(
    source: &str,
    mutants: &[Mutant],
    left_out: &[LeftOut],
    token: &str,
    runtime_dir: &Path,
) -> Result<Instrumented, NoStack> {
    on_big_stack(|| write(source, mutants, left_out, token, runtime_dir))
}

fn leave_out_broken(
    written: Instrumented,
    mutants: &[Mutant],
    write: impl Fn(&[LeftOut]) -> Instrumented,
) -> Instrumented {
    if !is_broken(&written.source) {
        return written;
    }
    leave_out(written, mutants, write, |text| !is_broken(text))
}

/// Leaves out the mutants that make `written` not valid. They are put in by halves, so a few
/// bad ones among many are found in a few steps, and what is in the file is valid all along.
fn leave_out(
    written: Instrumented,
    mutants: &[Mutant],
    write: impl Fn(&[LeftOut]) -> Instrumented,
    mut valid: impl FnMut(&str) -> bool,
) -> Instrumented {
    let known: HashSet<u32> = written.left_out.iter().map(|l| l.id).collect();
    let ids: Vec<u32> = (mutants.iter().map(|m| m.id))
        .filter(|id| !known.contains(id))
        .collect();
    let without = |out: &HashSet<u32>| {
        let new = ids.iter().filter(|id| out.contains(id));
        let mut left_out = written.left_out.clone();
        left_out.extend(new.map(|&id| LeftOut {
            id,
            reason: NOT_VALID,
        }));
        left_out.sort_by_key(|l| l.id);
        write(&left_out)
    };
    let mut out: HashSet<u32> = ids.iter().copied().collect();
    let mut best = without(&out);
    if !valid(&best.source) {
        return written;
    }
    let mut to_try = vec![&ids[..]];
    while let Some(part) = to_try.pop() {
        let fewer: HashSet<u32> = (out.iter().copied())
            .filter(|id| !part.contains(id))
            .collect();
        let result = without(&fewer);
        if valid(&result.source) {
            (out, best) = (fewer, result);
        } else if part.len() > 1 {
            let (first, second) = part.split_at(part.len() / 2);
            to_try.extend([second, first]);
        }
    }
    best
}

/// Writes the file with every mutant that is not in `left_out` and that can be written.
fn write(
    source: &str,
    mutants: &[Mutant],
    left_out: &[LeftOut],
    token: &str,
    runtime_dir: &Path,
) -> Instrumented {
    let parsed = crate::python::parse::parse(source).expect("find_mutants has parsed this source");
    let out: HashSet<u32> = left_out.iter().map(|l| l.id).collect();
    let mutants: Vec<&Mutant> = mutants.iter().filter(|m| !out.contains(&m.id)).collect();
    let (chains, unwritten) = expression_chains(source, &mutants, parsed.suite(), parsed.tokens());
    let mut left_out = [left_out, &unwritten].concat();
    left_out.sort_by_key(|l| l.id);

    let header = format!(
        "import sys as _chaos_sys; _chaos_sys.path.append({})\n\
         import chaos_runtime as _chaos_rt; _chaos_rt.begin({}, __file__)\n",
        python_literal(runtime_dir.as_os_str().as_encoded_bytes()),
        python_literal(token.as_bytes()),
    );
    let mut edits = vec![header_edit(source, parsed.suite(), parsed.tokens(), header)];
    let changed = mutants.iter().filter_map(|m| match m.place {
        Place::Statement { statement } => Some(statement.start),
        Place::FunctionBody { insert_at } => Some(insert_at),
        _ => None,
    });
    let split = SharedLines::split(source, parsed.suite(), parsed.tokens(), changed.collect());
    edits.extend(split.iter().map(|(&at, indent)| Edit {
        span: Span { start: at, end: at },
        layer: Layer::OwnLine,
        open: vec![format!("\n{indent}")],
        close: Vec::new(),
    }));
    let indent = |at: usize| match split.get(&at) {
        Some(indent) => indent,
        None => indentation(source, at),
    };
    edits.extend(mutants.iter().filter_map(|&m| statement_edit(m, indent)));
    edits.extend(chains.into_iter().map(|(span, chain)| switch(span, &chain)));
    edits.sort_by_key(|e| (e.span.start, e.layer, Reverse(e.span.end)));

    let mut writer = Writer::new(source);
    writer.apply(&edits);
    writer.finish_line();
    writer.insert(
        &format!("_chaos_rt.end({})\n", python_literal(token.as_bytes())),
        0,
    );
    Instrumented {
        source: writer.out,
        line_map: writer.line_map,
        left_out,
    }
}

/// Text to put around a span. Pieces of `open` are written one after the other.
struct Edit {
    span: Span,
    layer: Layer,
    open: Vec<String>,
    close: Vec<String>,
}

/// The order of edits that start at the same offset, outermost first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Header,
    OwnLine,
    FunctionBody,
    Assignment,
    Guard,
    Expression,
}

type Chains<'a> = Vec<(Span, Vec<&'a Mutant>)>;

/// Groups the expression mutants by span, outer before inner, without the ones that
/// cannot be written.
fn expression_chains<'a>(
    source: &str,
    mutants: &[&'a Mutant],
    suite: &[Stmt],
    tokens: &Tokens,
) -> (Chains<'a>, Vec<LeftOut>) {
    let mut by_span: BTreeMap<(usize, Reverse<usize>), Vec<&Mutant>> = BTreeMap::new();
    for &m in mutants.iter().filter(|m| m.place == Place::Expression) {
        let key = (m.span.start, Reverse(m.span.end));
        by_span.entry(key).or_default().push(m);
    }
    let mut fields = Fields::default();
    fields.visit_body(suite);
    let brackets = Brackets::new(tokens);

    let mut chains = Vec::new();
    let mut left_out = Vec::new();
    // Where the switches around the current span end.
    let mut around: Vec<usize> = Vec::new();
    for ((start, Reverse(end)), mut chain) in by_span {
        let span = Span { start, end };
        while around.last().is_some_and(|&outer| outer <= start) {
            around.pop();
        }
        let switches = SWITCH_BRACKETS * (around.len() + 1);
        let too_deep = brackets.deepest(span) + switches > MAX_BRACKETS;
        chain.retain(|m| {
            let reason = if too_deep {
                Some(TOO_DEEP)
            } else {
                fields.objection(source, m)
            };
            left_out.extend(reason.map(|reason| LeftOut { id: m.id, reason }));
            reason.is_none()
        });
        if !chain.is_empty() {
            chain.sort_by_key(|m| m.id);
            around.push(end);
            chains.push((span, chain));
        }
    }
    left_out.sort_by_key(|l| l.id);
    (chains, left_out)
}

/// Puts the original first, behind one question about all mutants of the span. So code
/// without an active mutant asks once, and switches inside the original are not nested in
/// every alternative.
fn switch(span: Span, chain: &[&Mutant]) -> Edit {
    let ids = |m: Option<&&Mutant>| m.map_or(0, |m| m.id);
    let mut close = vec![format!(
        ") if _chaos_rt.none({}, {}) else ",
        ids(chain.first()),
        ids(chain.last())
    )];
    for (index, m) in chain.iter().enumerate() {
        close.push(if m.mutator == Mutator::Call {
            m.code().to_string()
        } else {
            format!("({})", m.code())
        });
        if index + 1 < chain.len() {
            close.push(format!(" if _chaos_rt.on({}) else ", m.id));
        }
    }
    close.push(")".to_string());
    Edit {
        span,
        layer: Layer::Expression,
        open: vec!["((".to_string()],
        close,
    }
}

/// Finds the lines that have to be split, since the switch around a statement needs lines of
/// its own. Only text is added: Python takes the `;` that then ends a line.
struct SharedLines<'a> {
    source: &'a str,
    tokens: &'a Tokens,
    /// Where the statements start that change.
    changed: HashSet<usize>,
    /// Where a line has to start, with its indentation.
    split: HashMap<usize, String>,
}

impl<'a> SharedLines<'a> {
    fn split(
        source: &'a str,
        suite: &'a [Stmt],
        tokens: &'a Tokens,
        changed: HashSet<usize>,
    ) -> HashMap<usize, String> {
        let mut lines = SharedLines {
            source,
            tokens,
            changed,
            split: HashMap::new(),
        };
        lines.visit_body(suite);
        lines.split
    }

    /// The code before `at` on its logical line, the nearest token first.
    fn before(&self, at: usize) -> impl Iterator<Item = &'a Token> {
        let before = self.tokens.before(TextSize::try_from(at).unwrap());
        (before.iter().rev())
            .take_while(|t| {
                !matches!(
                    t.kind(),
                    TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
                )
            })
            .filter(|t| !matches!(t.kind(), TokenKind::Comment | TokenKind::NonLogicalNewline))
    }
}

impl<'a> Visitor<'a> for SharedLines<'a> {
    fn visit_body(&mut self, body: &'a [Stmt]) {
        let starts: Vec<usize> = body.iter().map(|s| s.start().to_usize()).collect();
        let shares = |_: &usize, at: &usize| self.before(*at).next().is_some();
        let lines: Vec<&[usize]> = starts.chunk_by(shares).collect();
        for line in lines {
            // The body of a compound statement can be on the line of its header.
            let header = self.before(line[0]).last();
            let after_header = header.is_some();
            let alone = line.len() == 1 && !after_header;
            if alone || !line.iter().any(|at| self.changed.contains(at)) {
                continue;
            }
            let line_start = header.map_or(line[0], |t| t.start().to_usize());
            let mut indent = indentation(self.source, line_start).to_string();
            if after_header {
                indent.push(' ');
            }
            let moved = &line[usize::from(!after_header)..];
            (self.split).extend(moved.iter().map(|&at| (at, indent.clone())));
        }
        visitor::walk_body(self, body);
    }

    // No statement is inside of an expression.
    fn visit_expr(&mut self, _: &'a ast::Expr) {}
}

/// The edit for a mutant that is not an expression. `indent` gives the indentation of the
/// statement that starts somewhere.
fn statement_edit<'a>(m: &Mutant, indent: impl Fn(usize) -> &'a str) -> Option<Edit> {
    let id = m.id;
    Some(match m.place {
        // Only PHP has the last three.
        Place::Expression
        | Place::CaseLabel { .. }
        | Place::CatchBody { .. }
        | Place::NullSafe { .. } => return None,
        Place::Statement { statement } => Edit {
            span: statement,
            layer: Layer::Assignment,
            open: vec![
                format!("if _chaos_rt.on({id}): "),
                m.code().to_string(),
                format!("\n{}else: ", indent(statement.start)),
            ],
            close: Vec::new(),
        },
        // No value: `return None` is a syntax error in an async generator.
        Place::FunctionBody { insert_at } => Edit {
            span: Span {
                start: insert_at,
                end: insert_at,
            },
            layer: Layer::FunctionBody,
            open: vec![format!(
                "if _chaos_rt.on({id}): return\n{}",
                indent(insert_at)
            )],
            close: Vec::new(),
        },
        Place::MatchCase {
            guard: Some(guard), ..
        } => Edit {
            span: guard,
            layer: Layer::Guard,
            open: vec![format!(" not _chaos_rt.on({id}) and (")],
            close: vec![")".to_string()],
        },
        Place::MatchCase { guard: None, colon } => Edit {
            span: Span {
                start: colon,
                end: colon,
            },
            layer: Layer::Guard,
            open: vec![format!(" if not _chaos_rt.on({id})")],
            close: Vec::new(),
        },
    })
}

/// The indentation of the statement that starts at `at`. When backslashes put it on a
/// later line than its indentation, Python takes the indentation of the first line.
fn indentation(source: &str, at: usize) -> &str {
    let blank = |c: char| matches!(c, ' ' | '\t' | '\x0c');
    let mut before = source[..at].trim_end_matches(blank);
    let mut end = at;
    while let Some(line) = before
        .strip_suffix("\r\n")
        .or_else(|| before.strip_suffix(['\n', '\r']))
        .and_then(|line| line.strip_suffix('\\'))
    {
        end = line.len();
        before = line.trim_end_matches(blank);
    }
    &source[before.len()..end]
}

/// Python wants the docstring and `from __future__` lines first, so the header goes
/// before the first statement after those.
fn header_edit(source: &str, suite: &[Stmt], tokens: &Tokens, header: String) -> Edit {
    let is_future = |stmt: &Stmt| {
        matches!(stmt, Stmt::ImportFrom(import)
            if import.level == 0 && import.module.as_deref() == Some("__future__"))
    };
    let first = match suite.iter().rposition(is_future) {
        Some(last) => last + 1,
        None => usize::from(suite.first().is_some_and(is_string_statement)),
    };
    let at = suite
        .get(first)
        .map_or(source.len(), |s| s.start().to_usize());
    let shares_line = match (first.checked_sub(1), suite.get(first)) {
        (Some(previous), Some(next)) => !tokens
            .in_range(TextRange::new(suite[previous].end(), next.start()))
            .iter()
            .any(|t| t.kind() == TokenKind::Newline),
        (_, None) => !at_line_start(source),
        _ => false,
    };
    let line_break = if shares_line { "\n" } else { "" };
    Edit {
        span: Span { start: at, end: at },
        layer: Layer::Header,
        open: vec![format!("{line_break}{header}")],
        close: Vec::new(),
    }
}

/// True when text added after `text` starts on a line of its own.
fn at_line_start(text: &str) -> bool {
    text.is_empty() || text == BOM || text.ends_with(['\n', '\r'])
}

/// A double-quoted Python string. Only ASCII, so that it means the same under any coding
/// comment. Bytes that are not UTF-8 become the surrogates Python uses for them in paths.
fn python_literal(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                ' '..='~' => out.push(c),
                _ => write!(out, "\\U{:08x}", c as u32).unwrap(),
            }
        }
        for byte in chunk.invalid() {
            write!(out, "\\udc{byte:02x}").unwrap();
        }
    }
    out.push('"');
    out
}

/// How many brackets are open after each bracket in the source.
struct Brackets(Vec<(usize, usize)>);

impl Brackets {
    fn new(tokens: &Tokens) -> Self {
        let mut open = 0usize;
        let mut depths = vec![(0, 0)];
        for token in tokens.iter() {
            match token.kind() {
                TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => open += 1,
                TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                    open = open.saturating_sub(1);
                }
                _ => continue,
            }
            depths.push((token.start().to_usize(), open));
        }
        Brackets(depths)
    }

    fn deepest(&self, span: Span) -> usize {
        // From the last bracket before the span, which tells the depth it starts at.
        let first = self.0.partition_point(|(at, _)| *at < span.start).max(1) - 1;
        self.0[first..]
            .iter()
            .take_while(|(at, _)| *at < span.end)
            .map(|(_, depth)| *depth)
            .max()
            .unwrap_or(0)
    }
}

/// The replacement fields of every f-string and template string.
#[derive(Default)]
struct Fields(Vec<Field>);

struct Field {
    span: Span,
    /// The quote of the string around it, or none for a template string.
    quote: Option<&'static str>,
}

impl Fields {
    fn add(&mut self, elements: &[InterpolatedStringElement], quote: Option<&'static str>) {
        for element in elements {
            if let InterpolatedStringElement::Interpolation(field) = element {
                self.0.push(Field {
                    span: Span {
                        start: field.start().to_usize(),
                        end: field.end().to_usize(),
                    },
                    quote,
                });
            }
        }
    }

    /// Why `m` cannot be written where it is, if a field around it forbids that.
    fn objection(&self, source: &str, m: &Mutant) -> Option<&'static str> {
        self.0
            .iter()
            .filter(|f| f.span.start <= m.span.start && m.span.end <= f.span.end)
            .find_map(|field| {
                let Some(quote) = field.quote else {
                    return Some(TEMPLATE_STRING);
                };
                let text = &source[field.span.start..field.span.end];
                // A field that already has one of these only runs on newer versions.
                let adds = |part: &str| m.code().contains(part) && !text.contains(part);
                let one_line = quote.len() == 1;
                (adds("\\") || adds("#") || adds(quote) || one_line && adds("\n"))
                    .then_some(OLD_F_STRING)
            })
    }
}

impl<'a> Visitor<'a> for Fields {
    fn visit_f_string(&mut self, string: &'a ast::FString) {
        self.add(&string.elements, Some(string.flags.quote_str()));
        visitor::walk_f_string(self, string);
    }
    fn visit_t_string(&mut self, string: &'a ast::TString) {
        self.add(&string.elements, None);
        visitor::walk_t_string(self, string);
    }
}

const BOM: &str = "\u{feff}";

/// Builds the new source from front to back and keeps the line map with it.
struct Writer<'a> {
    source: &'a str,
    out: String,
    line_map: Vec<u32>,
    /// How much of the source is written.
    at: usize,
    /// The original line of `at`.
    line: u32,
    /// The number of lines in the source. Text added after the last one belongs to it.
    last_line: u32,
    /// The original line of the new line being written. Original code decides it, and
    /// inserted text only when there is none: an error is nearly always in the former.
    from_source: Option<u32>,
    from_insert: Option<u32>,
}

impl<'a> Writer<'a> {
    fn new(source: &'a str) -> Self {
        Writer {
            source,
            out: String::new(),
            line_map: Vec::new(),
            // Python does not accept the mark in text that is already decoded, and it
            // means nothing in UTF-8.
            at: if source.starts_with(BOM) {
                BOM.len()
            } else {
                0
            },
            line: 1,
            last_line: split_lines(source).count().max(1) as u32,
            from_source: None,
            from_insert: None,
        }
    }

    /// Writes the whole source with `edits`, which are sorted outer before inner.
    fn apply(&mut self, edits: &[Edit]) {
        // With the line each one starts on.
        let mut open: Vec<(&Edit, u32)> = Vec::new();
        for edit in edits {
            while let Some((inner, line)) = open.pop_if(|(e, _)| e.span.end <= edit.span.start) {
                self.close(inner, line);
            }
            self.copy_until(edit.span.start);
            let more_lines = split_lines(&self.source[edit.span.start..edit.span.end])
                .filter(|(_, ends)| *ends)
                .count() as u32;
            for piece in &edit.open {
                self.insert(piece, more_lines);
            }
            open.push((edit, self.line));
        }
        while let Some((inner, line)) = open.pop() {
            self.close(inner, line);
        }
        self.copy_until(self.source.len());
    }

    /// Each piece stands for the same text of the span, which starts on `first_line`.
    fn close(&mut self, edit: &Edit, first_line: u32) {
        self.copy_until(edit.span.end);
        let more_lines = self.line - first_line;
        for piece in &edit.close {
            self.insert_at(first_line, piece, more_lines);
        }
    }

    fn copy_until(&mut self, end: usize) {
        let source = self.source;
        for (text, ends) in split_lines(&source[self.at..end]) {
            self.from_source = Some(self.line);
            self.out.push_str(text);
            if ends {
                self.end_line();
                self.line += 1;
            }
        }
        self.at = end;
    }

    /// Writes text that is not in the source. Its lines follow the original ones from
    /// here, at most `more_lines` further.
    fn insert(&mut self, text: &str, more_lines: u32) {
        self.insert_at(self.line, text, more_lines);
    }

    fn insert_at(&mut self, first_line: u32, text: &str, more_lines: u32) {
        for (index, (text, ends)) in split_lines(text).enumerate() {
            let line = (first_line + more_lines.min(index as u32)).min(self.last_line);
            // The last one wins: when an alternative ends and the next switch begins on one
            // new line, the code that runs is the latter. White space is not code.
            if self.from_insert.is_none() || !text.trim().is_empty() {
                self.from_insert = Some(line);
            }
            self.out.push_str(text);
            if ends {
                self.end_line();
            }
        }
    }

    /// Ends the line being written, if there is one.
    fn finish_line(&mut self) {
        if !at_line_start(&self.out) {
            self.insert("\n", 0);
        }
    }

    fn end_line(&mut self) {
        let line = self.from_source.take().or(self.from_insert);
        self.from_insert = None;
        self.line_map.extend(line);
    }
}

/// The lines of `text` with their line breaks, and whether each has one. These are the
/// breaks Python knows: `\n`, `\r\n` and `\r`.
fn split_lines(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let found = rest.find(['\n', '\r']);
        let end = match found {
            Some(at) if rest[at..].starts_with("\r\n") => at + 2,
            Some(at) => at + 1,
            None => rest.len(),
        };
        let (line, after) = rest.split_at(end);
        rest = after;
        Some((line, found.is_some()))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The file declares an encoding other than UTF-8.
    Unsupported { encoding: String },
    /// The file should be UTF-8 and is not.
    Invalid,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Unsupported { encoding } => {
                write!(
                    f,
                    "the file is encoded as {encoding}, only UTF-8 is supported"
                )
            }
            DecodeError::Invalid => write!(f, "the file is not valid UTF-8"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Reads a Python file as text. A file with only ASCII characters is accepted whatever
/// its coding comment says, because it reads the same as UTF-8.
pub fn decode_source(bytes: &[u8]) -> Result<String, DecodeError> {
    if let Some(encoding) = declared_encoding(bytes)
        && !bytes.is_ascii()
        && !is_utf8(&encoding)
    {
        return Err(DecodeError::Unsupported { encoding });
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::Invalid)
}

/// The encoding named in a comment on the first two lines, by the rules of PEP 263.
fn declared_encoding(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(BOM.as_bytes()).unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    for (line, _) in split_lines(&text).take(2) {
        let line = line.trim_matches([' ', '\t', '\x0c', '\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let comment = line.strip_prefix('#')?;
        let name = comment.match_indices("coding").find_map(|(at, word)| {
            let value = comment[at + word.len()..].strip_prefix([':', '='])?;
            let value = value.trim_start_matches([' ', '\t']);
            let end = value
                .find(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
                .unwrap_or(value.len());
            (end > 0).then(|| value[..end].to_string())
        });
        if name.is_some() {
            return name;
        }
    }
    None
}

fn is_utf8(encoding: &str) -> bool {
    let name = encoding.to_lowercase().replace('_', "-");
    matches!(name.as_str(), "utf-8" | "utf8" | "u8") || name.starts_with("utf-8-")
}
