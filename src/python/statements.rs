//! The statements of a Python file and what stands in it besides usual code, for the keys of
//! mutants.

use super::parse::parse;
use crate::identity::{Code, Kind, Piece, Statement};
use crate::mutant::Span;
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, Pattern, Stmt};
use ruff_python_parser::Mode;
use ruff_python_parser::lexer::lex;
use ruff_text_size::{Ranged, TextRange, TextSize};

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str) -> Option<Code> {
    let parsed = parse(source).ok()?;
    let mut walk = Walk::default();
    // Not `visit_body`, because the file itself is no block.
    for stmt in parsed.suite() {
        walk.visit_stmt(stmt);
    }
    let mut code = walk.code;
    code.pieces.extend(tokens(source));
    keep_commas(source, &mut code.pieces, &walk.alone);
    Some(code)
}

/// The pieces of some code that does not have to be valid on its own.
pub(crate) fn pieces_of(code: &str) -> Vec<Piece> {
    const BEFORE: &str = "(\n";
    let in_brackets = format!("{BEFORE}{code}\n)");
    let read = |code: &str, start: usize| {
        let mut pieces = read(code)?.pieces;
        pieces.retain(|piece| piece.span.start >= start);
        for piece in &mut pieces {
            piece.span.start -= start;
            piece.span.end -= start;
        }
        Some(pieces)
    };
    // The others have only tokens.
    if !code.contains([',', ';', '\n', ':']) {
        return tokens(code);
    }
    read(&in_brackets, BEFORE.len())
        .or_else(|| read(code, 0))
        .unwrap_or_else(|| tokens(code))
}

/// Only looks at the tokens, so nothing here recurses. Those inside an f-string come too, for what
/// is changed in there.
fn tokens(code: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    // Where the f-strings around the token start.
    let mut open: Vec<TextSize> = Vec::new();
    let mut tokens = lex(code, Mode::Module);
    loop {
        let kind = tokens.next_token();
        let range = tokens.current_range();
        let (range, kind) = match kind {
            TokenKind::EndOfFile => return pieces,
            // The walk over the tree tells what these mean.
            TokenKind::Comment
            | TokenKind::Newline
            | TokenKind::NonLogicalNewline
            | TokenKind::Indent
            | TokenKind::Dedent
            | TokenKind::Semi => continue,
            TokenKind::String => (range, Kind::Literal),
            TokenKind::FStringStart | TokenKind::TStringStart => {
                open.push(range.start());
                continue;
            }
            TokenKind::FStringEnd | TokenKind::TStringEnd => {
                let start = open.pop().unwrap_or(range.start());
                (TextRange::new(start, range.end()), Kind::Literal)
            }
            _ => (range, Kind::Token),
        };
        let span = span_of(range);
        pieces.push(Piece { span, kind });
    }
}

/// Finds the comma after each of these only elements of a tuple.
fn keep_commas(source: &str, pieces: &mut [Piece], alone: &[TextRange]) {
    if alone.is_empty() {
        return;
    }
    let is_comma = |piece: &Piece| {
        piece.kind == Kind::Token && &source[piece.span.start..piece.span.end] == ","
    };
    let mut commas: Vec<&mut Piece> = pieces.iter_mut().filter(|p| is_comma(p)).collect();
    commas.sort_by_key(|piece| piece.span.start);
    for after in alone.iter().copied().map(span_of) {
        let first = commas.partition_point(|piece| piece.span.start < after.start);
        if let Some(comma) = commas.get_mut(first)
            && comma.span.start < after.end
        {
            comma.kind = Kind::Comma;
        }
    }
}

fn span_of(range: TextRange) -> Span {
    Span {
        start: range.start().to_usize(),
        end: range.end().to_usize(),
    }
}

#[derive(Default)]
struct Walk {
    code: Code,
    /// Of each tuple of one element, what comes after that.
    alone: Vec<TextRange>,
}

impl Walk {
    fn mark(&mut self, at: TextSize, kind: Kind) {
        let span = span_of(TextRange::empty(at));
        self.code.pieces.push(Piece { span, kind });
    }

    /// `body` is where the body starts.
    fn add(&mut self, range: TextRange, body: Option<TextSize>) {
        let text = TextRange::new(range.start(), body.unwrap_or(range.end()));
        self.code.statements.push(Statement {
            inside: span_of(range),
            text: span_of(text),
        });
    }
}

impl<'a> Visitor<'a> for Walk {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        let body = match stmt {
            Stmt::FunctionDef(node) => &node.body,
            Stmt::ClassDef(node) => &node.body,
            Stmt::If(node) => &node.body,
            Stmt::While(node) => &node.body,
            Stmt::For(node) => &node.body,
            Stmt::With(node) => &node.body,
            Stmt::Try(node) => &node.body,
            Stmt::Match(node) => {
                self.add(stmt.range(), node.cases.first().map(Ranged::start));
                visitor::walk_stmt(self, stmt);
                return;
            }
            _ => {
                self.add(stmt.range(), None);
                self.mark(stmt.end(), Kind::End);
                visitor::walk_stmt(self, stmt);
                return;
            }
        };
        self.add(stmt.range(), body.first().map(Ranged::start));
        visitor::walk_stmt(self, stmt);
    }

    fn visit_body(&mut self, body: &'a [Stmt]) {
        if let (Some(first), Some(last)) = (body.first(), body.last()) {
            self.mark(first.start(), Kind::Indent);
            self.mark(last.end(), Kind::Dedent);
        }
        visitor::walk_body(self, body);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Tuple(tuple) = expr
            && let [only] = tuple.elts.as_slice()
        {
            let after = TextRange::new(only.end(), tuple.end());
            self.alone.push(after);
        }
        visitor::walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pattern: &'a Pattern) {
        if let Pattern::MatchSequence(sequence) = pattern
            && let [only] = sequence.patterns.as_slice()
        {
            self.alone.push(TextRange::new(only.end(), sequence.end()));
        }
        visitor::walk_pattern(self, pattern);
    }

    // These have a header of their own.

    fn visit_elif_else_clause(&mut self, clause: &'a ast::ElifElseClause) {
        self.add(clause.range(), clause.body.first().map(Ranged::start));
        visitor::walk_elif_else_clause(self, clause);
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(node) = handler;
        self.add(handler.range(), node.body.first().map(Ranged::start));
        visitor::walk_except_handler(self, handler);
    }

    fn visit_match_case(&mut self, case: &'a ast::MatchCase) {
        self.add(case.range(), case.body.first().map(Ranged::start));
        visitor::walk_match_case(self, case);
    }
}
