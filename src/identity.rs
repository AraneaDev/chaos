//! What a mutant is known by when the code around it moves: no line numbers, only the names and
//! the text of the code itself.

use crate::audit::AuditError;
use crate::mutant::{Mutant, Mutator, Place, Span};
use crate::project::Language;
use crate::stack::on_stack;
use crate::{php, python, rust, typescript};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::ops::RangeInclusive;
use std::path::Path;

/// Moving code or reformatting it keeps the key, changing the statement does not.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MutantKey {
    pub function: String,
    /// The innermost statement around the change, without layout. Of a compound statement only
    /// the header.
    pub statement: String,
    pub mutator: Mutator,
    /// Without layout.
    pub original: String,
    /// Without layout.
    pub replacement: String,
    /// From 1, in the order of the file, among the equal ones in this function.
    pub occurrence: u32,
    /// How many equal ones there are. Another number means another key: when one of two equal
    /// ones is gone, nobody knows which of them the other was.
    pub of: u32,
}

/// One for each mutant, in the same order. `mutants` are all that were found in `source`, because
/// equal ones are counted, and `path` is its file, which says how it is read.
pub fn keys(
    source: &str,
    path: &Path,
    language: Language,
    mutants: &[Mutant],
) -> Result<Vec<MutantKey>, AuditError> {
    let keys = match language {
        Language::Python => on_stack(python::parse::STACK_BYTES, || {
            let mut code = python::statements::read(source)?;
            Some(keys_in(
                source,
                &mut code,
                mutants,
                &python::statements::pieces_of,
            ))
        }),
        Language::TypeScript => on_stack(typescript::parse::STACK_BYTES, || {
            let mut code = typescript::statements::read(source, path)?;
            let pieces_of = &|code: &str| typescript::statements::pieces_of(code, path);
            Some(keys_in(source, &mut code, mutants, pieces_of))
        }),
        Language::Php => on_stack(php::parse::STACK_BYTES, || {
            let mut code = php::statements::read(source)?;
            Some(keys_in(
                source,
                &mut code,
                mutants,
                &php::statements::pieces_of,
            ))
        }),
        Language::Rust => on_stack(rust::parse::STACK_BYTES, || {
            let mut code = rust::statements::read(source)?;
            let pieces_of = &rust::statements::pieces_of;
            Some(keys_in(source, &mut code, mutants, pieces_of))
        }),
    };
    keys?.ok_or_else(|| AuditError::Internal("the file cannot be read again".to_string()))
}

/// Each mutant by its key. `mutants` as for `keys`.
pub(crate) fn by_key<'a>(
    source: &str,
    path: &Path,
    language: Language,
    mutants: &'a [Mutant],
) -> Result<HashMap<MutantKey, &'a Mutant>, AuditError> {
    let made = keys(source, path, language, mutants)?;
    Ok(made.into_iter().zip(mutants).collect())
}

/// Which mutants an audit tests. Every other one gets a switch and is not tested. `None` is no
/// limit, and with both a mutant has to be in both.
#[derive(Debug, Clone, Default)]
pub struct Subset {
    /// A mutant belongs to the line that it starts on.
    pub lines: Option<Vec<RangeInclusive<u32>>>,
    /// Lines that changed. A mutant is in them when any line from its start to its end is, so
    /// a change on the second line of a statement tests the operator on its first.
    pub changed: Option<Vec<RangeInclusive<u32>>>,
    pub only: Option<BTreeSet<MutantKey>>,
    /// Set aside in `.chaos/ignored.json`: never tested, also when the rest selects them.
    pub ignored: BTreeSet<MutantKey>,
}

impl Subset {
    /// Whether the lines select the code at `span` of `source`, which starts on `line`.
    pub fn has_place(&self, source: &str, line: u32, span: &Span) -> bool {
        let in_lines = (self.lines.as_ref())
            .is_none_or(|lines| lines.iter().any(|range| range.contains(&line)));
        in_lines
            && self.changed.as_ref().is_none_or(|changed| {
                // A line end that closes the span is not one more line of it.
                let bytes = source.as_bytes();
                let inside = bytes.get(span.start..span.end.max(span.start + 1) - 1);
                let ends = inside.map_or(0, |b| b.iter().filter(|b| **b == b'\n').count());
                let last = line.saturating_add(u32::try_from(ends).unwrap_or(u32::MAX));
                changed
                    .iter()
                    .any(|range| *range.start() <= last && line <= *range.end())
            })
    }

    /// Those of `mutants` that are selected. `mutants` as for `keys`.
    pub fn choose(
        &self,
        source: &str,
        path: &Path,
        language: Language,
        mutants: &[Mutant],
    ) -> Result<Vec<Mutant>, AuditError> {
        Ok(self.split(source, path, language, mutants)?.chosen)
    }

    /// Those to test, and those that would be but are ignored. `mutants` as for `keys`.
    pub fn split(
        &self,
        source: &str,
        path: &Path,
        language: Language,
        mutants: &[Mutant],
    ) -> Result<Split, AuditError> {
        let selected = |m: &Mutant| self.has_place(source, m.line, &m.span);
        let in_lines = mutants.iter().filter(|m| selected(m));
        if self.only.is_none() && self.ignored.is_empty() {
            let chosen = in_lines.cloned().collect();
            let ignored = Vec::new();
            return Ok(Split { chosen, ignored });
        }
        let (mut chosen, mut ignored) = (Vec::new(), Vec::new());
        for (mutant, key) in mutants.iter().zip(keys(source, path, language, mutants)?) {
            let only = self.only.as_ref();
            if !selected(mutant) || only.is_some_and(|only| !only.contains(&key)) {
                continue;
            }
            if self.ignored.contains(&key) {
                ignored.push((mutant.clone(), key));
            } else {
                chosen.push(mutant.clone());
            }
        }
        Ok(Split { chosen, ignored })
    }
}

/// What a `Subset` makes of the mutants of a file.
#[derive(Debug, Clone, Default)]
pub struct Split {
    pub chosen: Vec<Mutant>,
    /// With their keys.
    pub ignored: Vec<(Mutant, MutantKey)>,
}

/// What a file is made of, as far as keys need it.
#[derive(Debug, Default)]
pub(crate) struct Code {
    /// One around another comes first.
    pub statements: Vec<Statement>,
    /// Also the ones inside another. What is in none of them is layout.
    pub pieces: Vec<Piece>,
}

#[derive(Debug)]
pub(crate) struct Statement {
    /// Where the mutants are that can belong to it.
    pub inside: Span,
    /// Its text: the header when it has a body.
    pub text: Span,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Piece {
    pub span: Span,
    pub kind: Kind,
}

/// The first three mark a place and have no text of their own. They are in the order in which they
/// count when they are at the same place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// The end of a simple statement or of a member, whatever is written there.
    End,
    /// The end of a block that only its indent shows.
    Dedent,
    /// The start of one.
    Indent,
    /// One token of the code.
    Token,
    /// A comma before a closing bracket that has a meaning: it makes a tuple.
    Comma,
    /// The `>` after a list of types, which is a bracket and no operator.
    CloseTypes,
    /// A text, a template or a regular expression, in which every character counts.
    Literal,
    /// Text between the tags of JSX.
    JsxText,
    /// Statements or members that are no part of the statement around them.
    Body,
}

/// By place, and outer before inner, as `without_layout` needs them.
fn sort(pieces: &mut [Piece]) {
    pieces.sort_by_key(|Piece { span, kind }| {
        let mark = (*kind <= Kind::Indent).then_some(*kind);
        (span.start, mark.is_none(), mark, Reverse(span.end))
    });
}

/// The operators of the languages that begin with another one.
const OPERATORS: [&str; 48] = [
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "//=", "=>",
    "++", "--", "**", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "<<", ">>", "//", "+=", "-=",
    "*=", "/=", "%=", "&=", "|=", "^=", "@=", ":=", "->", "<", ">", "=", "+", "-", "*", "/", "&",
    "|", "!",
];

/// How many bytes the operator that `code` starts with has. Every other character is one of its
/// own.
pub(crate) fn operator(code: &str) -> usize {
    let is_it = |operator: &&&str| {
        // `a?.5:1` has a number.
        let is_number = || code[2..].starts_with(|c: char| c.is_ascii_digit());
        code.starts_with(**operator) && !(**operator == "?." && is_number())
    };
    let one = || code.chars().next().map_or(0, char::len_utf8);
    OPERATORS.iter().find(is_it).map_or_else(one, |o| o.len())
}

pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '\\')
}

/// Adds the tokens of the code that is not in `closed`.
pub(crate) fn tokens(source: &str, mut closed: Vec<Span>, pieces: &mut Vec<Piece>) {
    closed.sort_by_key(|span| span.start);
    let end = Span {
        start: source.len(),
        end: source.len(),
    };
    let mut at = 0;
    for closed in closed.into_iter().chain([end]) {
        while at < closed.start {
            let code = &source[at..closed.start];
            let first = code.chars().next().unwrap_or_default();
            let length = if is_word(first) {
                code.find(|c| !is_word(c)).unwrap_or(code.len())
            } else if first.is_whitespace() || first == '\u{feff}' {
                at += first.len_utf8();
                continue;
            } else {
                operator(code)
            };
            let span = Span {
                start: at,
                end: at + length,
            };
            let kind = Kind::Token;
            pieces.push(Piece { span, kind });
            at = span.end;
        }
        at = at.max(closed.end);
    }
}

/// The pieces of some code that does not have to be valid on its own: with the first of `around`
/// that makes it valid before and after it. When none does it has only tokens.
pub(crate) fn pieces_in(
    code: &str,
    around: &[(&str, &str)],
    read: &dyn Fn(&str) -> Option<Code>,
) -> Vec<Piece> {
    let read_in = |(before, after): &(&str, &str)| {
        let mut pieces = read(&format!("{before}{code}{after}"))?.pieces;
        let all = before.len()..before.len() + code.len();
        pieces.retain(|piece| all.contains(&piece.span.start));
        for piece in &mut pieces {
            piece.span.start -= all.start;
            piece.span.end -= all.start;
        }
        Some(pieces)
    };
    around.iter().find_map(read_in).unwrap_or_else(|| {
        let mut pieces = Vec::new();
        tokens(code, Vec::new(), &mut pieces);
        pieces
    })
}

/// `pieces_of` gives the pieces of a replacement, which can be no valid code.
fn keys_in(
    source: &str,
    code: &mut Code,
    mutants: &[Mutant],
    pieces_of: &dyn Fn(&str) -> Vec<Piece>,
) -> Vec<MutantKey> {
    let Code { statements, pieces } = code;
    statements.sort_by_key(|s| (s.inside.start, Reverse(s.inside.end)));
    sort(pieces);
    let mut order: Vec<usize> = (0..mutants.len()).collect();
    order.sort_by_key(|&index| mutants[index].span.start);

    let around = statements_around(statements, mutants, &order);
    // A statement can be long and have many mutants.
    let mut texts: Vec<Option<String>> = vec![None; statements.len()];
    let mut text_of = |index: usize| -> String {
        let text = texts[index].get_or_insert_with(|| {
            let text = statements[index].text;
            shortened(without_layout(source, text, pieces, true))
        });
        text.clone()
    };
    let mut keys: Vec<MutantKey> = (mutants.iter().zip(around))
        .map(|(mutant, statement)| MutantKey {
            function: mutant.function.clone(),
            statement: statement.map_or_else(String::new, &mut text_of),
            mutator: mutant.mutator,
            original: shortened(without_layout(source, mutant.span, pieces, false)),
            replacement: shortened(replacement_of(mutant, pieces_of)),
            occurrence: 0,
            of: 0,
        })
        .collect();

    let mut counts: HashMap<MutantKey, u32> = HashMap::new();
    let mut occurrences = vec![0; keys.len()];
    for &index in &order {
        let count = counts.entry(keys[index].clone()).or_default();
        *count += 1;
        occurrences[index] = *count;
    }
    for (key, occurrence) in keys.iter_mut().zip(occurrences) {
        key.of = counts[key];
        key.occurrence = occurrence;
    }
    keys
}

/// For each mutant the innermost statement around it. `order` has the mutants by where they start.
fn statements_around(
    statements: &[Statement],
    mutants: &[Mutant],
    order: &[usize],
) -> Vec<Option<usize>> {
    let mut around = vec![None; mutants.len()];
    // The statements that have started and not ended, the innermost last.
    let mut open: Vec<usize> = Vec::new();
    let mut next = 0;
    for &index in order {
        let span = mutants[index].span;
        let is_body = matches!(mutants[index].place, Place::FunctionBody { .. });
        let close = |open: &mut Vec<usize>, at: usize| {
            while open.last().is_some_and(|&s| statements[s].inside.end <= at) {
                open.pop();
            }
        };
        while statements
            .get(next)
            .is_some_and(|s| s.inside.start <= span.start)
        {
            close(&mut open, statements[next].inside.start);
            open.push(next);
            next += 1;
        }
        close(&mut open, span.start);
        // A body of one statement takes the same place as that statement.
        let has = |&&s: &&usize| {
            let inside = statements[s].inside;
            inside.start <= span.start && span.end <= inside.end && !(is_body && inside == span)
        };
        around[index] = open.iter().rev().find(has).copied();
    }
    around
}

fn replacement_of(mutant: &Mutant, pieces_of: &dyn Fn(&str) -> Vec<Piece>) -> String {
    let mut text = mutant.replacement.as_str();
    // The word is not code, and with the space the key can be read.
    let word = match mutant.place {
        Place::Pattern { .. } => "without ",
        _ => "",
    };
    text = text.strip_prefix(word).unwrap_or(text);
    let mut pieces = pieces_of(text);
    sort(&mut pieces);
    let all = Span {
        start: 0,
        end: text.len(),
    };
    let out = without_layout(text, all, &pieces, false);
    // An empty statement has no text.
    if out.is_empty() {
        return text.trim().to_string();
    }
    format!("{word}{out}")
}

/// The tokens in `span`, so that code which is read as other tokens or has another structure has
/// another text. There is a space only where two tokens would be read as another one without it.
/// Every simple statement ends in one `;`, but not the last thing in `span`. A comma before a
/// closing bracket is left out. Where only the indent shows a block, it is between `>` and `<`,
/// which no statement starts with. With `header`, the bodies are left out.
fn without_layout(source: &str, span: Span, pieces: &[Piece], header: bool) -> String {
    let mut out = Compact::default();
    let mut next = pieces.partition_point(|piece| piece.span.start < span.start);
    while let Some(&Piece { span: piece, kind }) = pieces.get(next) {
        if piece.start >= span.end {
            break;
        }
        next += 1;
        if kind == Kind::Body {
            if header && piece != span && piece.end <= span.end {
                out.operator = "";
                // With the end of a statement that is the body.
                next += pieces[next..].partition_point(|inner| {
                    let is_end = inner.kind == Kind::End && inner.span.start == piece.end;
                    inner.span.start < piece.end || is_end
                });
            }
            continue;
        }
        let text = &source[piece.start..piece.end];
        match kind {
            Kind::End => out.end(),
            Kind::Dedent => out.dedent(),
            Kind::Indent => out.indent(),
            Kind::Token if text == "," => out.comma(),
            Kind::Token => out.token(text, &source[piece.start..]),
            Kind::CloseTypes => {
                out.drop_comma();
                out.token(text, text);
            }
            Kind::Comma => out.keep(text),
            Kind::Literal => out.literal(text),
            Kind::JsxText => out.keep(&jsx_text(text)),
            Kind::Body => {}
        }
        if kind == Kind::Literal {
            next += pieces[next..].partition_point(|inner| inner.span.start < piece.end);
        }
    }
    out.finish()
}

/// As JSX reads it: without what stands around the line ends, and a space between two lines.
fn jsx_text(text: &str) -> String {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\r');
    let last = text.split('\n').count() - 1;
    let lines = text.split('\n').enumerate().map(|(number, line)| {
        let line = if number > 0 {
            line.trim_start_matches(is_space)
        } else {
            line
        };
        if number < last {
            line.trim_end_matches(is_space)
        } else {
            line
        }
    });
    let lines: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
    lines.join(" ")
}

#[derive(Default)]
struct Compact<'a> {
    text: String,
    /// What `text` ends with when that is a token which is no word.
    operator: &'a str,
    /// What comes next when it turns out to have a meaning.
    pending: Pending,
    /// Blocks that have ended since the last token.
    dedents: usize,
    /// `text` ends with a literal.
    literal: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Pending {
    #[default]
    Nothing,
    Comma,
    End,
}

impl<'a> Compact<'a> {
    /// `after` is the code from this token on.
    fn token(&mut self, text: &'a str, after: &str) {
        if matches!(text, ")" | "]" | "}") {
            self.drop_comma();
        }
        self.settle();
        self.apart(text);
        if !self.operator.is_empty() {
            // Enough for the rest of the longest operator.
            let after: String = after.chars().take(5).collect();
            if operator(&format!("{}{after}", self.operator)) > self.operator.len() {
                self.text.push(' ');
            }
        }
        self.text.push_str(text);
        self.operator = if text.contains(is_word) { "" } else { text };
    }

    /// A comma before a closing bracket says nothing.
    fn drop_comma(&mut self) {
        if self.pending == Pending::Comma {
            self.pending = Pending::Nothing;
        }
    }

    fn comma(&mut self) {
        // In `[,]` and `[a,,]` each comma is an element that is not there.
        let is_hole = self.pending == Pending::Comma || self.text.ends_with(['[', ',']);
        self.settle();
        if is_hole {
            self.keep(",");
        } else {
            self.pending = Pending::Comma;
        }
    }

    fn literal(&mut self, text: &str) {
        self.settle();
        if self.literal {
            self.text.push(' ');
        }
        self.apart(text);
        self.text.push_str(text);
        self.operator = "";
        self.literal = true;
    }

    /// Something that stays as it is.
    fn keep(&mut self, text: &str) {
        self.settle();
        self.text.push_str(text);
        self.operator = "";
        self.literal = false;
    }

    fn end(&mut self) {
        // Also at the start of the span, where it is that of the statement before.
        if !self.text.is_empty() {
            self.settle();
            self.pending = Pending::End;
        }
    }

    fn indent(&mut self) {
        if !self.text.is_empty() {
            self.keep(">");
        }
    }

    fn dedent(&mut self) {
        if !self.text.is_empty() {
            self.dedents += 1;
        }
    }

    /// Writes what is pending, now that something comes after it.
    fn settle(&mut self) {
        let sign = match std::mem::take(&mut self.pending) {
            Pending::Nothing => "",
            Pending::Comma => ",",
            Pending::End => ";",
        };
        let dedents = std::mem::take(&mut self.dedents);
        if sign.is_empty() && dedents == 0 {
            return;
        }
        self.text.push_str(sign);
        self.text.extend(std::iter::repeat_n('<', dedents));
        self.operator = "";
        self.literal = false;
    }

    /// Puts a space between two words.
    fn apart(&mut self, next: &str) {
        if next.starts_with(is_word) && self.text.ends_with(is_word) {
            self.text.push(' ');
        }
        self.literal = false;
    }

    fn finish(mut self) -> String {
        if self.pending == Pending::Comma {
            self.settle();
        }
        self.text
    }
}

/// How many characters a text in a key can have, and how many stay of a longer one.
const MAX_TEXT: usize = 200;
const BEGINNING: usize = 120;

/// A longer text ends with a digest of all of it.
fn shortened(text: String) -> String {
    if text.len() <= MAX_TEXT || text.chars().count() <= MAX_TEXT {
        return text;
    }
    let digest = Sha256::digest(text.as_bytes());
    let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let beginning: String = text.chars().take(BEGINNING).collect();
    format!("{beginning} ... sha256:{digest}")
}

#[cfg(test)]
mod tests;
