//! The statements of a TypeScript or JavaScript file and what stands in it besides usual code,
//! for the keys of mutants.

use super::parse::parse;
use crate::identity::{Code, Kind, Piece, Statement as Found};
use crate::mutant::Span;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span as Range};
use std::path::Path;

/// The ways to read a file, the strictest first. A key does not depend on the name of the file, and
/// what is read in two ways has the same statements in both.
const NAMES: [&str; 3] = ["a.ts", "a.tsx", "a.js"];

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str) -> Option<Code> {
    NAMES.iter().find_map(|name| {
        let allocator = Allocator::default();
        let program = parse(&allocator, source, Path::new(name)).ok()?;
        let mut walk = Walk(Code::default());
        for comment in &program.comments {
            walk.piece(comment.span, Kind::Comment);
        }
        walk.visit_program(&program);
        Some(walk.0)
    })
}

/// Around an expression, so that `await`, `yield` and `super` are allowed in it.
const BEFORE: &str = "({async*a(){(";
const AFTER: &str = "\n)}})";

/// The comments and the literals of an expression. None for what is no expression, such as a
/// `case`.
pub(crate) fn fixed(code: &str) -> Vec<Piece> {
    let mut pieces = read(&format!("{BEFORE}{code}{AFTER}")).map_or(Vec::new(), |code| code.pieces);
    pieces.retain(|piece| piece.kind != Kind::Body);
    for piece in &mut pieces {
        piece.span.start -= BEFORE.len();
        piece.span.end -= BEFORE.len();
    }
    pieces
}

fn span_of(range: Range) -> Span {
    Span {
        start: range.start as usize,
        end: range.end as usize,
    }
}

struct Walk(Code);

impl Walk {
    fn piece(&mut self, range: Range, kind: Kind) {
        let span = span_of(range);
        self.0.pieces.push(Piece { span, kind });
    }

    fn add(&mut self, inside: Range, text: Range) {
        self.0.statements.push(Found {
            inside: span_of(inside),
            text: span_of(text),
        });
    }

    /// One whose text ends where its body starts.
    fn header(&mut self, range: Range, body: Range) {
        self.add(range, Range::new(range.start, body.start));
    }

    /// One whose bodies, if it has any, are pieces.
    fn whole(&mut self, range: Range) {
        self.add(range, range);
    }
}

impl<'a> Visit<'a> for Walk {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        match it {
            // Belongs to the statement around it.
            Statement::BlockStatement(_) => {}
            Statement::IfStatement(node) => {
                self.header(node.span, node.consequent.span());
                if let Some(other) = &node.alternate {
                    self.piece(node.consequent.span(), Kind::Body);
                    let text = Range::new(node.span.start, other.span().start);
                    self.add(other.span(), text);
                }
            }
            Statement::DoWhileStatement(node) => {
                self.piece(node.body.span(), Kind::Body);
                self.whole(node.span);
            }
            Statement::WhileStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForInStatement(node) => self.header(node.span, node.body.span()),
            Statement::ForOfStatement(node) => self.header(node.span, node.body.span()),
            Statement::WithStatement(node) => self.header(node.span, node.body.span()),
            Statement::LabeledStatement(node) => self.header(node.span, node.body.span()),
            Statement::SwitchStatement(node) => match node.cases.first() {
                Some(first) => self.header(node.span, first.span),
                None => self.whole(node.span),
            },
            Statement::TryStatement(node) => {
                self.header(node.span, node.block.span);
                if let Some(last) = &node.finalizer {
                    let before = (node.handler.as_ref()).map_or(node.block.span, |h| h.span);
                    self.add(last.span, Range::new(before.end, last.span.start));
                }
            }
            _ => self.whole(it.span()),
        }
        walk::walk_statement(self, it);
    }

    fn visit_switch_case(&mut self, it: &SwitchCase<'a>) {
        match it.consequent.first() {
            Some(first) => self.header(it.span, first.span()),
            None => self.whole(it.span),
        }
        walk::walk_switch_case(self, it);
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        self.header(it.span, it.body.span);
        walk::walk_catch_clause(self, it);
    }

    fn visit_class_element(&mut self, it: &ClassElement<'a>) {
        match it {
            ClassElement::StaticBlock(node) => {
                let word = Range::sized(node.span.start, "static".len() as u32);
                self.add(node.span, word);
            }
            _ => self.whole(it.span()),
        }
        walk::walk_class_element(self, it);
    }

    fn visit_decorators(&mut self, it: &oxc_allocator::Vec<'a, Decorator<'a>>) {
        // Those before an `export` stand outside of that statement, which is the last one yet.
        if let (Some(first), Some(last)) = (it.first(), self.0.statements.last_mut()) {
            let start = first.span.start as usize;
            last.inside.start = last.inside.start.min(start);
            last.text.start = last.text.start.min(start);
        }
        walk::walk_decorators(self, it);
    }

    // Bodies.

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_block_statement(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_function_body(self, it);
    }

    fn visit_class_body(&mut self, it: &ClassBody<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_class_body(self, it);
    }

    fn visit_ts_module_block(&mut self, it: &TSModuleBlock<'a>) {
        self.piece(it.span, Kind::Body);
        walk::walk_ts_module_block(self, it);
    }

    // Literals.

    fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
        self.piece(it.span, Kind::Literal);
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        self.piece(it.span, Kind::Literal);
        walk::walk_template_literal(self, it);
    }

    fn visit_ts_template_literal_type(&mut self, it: &TSTemplateLiteralType<'a>) {
        self.piece(it.span, Kind::Literal);
        walk::walk_ts_template_literal_type(self, it);
    }

    fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
        self.piece(it.span, Kind::Literal);
    }
}
