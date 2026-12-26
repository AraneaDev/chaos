//! The statements of a PHP file and what stands in it besides usual code, for the keys of
//! mutants.

use super::parse::{Arena, parse, span_of};
use crate::identity::{Code, Kind, Piece, Statement as Found, pieces_in, tokens};
use crate::mutant::Span;
use mago_span::HasSpan;
use mago_syntax::cst::*;

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str) -> Option<Code> {
    let arena = Arena::default();
    let parsed = parse(&arena, source).ok()?;
    let mut walk = Walk {
        code: Code::default(),
        closed: parsed.comments,
        end: source.len(),
    };
    walk.node(Node::Program(parsed.program), false);
    let Walk {
        mut code, closed, ..
    } = walk;
    tokens(source, closed, &mut code.pieces);
    Some(code)
}

/// What can stand around a replacement: an expression, a statement, a header, a `case`, an arm of
/// a `match` or a member.
const AROUND: [(&str, &str); 6] = [
    ("<?php (", "\n);"),
    ("<?php function a(){for(;;){", "\n}}"),
    ("<?php function a(){", "\n;}"),
    ("<?php switch(0){", "\n}"),
    ("<?php match(0){", "\n};"),
    ("<?php class A{", "\n}"),
];

/// The pieces of some code that does not have to be valid on its own.
pub(crate) fn pieces_of(code: &str) -> Vec<Piece> {
    // The others have only tokens, and looking at the tree takes a while.
    let is_plain = !code.contains(['"', '\'', '`', '/', '#', ';', '{', '\n', '?'])
        // Brackets around the value of a statement say nothing.
        && !(code.contains('(') && ["=", "return", "throw"].iter().any(|of| code.contains(of)));
    let around = if is_plain { &[][..] } else { &AROUND };
    pieces_in(code, around, &read)
}

struct Walk {
    code: Code,
    /// Where no tokens are: comments, tags, texts, and every `;` that says nothing.
    closed: Vec<Span>,
    /// Of the source.
    end: usize,
}

impl Walk {
    fn piece(&mut self, span: Span, kind: Kind) {
        self.code.pieces.push(Piece { span, kind });
    }

    fn closed(&mut self, span: Span, kind: Kind) {
        self.closed.push(span);
        self.piece(span, kind);
    }

    fn add(&mut self, inside: Span, text: Span) {
        self.code.statements.push(Found { inside, text });
    }

    /// One whose text ends where its body starts.
    fn header(&mut self, node: &impl HasSpan, body: usize) {
        let inside = span_of(node);
        let start = inside.start;
        self.add(inside, Span { start, end: body });
    }

    /// One whose bodies, if it has any, are pieces.
    fn whole(&mut self, node: &impl HasSpan) {
        self.add(span_of(node), span_of(node));
    }

    /// From a `{` to its `}`.
    fn braces(&mut self, left: &impl HasSpan, right: &impl HasSpan) {
        let (start, end) = (span_of(left).start, span_of(right).end);
        self.piece(Span { start, end }, Kind::Body);
    }

    /// The brackets around the whole value of a statement say nothing, but without them
    /// `$x = ($a and $b)` would be read as something else. Gives what is left without them.
    fn drop_brackets<'t>(&mut self, mut value: &'t Expression<'t>) -> &'t Expression<'t> {
        while let Expression::Parenthesized(node) = value {
            if binds_less_than_assignment(node.expression) {
                break;
            }
            self.closed.push(span_of(&node.left_parenthesis));
            self.closed.push(span_of(&node.right_parenthesis));
            value = node.expression;
        }
        value
    }

    /// Of `$a = $b = ($c)` and `$a = ($b = ($c))` too.
    fn assigned<'t>(&mut self, mut value: &'t Expression<'t>) {
        loop {
            value = self.drop_brackets(value);
            let Expression::Assignment(node) = value else {
                return;
            };
            value = node.rhs;
        }
    }

    /// `in_list`: directly in a list of statements, so not the only body of a loop.
    fn node<'t>(&mut self, node: Node<'t, 't>, in_list: bool) {
        match node {
            Node::Statement(it) => self.statement(it, in_list),

            // What belongs to a statement and has one of its own.
            Node::If(it) => self.r#if(it),
            Node::SwitchExpressionCase(it) => self.header(it, separator(&it.separator)),
            Node::SwitchDefaultCase(it) => self.header(it, separator(&it.separator)),
            Node::MatchArm(it) => self.whole(it),
            Node::TryCatchClause(it) => self.header(it, span_of(&it.block).start),
            Node::TryFinallyClause(it) => self.header(it, span_of(&it.block).start),
            Node::ClassLikeMember(it) => self.whole(it),
            Node::PropertyHook(it) => self.whole(it),

            // Bodies.
            Node::Block(it) => self.piece(span_of(it), Kind::Body),
            Node::DoWhile(it) => self.piece(span_of(it.statement), Kind::Body),
            Node::Match(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::PropertyHookList(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::Class(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::Interface(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::Trait(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::Enum(it) => self.braces(&it.left_brace, &it.right_brace),
            Node::AnonymousClass(it) => self.braces(&it.left_brace, &it.right_brace),

            // Values.
            Node::Return(it) => {
                if let Some(value) = it.value {
                    self.assigned(value);
                }
            }
            Node::Throw(it) => self.assigned(it.exception),
            Node::ArrowFunction(it) => self.assigned(it.expression),
            Node::PropertyConcreteItem(it) => self.assigned(it.value),
            Node::StaticConcreteItem(it) => self.assigned(it.value),
            Node::ConstantItem(it) => self.assigned(it.value),
            Node::ClassLikeConstantItem(it) => self.assigned(it.value),

            // What is read as one.
            Node::LiteralString(it) => self.closed(span_of(it), Kind::Literal),
            Node::CompositeString(it) => self.piece(span_of(it), Kind::Literal),
            Node::LiteralStringPart(it) => self.closed.push(span_of(it)),
            Node::Inline(it) => self.closed(span_of(it), Kind::Literal),
            Node::OpeningTag(it) => self.closed.push(span_of(it)),
            Node::ClosingTag(it) => self.closed.push(span_of(it)),
            Node::Terminator(it) => {
                // A `?>` is one as well.
                let span = span_of(it);
                self.closed.push(span);
                let (start, end) = (span.start, span.start);
                self.piece(Span { start, end }, Kind::End);
            }
            _ => {}
        }
        let is_list = matches!(
            node,
            Node::Program(_)
                | Node::Block(_)
                | Node::NamespaceImplicitBody(_)
                | Node::DeclareColonDelimitedBody(_)
                | Node::IfColonDelimitedBody(_)
                | Node::IfColonDelimitedBodyElseIfClause(_)
                | Node::IfColonDelimitedBodyElseClause(_)
                | Node::WhileColonDelimitedBody(_)
                | Node::ForColonDelimitedBody(_)
                | Node::ForeachColonDelimitedBody(_)
                | Node::SwitchExpressionCase(_)
                | Node::SwitchDefaultCase(_)
        );
        node.visit_children(|child| self.node(child, is_list));
    }

    fn statement<'t>(&mut self, it: &'t Statement<'t>, in_list: bool) {
        match it {
            // Belongs to the statement around it.
            Statement::Block(_) | Statement::OpeningTag(_) | Statement::ClosingTag(_) => {}
            // It does nothing, and is something only where it is the whole body of a loop.
            Statement::Noop(_) if in_list => self.closed.push(span_of(it)),
            // `If` has more than one.
            Statement::If(_) => {}
            Statement::While(node) => self.header(it, span_of(&node.body).start),
            Statement::For(node) => self.header(it, span_of(&node.body).start),
            Statement::Foreach(node) => self.header(it, span_of(&node.body).start),
            Statement::Switch(node) => self.header(it, span_of(&node.body).start),
            Statement::Declare(node) => self.header(it, span_of(&node.body).start),
            Statement::Namespace(node) => self.header(it, span_of(&node.body).start),
            Statement::Try(node) => self.header(it, span_of(&node.block).start),
            Statement::HaltCompiler(node) => {
                self.whole(it);
                // No code comes after it.
                let (start, end) = (span_of(node).end, self.end);
                self.closed.push(Span { start, end });
            }
            Statement::Expression(node) => {
                self.whole(it);
                if let Expression::Assignment(_) = without_brackets(node.expression) {
                    self.assigned(node.expression);
                }
            }
            _ => self.whole(it),
        }
    }

    /// Each `elseif` has its own condition as its text, and the `else` that of the last one.
    fn r#if(&mut self, it: &If<'_>) {
        let mut last = span_of(it).start;
        match &it.body {
            IfBody::Statement(body) => {
                self.header(it, span_of(body.statement).start);
                let others = body.else_if_clauses.iter();
                for clause in others {
                    self.header(clause, span_of(clause.statement).start);
                    last = span_of(clause).start;
                }
                let bodies = body.else_if_clauses.iter().map(|clause| clause.statement);
                for statement in [body.statement].into_iter().chain(bodies) {
                    self.piece(span_of(statement), Kind::Body);
                }
                if let Some(clause) = &body.else_clause {
                    let end = span_of(clause.statement).start;
                    self.add(span_of(clause), Span { start: last, end });
                }
            }
            IfBody::ColonDelimited(body) => {
                self.header(it, span_of(&body.colon).start);
                // Where a body starts, and where it ends.
                let mut starts = vec![span_of(&body.colon).start];
                let mut ends = Vec::new();
                for clause in body.else_if_clauses.iter() {
                    self.header(clause, span_of(&clause.colon).start);
                    last = span_of(clause).start;
                    ends.push(last);
                    starts.push(span_of(&clause.colon).start);
                }
                if let Some(clause) = &body.else_clause {
                    let end = span_of(&clause.colon).start;
                    self.add(span_of(clause), Span { start: last, end });
                    ends.push(span_of(clause).start);
                }
                for (start, end) in starts.into_iter().zip(ends) {
                    self.piece(Span { start, end }, Kind::Body);
                }
            }
        }
    }
}

fn separator(it: &SwitchCaseSeparator) -> usize {
    match it {
        SwitchCaseSeparator::Colon(span) | SwitchCaseSeparator::SemiColon(span) => {
            span_of(span).start
        }
    }
}

fn without_brackets<'t>(mut it: &'t Expression<'t>) -> &'t Expression<'t> {
    while let Expression::Parenthesized(node) = it {
        it = node.expression;
    }
    it
}

/// `and`, `or` and `xor`.
fn binds_less_than_assignment(it: &Expression<'_>) -> bool {
    let Expression::Binary(node) = it else {
        return false;
    };
    matches!(
        node.operator,
        BinaryOperator::LowAnd(_) | BinaryOperator::LowOr(_) | BinaryOperator::LowXor(_)
    )
}
