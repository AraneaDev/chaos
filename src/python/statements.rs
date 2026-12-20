//! The statements of a Python file and what stands in it besides usual code, for the keys of
//! mutants.

use super::parse::parse;
use crate::identity::{Code, Kind, Piece, Statement};
use crate::mutant::Span;
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_python_parser::Mode;
use ruff_python_parser::lexer::lex;
use ruff_text_size::{Ranged, TextRange, TextSize};

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str) -> Option<Code> {
    let parsed = parse(source).ok()?;
    let mut walk = Walk(Vec::new());
    walk.visit_body(parsed.suite());
    Some(Code {
        statements: walk.0,
        pieces: fixed(source),
    })
}

/// The comments and the texts of some code, which does not have to be valid. Only looks at the
/// tokens, so nothing here recurses.
pub(crate) fn fixed(code: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    // Where the f-strings around the token start.
    let mut open: Vec<TextSize> = Vec::new();
    let mut tokens = lex(code, Mode::Module);
    loop {
        let kind = tokens.next_token();
        let range = tokens.current_range();
        let (range, kind) = match kind {
            TokenKind::EndOfFile => return pieces,
            TokenKind::Comment => (range, Kind::Comment),
            TokenKind::String => (range, Kind::Literal),
            TokenKind::FStringStart | TokenKind::TStringStart => {
                open.push(range.start());
                continue;
            }
            TokenKind::FStringEnd | TokenKind::TStringEnd => {
                let start = open.pop().unwrap_or(range.start());
                (TextRange::new(start, range.end()), Kind::Literal)
            }
            _ => continue,
        };
        let span = span_of(range);
        pieces.push(Piece { span, kind });
    }
}

fn span_of(range: TextRange) -> Span {
    Span {
        start: range.start().to_usize(),
        end: range.end().to_usize(),
    }
}

struct Walk(Vec<Statement>);

impl Walk {
    /// `body` is where the body starts.
    fn add(&mut self, range: TextRange, body: Option<TextSize>) {
        let text = TextRange::new(range.start(), body.unwrap_or(range.end()));
        self.0.push(Statement {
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
                return;
            }
        };
        self.add(stmt.range(), body.first().map(Ranged::start));
        visitor::walk_stmt(self, stmt);
    }

    // These have a header of their own.

    fn visit_elif_else_clause(&mut self, clause: &'a ast::ElifElseClause) {
        self.add(clause.range(), clause.body.first().map(Ranged::start));
        self.visit_body(&clause.body);
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(node) = handler;
        self.add(handler.range(), node.body.first().map(Ranged::start));
        self.visit_body(&node.body);
    }

    fn visit_match_case(&mut self, case: &'a ast::MatchCase) {
        self.add(case.range(), case.body.first().map(Ranged::start));
        self.visit_body(&case.body);
    }

    // No statement stands inside an expression.
    fn visit_expr(&mut self, _: &'a Expr) {}
}
