//! What a mutant is known by when the code around it moves: no line numbers, only the names and
//! the text of the code itself.

use crate::audit::AuditError;
use crate::mutant::{Mutant, Mutator, Place, Span};
use crate::project::Language;
use crate::stack::on_stack;
use crate::{python, typescript};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::ops::RangeInclusive;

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
/// equal ones are counted.
pub fn keys(
    source: &str,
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
                &python::statements::fixed,
            ))
        }),
        Language::TypeScript => on_stack(typescript::parse::STACK_BYTES, || {
            let mut code = typescript::statements::read(source)?;
            let fixed = &typescript::statements::fixed;
            Some(keys_in(source, &mut code, mutants, fixed))
        }),
    };
    keys?.ok_or_else(|| AuditError::Internal("the file cannot be read again".to_string()))
}

/// Which mutants an audit tests. Every other one gets a switch and is not tested. `None` is no
/// limit, and with both a mutant has to be in both.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// A mutant belongs to the line that it starts on.
    pub lines: Option<Vec<RangeInclusive<u32>>>,
    pub only: Option<BTreeSet<MutantKey>>,
}

impl Selection {
    pub fn has_line(&self, line: u32) -> bool {
        (self.lines.as_ref()).is_none_or(|lines| lines.iter().any(|range| range.contains(&line)))
    }

    /// Those of `mutants` that are selected. `mutants` as for `keys`.
    pub fn choose(
        &self,
        source: &str,
        language: Language,
        mutants: &[Mutant],
    ) -> Result<Vec<Mutant>, AuditError> {
        let mut is_chosen: Vec<bool> = mutants.iter().map(|m| self.has_line(m.line)).collect();
        if let Some(only) = &self.only {
            for (chosen, key) in is_chosen.iter_mut().zip(keys(source, language, mutants)?) {
                *chosen &= only.contains(&key);
            }
        }
        let chosen = mutants.iter().zip(is_chosen).filter(|(_, chosen)| *chosen);
        Ok(chosen.map(|(mutant, _)| mutant.clone()).collect())
    }
}

/// What a file is made of, as far as keys need it.
#[derive(Debug, Default)]
pub(crate) struct Code {
    /// One around another comes first.
    pub statements: Vec<Statement>,
    /// Also the ones inside another.
    pub pieces: Vec<Piece>,
}

#[derive(Debug)]
pub(crate) struct Statement {
    /// Where the mutants are that can belong to it.
    pub inside: Span,
    /// Its text: the header when it has a body.
    pub text: Span,
}

/// A part of the source that is no usual code.
#[derive(Debug)]
pub(crate) struct Piece {
    pub span: Span,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Comment,
    /// A text, a template or a regular expression, in which every character counts.
    Literal,
    /// Statements or members that are no part of the statement around them.
    Body,
}

/// Outer before inner, as `without_layout` needs them.
fn sort(pieces: &mut [Piece]) {
    pieces.sort_by_key(|piece| (piece.span.start, Reverse(piece.span.end)));
}

/// `fixed` gives the comments and the literals of a replacement, which can be no valid code.
fn keys_in(
    source: &str,
    code: &mut Code,
    mutants: &[Mutant],
    fixed: &dyn Fn(&str) -> Vec<Piece>,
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
            replacement: shortened(replacement_of(mutant, fixed)),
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

fn replacement_of(mutant: &Mutant, fixed: &dyn Fn(&str) -> Vec<Piece>) -> String {
    let text = &mutant.replacement;
    // Looking for them takes a while, and most have none.
    let mut pieces = if text.contains(['"', '\'', '`', '/', '#']) {
        fixed(text)
    } else {
        Vec::new()
    };
    sort(&mut pieces);
    let all = Span {
        start: 0,
        end: text.len(),
    };
    without_layout(text, all, &pieces, false)
}

/// The code in `span` without comments, without white space unless it stands between two word
/// characters, and without a comma before a closing bracket. With `header`, also without the
/// bodies in it.
fn without_layout(source: &str, span: Span, pieces: &[Piece], header: bool) -> String {
    let mut out = Compact::default();
    let mut at = span.start;
    let mut next = pieces.partition_point(|piece| piece.span.start < at);
    while let Some(Piece { span: piece, kind }) = pieces.get(next) {
        if piece.start >= span.end {
            break;
        }
        next += 1;
        // One that is not all inside is the literal or the body that this is a part of.
        if piece.end > span.end || *kind == Kind::Body && (!header || *piece == span) {
            continue;
        }
        out.code(&source[at..piece.start]);
        match kind {
            Kind::Literal => out.literal(&source[piece.start..piece.end]),
            Kind::Comment | Kind::Body => out.gap = true,
        }
        at = piece.end;
        next += pieces[next..].partition_point(|inner| inner.span.start < at);
    }
    out.code(&source[at..span.end]);
    out.text
}

#[derive(Default)]
struct Compact {
    text: String,
    /// There was layout after `text`.
    gap: bool,
    /// `text` ends with a comma that is code.
    comma: bool,
}

impl Compact {
    fn code(&mut self, code: &str) {
        let mut chars = code.chars().peekable();
        while let Some(c) = chars.next() {
            // A backslash at the end of a line only says that the code goes on.
            let goes_on = c == '\\' && matches!(chars.peek(), Some('\n' | '\r'));
            if c.is_whitespace() || c == '\u{feff}' || goes_on {
                self.gap = true;
                continue;
            }
            if self.comma && matches!(c, ')' | ']' | '}') {
                self.text.pop();
            }
            self.apart(c);
            self.text.push(c);
            self.comma = c == ',';
        }
    }

    fn literal(&mut self, text: &str) {
        self.apart(text.chars().next().unwrap_or_default());
        self.text.push_str(text);
        self.comma = false;
    }

    /// Puts a space before `next` when there was layout between two words.
    fn apart(&mut self, next: char) {
        let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        if std::mem::take(&mut self.gap) && is_word(next) && self.text.ends_with(is_word) {
            self.text.push(' ');
        }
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
