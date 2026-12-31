//! The colours of code, from the parser that finds the changes in it. Code that it cannot read
//! has none.

use super::text::{Shown, cells, shown};
use crate::mutant::Span;
use crate::project::Language;
use crate::stack::on_stack;
use crate::{php, python, rust, typescript};
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Keyword,
    /// A number, or a word for a fixed value such as `true`.
    Constant,
    Text,
    /// A type or a comment.
    Quiet,
}

/// Where the tones stand in some code, in its order. The rest is plain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tones(Vec<(Span, Tone)>);

/// One line of code, in parts that have a tone each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line(Vec<(Shown, Tone)>);

/// A file and the pieces of code that are put in it, each with its tones.
pub fn paint(file: &Path, source: &str, pieces: &[&str]) -> (Tones, Vec<Tones>) {
    let work = || {
        let language = Language::of(file);
        let whole = whole(language, file, source);
        // A file that cannot be read has no colours at all.
        let pieces = pieces.iter().map(|piece| match whole {
            None => Tones::default(),
            Some(_) => part(language, file, piece),
        });
        let pieces = pieces.collect();
        (whole.unwrap_or_default(), pieces)
    };
    let none = || (Tones::default(), vec![Tones::default(); pieces.len()]);
    on_stack(rust::parse::STACK_BYTES, work).unwrap_or_else(|_| none())
}

fn whole(language: Option<Language>, file: &Path, source: &str) -> Option<Tones> {
    match language? {
        Language::Python => of_python::whole(source),
        Language::TypeScript => of_typescript::whole(file, source),
        Language::Php => of_php::whole(source),
        Language::Rust => of_rust::whole(source),
    }
}

/// Of code that is not a file by itself, such as `>= 2`.
fn part(language: Option<Language>, file: &Path, code: &str) -> Tones {
    match language {
        Some(Language::Python) => of_python::part(code),
        Some(Language::TypeScript) => of_typescript::part(file, code),
        Some(Language::Php) => of_php::part(code),
        Some(Language::Rust) => of_rust::part(code),
        None => Tones::default(),
    }
}

impl Tones {
    /// Tokens and comments, with the words in `types` as types.
    fn of(mut found: Vec<(Span, Tone)>, types: &[Span], words: Vec<Span>) -> Tones {
        // Types stand in the order of the source and can hold one another.
        let mut ends = Vec::with_capacity(types.len());
        let mut types = types.to_vec();
        types.sort_by_key(|span| span.start);
        let mut last = 0;
        for span in &types {
            last = last.max(span.end);
            ends.push(last);
        }
        let is_type = |span: &Span| {
            let before = types.partition_point(|of| of.start <= span.start);
            before > 0 && span.end <= ends[before - 1]
        };
        for (span, tone) in &mut found {
            if *tone == Tone::Keyword && is_type(span) {
                *tone = Tone::Quiet;
            }
        }
        let words = words.into_iter().filter(is_type);
        found.extend(words.map(|span| (span, Tone::Quiet)));
        found.retain(|(span, _)| span.start < span.end);
        found.sort_by_key(|(span, _)| (span.start, span.end));
        let mut end = 0;
        found.retain(|(span, _)| {
            let is_free = span.start >= end;
            end = end.max(span.end);
            is_free
        });
        Tones(found)
    }

    /// `source` between these two, in parts.
    fn parts<'s>(
        &self,
        source: &'s str,
        Range { start, end }: Range<usize>,
    ) -> Vec<(&'s str, Tone)> {
        let first = self.0.partition_point(|(span, _)| span.end <= start);
        let mut parts = Vec::new();
        let mut at = start;
        let mut add = |from: usize, to: usize, tone| {
            if let Some(text) = source.get(from..to).filter(|text| !text.is_empty()) {
                parts.push((text, tone));
            }
        };
        for (span, tone) in &self.0[first..] {
            if span.start >= end {
                break;
            }
            let (from, to) = (span.start.max(start), span.end.min(end));
            add(at, from, Tone::Plain);
            add(from, to, *tone);
            at = to;
        }
        add(at, end, Tone::Plain);
        parts
    }

    /// All lines of `source`.
    pub fn lines(&self, source: &str) -> Vec<Line> {
        lines_of(self.parts(source, 0..source.len()))
    }

    /// The lines around `span` with `piece` in its place.
    pub fn lines_with(
        &self,
        source: &str,
        span: &Range<usize>,
        piece: &str,
        of: &Tones,
    ) -> Vec<Line> {
        let start = source[..span.start].rfind('\n').map_or(0, |at| at + 1);
        let end = source[span.end..].find('\n');
        let end = end.map_or(source.len(), |at| span.end + at);
        // The end of a line can take two characters.
        let end = end - usize::from(source[span.end..end].ends_with('\r'));
        let mut parts = self.parts(source, start..span.start);
        parts.extend(of.parts(piece, 0..piece.len()));
        parts.extend(self.parts(source, span.end..end));
        lines_of(parts)
    }
}

/// As `str::lines` has them.
fn lines_of(parts: Vec<(&str, Tone)>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut line = Line::default();
    let mut is_open = false;
    for (text, tone) in parts {
        for part in text.split_inclusive('\n') {
            let text = part.strip_suffix('\n').unwrap_or(part);
            let text = match text.len() < part.len() {
                true => text.strip_suffix('\r').unwrap_or(text),
                false => text,
            };
            if !text.is_empty() {
                line.0.push((shown(text), tone));
            }
            is_open = !part.ends_with('\n');
            if !is_open {
                lines.push(std::mem::take(&mut line));
            }
        }
    }
    if is_open {
        lines.push(line);
    }
    lines
}

impl Line {
    fn chars(&self) -> impl Iterator<Item = char> {
        self.0.iter().flat_map(|(text, _)| text.as_str().chars())
    }

    pub fn is_blank(&self) -> bool {
        self.chars().all(char::is_whitespace)
    }

    /// How many cells are the same at the start of both.
    pub fn same_start(&self, other: &Line) -> u16 {
        let both = self.chars().zip(other.chars());
        let same = both.take_while(|(a, b)| a == b).map(|(a, _)| cells(a));
        u16::try_from(same.sum::<usize>()).unwrap_or(u16::MAX)
    }

    /// Without what stands before this cell, and with a sign for it.
    pub fn without_start(&self, cell: u16) -> Line {
        if cell == 0 {
            return self.clone();
        }
        let mut left = cell;
        let mut parts = vec![("…".into(), Tone::Plain)];
        for (text, tone) in &self.0 {
            let width = text.width();
            if left == 0 {
                parts.push((text.clone(), *tone));
            } else if width > left {
                parts.push((text.after(left), *tone));
            }
            left = left.saturating_sub(width);
        }
        Line(parts)
    }

    pub fn parts(&self) -> &[(Shown, Tone)] {
        &self.0
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.chars().collect()
    }
}

/// `true` and the like are values, though most languages have them as words of their own.
fn of_word(word: &str) -> Tone {
    let word = word.trim_start_matches('\\');
    let is_value = [
        "true",
        "false",
        "null",
        "none",
        "undefined",
        "nan",
        "infinity",
    ]
    .iter()
    .any(|value| word.eq_ignore_ascii_case(value));
    if is_value {
        Tone::Constant
    } else {
        Tone::Keyword
    }
}

mod of_python {
    use super::*;
    use python::parse::parse;
    use ruff_python_ast::token::{TokenKind, Tokens};
    use ruff_python_ast::visitor::{Visitor, walk_body};
    use ruff_python_ast::{Expr, PySourceType};
    use ruff_text_size::{Ranged, TextRange};

    pub fn whole(source: &str) -> Option<Tones> {
        let parsed = parse(source).ok()?;
        let mut types = Types(Vec::new());
        walk_body(&mut types, &parsed.syntax().body);
        Some(of_tokens(source, parsed.tokens(), &types.0))
    }

    pub fn part(code: &str) -> Tones {
        let parsed = ruff_python_parser::parse_unchecked_source(code, PySourceType::Python);
        of_tokens(code, parsed.tokens(), &[])
    }

    struct Types(Vec<Span>);

    impl<'a> Visitor<'a> for Types {
        fn visit_annotation(&mut self, expr: &'a Expr) {
            self.0.push(span(expr.range()));
        }
    }

    fn span(range: TextRange) -> Span {
        Span {
            start: range.start().to_usize(),
            end: range.end().to_usize(),
        }
    }

    fn of_tokens(source: &str, tokens: &Tokens, types: &[Span]) -> Tones {
        let mut words = Vec::new();
        let mut found = Vec::new();
        for token in tokens {
            let span = span(token.range());
            let tone = match token.kind() {
                TokenKind::Identifier => {
                    words.push(span);
                    continue;
                }
                TokenKind::Comment => Tone::Quiet,
                TokenKind::Int | TokenKind::Float | TokenKind::Complex => Tone::Constant,
                TokenKind::String
                | TokenKind::FStringStart
                | TokenKind::FStringMiddle
                | TokenKind::FStringEnd
                | TokenKind::TStringStart
                | TokenKind::TStringMiddle
                | TokenKind::TStringEnd => Tone::Text,
                kind if kind.is_keyword() => of_word(&source[span.start..span.end]),
                _ => continue,
            };
            found.push((span, tone));
        }
        Tones::of(found, types, words)
    }
}

mod of_typescript {
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_ast::ast::{
        BindingIdentifier, IdentifierName, IdentifierReference, JSXIdentifier, LabelIdentifier,
        Program, TSType,
    };
    use oxc_ast_visit::Visit;
    use oxc_parser::Kind;
    use typescript::parse::{parse_with_tokens, tokens_of_part};

    pub fn whole(file: &Path, source: &str) -> Option<Tones> {
        let allocator = Allocator::default();
        let (program, tokens) = parse_with_tokens(&allocator, source, file).ok()?;
        Some(of_tokens(source, &program, tokens))
    }

    pub fn part(file: &Path, code: &str) -> Tones {
        let allocator = Allocator::default();
        let (program, tokens) = tokens_of_part(&allocator, code, file);
        of_tokens(code, &program, tokens)
    }

    /// Words that are names here, though they can be keywords elsewhere, and types.
    #[derive(Default)]
    struct Walk {
        names: Vec<Span>,
        types: Vec<Span>,
    }

    fn span(span: oxc_span::Span) -> Span {
        Span {
            start: span.start as usize,
            end: span.end as usize,
        }
    }

    impl<'a> Visit<'a> for Walk {
        fn visit_ts_type(&mut self, it: &TSType<'a>) {
            self.types.push(span(oxc_span::GetSpan::span(it)));
        }

        fn visit_identifier_name(&mut self, it: &IdentifierName<'a>) {
            self.names.push(span(it.span));
        }

        fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
            self.names.push(span(it.span));
        }

        fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
            self.names.push(span(it.span));
        }

        fn visit_jsx_identifier(&mut self, it: &JSXIdentifier<'a>) {
            self.names.push(span(it.span));
        }

        fn visit_label_identifier(&mut self, it: &LabelIdentifier<'a>) {
            self.names.push(span(it.span));
        }
    }

    fn of_tokens(source: &str, program: &Program<'_>, tokens: Vec<(Kind, Span)>) -> Tones {
        let mut walk = Walk::default();
        walk.visit_program(program);
        walk.names.sort_by_key(|span| span.start);
        let is_name = |span: &Span| {
            (walk
                .names
                .binary_search_by_key(&span.start, |name| name.start))
            .is_ok()
        };
        let mut words = Vec::new();
        let mut found: Vec<_> = (program.comments.iter())
            .map(|comment| (span(comment.span), Tone::Quiet))
            .collect();
        for (kind, span) in tokens {
            let text = source.get(span.start..span.end).unwrap_or_default();
            let tone = match kind {
                Kind::Str
                | Kind::RegExp
                | Kind::NoSubstitutionTemplate
                | Kind::TemplateHead
                | Kind::TemplateMiddle
                | Kind::TemplateTail
                | Kind::JSXText => Tone::Text,
                Kind::HashbangComment => Tone::Quiet,
                kind if kind.is_number() => Tone::Constant,
                // `undefined` is a name for the parser.
                _ if of_word(text) == Tone::Constant && !text.eq_ignore_ascii_case("none") => {
                    Tone::Constant
                }
                kind if kind.is_any_keyword() && !is_name(&span) => Tone::Keyword,
                kind if kind.is_identifier_or_keyword() => {
                    words.push(span);
                    continue;
                }
                _ => continue,
            };
            found.push((span, tone));
        }
        Tones::of(found, &walk.types, words)
    }
}

mod of_php {
    use super::*;
    use mago_database::file::FileId;
    use mago_syntax::cst::Node;
    use mago_syntax::lexer::Lexer;
    use mago_syntax::settings::LexerSettings;
    use mago_syntax::token::TokenKind;
    use mago_syntax_core::input::Input;
    use php::parse::{Arena, parse, span_of};

    pub fn whole(source: &str) -> Option<Tones> {
        let arena = Arena::default();
        let parsed = parse(&arena, source).ok()?;
        let mut types = Vec::new();
        hints(Node::Program(parsed.program), &mut types);
        let input = Input::new(FileId::zero(), source.as_bytes());
        Some(of_tokens(
            Lexer::new(input, LexerSettings::default()),
            &types,
        ))
    }

    pub fn part(code: &str) -> Tones {
        let input = Input::new(FileId::zero(), code.as_bytes());
        of_tokens(Lexer::scripting(input, LexerSettings::default()), &[])
    }

    fn hints(node: Node<'_, '_>, types: &mut Vec<Span>) {
        if let Node::Hint(hint) = node {
            return types.push(span_of(hint));
        }
        node.visit_children(|child| hints(child, types));
    }

    fn of_tokens(mut lexer: Lexer<'_>, types: &[Span]) -> Tones {
        let mut words = Vec::new();
        let mut found = Vec::new();
        // A word behind these is a name, also when it is a keyword elsewhere.
        let mut is_member = false;
        while let Some(Ok(token)) = lexer.advance() {
            let start = token.start.offset as usize;
            let span = Span {
                start,
                end: start + token.value.len(),
            };
            let was_member = is_member;
            let kind = token.kind;
            if !kind.is_trivia() {
                is_member = matches!(
                    kind,
                    TokenKind::Function
                        | TokenKind::MinusGreaterThan
                        | TokenKind::QuestionMinusGreaterThan
                        | TokenKind::ColonColon
                );
            }
            let text = str::from_utf8(token.value).unwrap_or_default();
            let tone = match kind {
                kind if kind.is_comment() => Tone::Quiet,
                TokenKind::OpenTag
                | TokenKind::EchoTag
                | TokenKind::ShortOpenTag
                | TokenKind::CloseTag => Tone::Quiet,
                kind if kind.is_cast() => Tone::Quiet,
                TokenKind::LiteralInteger | TokenKind::LiteralFloat | TokenKind::OffsetNumber => {
                    Tone::Constant
                }
                TokenKind::LiteralString
                | TokenKind::PartialLiteralString
                | TokenKind::StringPart
                | TokenKind::OffsetString
                | TokenKind::DoubleQuote
                | TokenKind::Backtick
                | TokenKind::DocumentStart(_)
                | TokenKind::DocumentEnd => Tone::Text,
                kind if kind.is_keyword() && (!was_member || kind == TokenKind::Class) => {
                    of_word(text)
                }
                kind if kind.is_keyword() => continue,
                TokenKind::Identifier
                | TokenKind::QualifiedIdentifier
                | TokenKind::FullyQualifiedIdentifier => {
                    words.push(span);
                    continue;
                }
                _ => continue,
            };
            found.push((span, tone));
        }
        Tones::of(found, types, words)
    }
}

mod of_rust {
    use super::*;
    use rust::parse::{TokenKind, read, span_of, tokens_of};
    use syn::visit::Visit;

    pub fn whole(source: &str) -> Option<Tones> {
        let parsed = read(source).ok()?;
        let mut types = Types(Vec::new());
        types.visit_file(&parsed.file);
        let tokens = parsed.tokens.iter().map(|token| (token.span, token.kind));
        Some(of_tokens(source, tokens, &types.0))
    }

    pub fn part(code: &str) -> Tones {
        let tokens = code
            .parse()
            .ok()
            .and_then(|stream| tokens_of(stream, code).ok());
        let tokens = tokens.unwrap_or_default();
        of_tokens(
            code,
            tokens.iter().map(|token| (token.span, token.kind)),
            &[],
        )
    }

    struct Types(Vec<Span>);

    impl<'ast> Visit<'ast> for Types {
        fn visit_type(&mut self, it: &'ast syn::Type) {
            self.0.push(span_of(it));
        }
    }

    fn of_tokens(
        source: &str,
        tokens: impl Iterator<Item = (Span, TokenKind)>,
        types: &[Span],
    ) -> Tones {
        let mut words = Vec::new();
        let mut found = Vec::new();
        let mut end = 0;
        for (span, kind) in tokens {
            comments(source, end..span.start, &mut found);
            end = end.max(span.end);
            let text = source.get(span.start..span.end).unwrap_or_default();
            let is_word = text.starts_with(|c: char| c.is_alphabetic());
            let tone = match kind {
                TokenKind::Literal if text.starts_with(|c: char| c.is_ascii_digit()) => {
                    Tone::Constant
                }
                TokenKind::Literal => Tone::Text,
                // What cannot be a name is a keyword.
                TokenKind::Other if is_word && syn::parse_str::<syn::Ident>(text).is_err() => {
                    of_word(text)
                }
                TokenKind::Other if is_word => {
                    words.push(span);
                    continue;
                }
                TokenKind::Other => continue,
            };
            found.push((span, tone));
        }
        comments(source, end..source.len(), &mut found);
        Tones::of(found, types, words)
    }

    /// Between two tokens there are only spaces and comments.
    fn comments(source: &str, between: Range<usize>, found: &mut Vec<(Span, Tone)>) {
        let mut at = between.start;
        for line in source
            .get(between)
            .unwrap_or_default()
            .split_inclusive('\n')
        {
            let start = at + (line.len() - line.trim_start().len());
            let end = at + line.trim_end().len();
            if start < end {
                found.push((Span { start, end }, Tone::Quiet));
            }
            at += line.len();
        }
    }
}

#[cfg(test)]
mod tests;
