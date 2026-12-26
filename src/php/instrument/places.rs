//! What the tree says about where a switch can stand.

use super::null_safe::NullSafe;
use crate::mutant::Span;
use crate::php::parse::span_of;
use mago_syntax::cst::*;
use mago_syntax::walker::MutWalker;
use std::collections::{HashMap, HashSet};

/// The parts of a `try` that ends with a `finally`.
pub(super) struct Finally {
    /// What is between the braces of the `try` and of each `catch`.
    pub before: Vec<Span>,
    /// The same of the `finally` itself.
    pub last: Span,
}

/// A `match` without a `default` that PHP looks up in a table: an error when it finds nothing has
/// the line of the subject. With a switch in what it looks for there is no table, and then the
/// error has the line of the last arm.
pub(super) struct Table {
    pub subject: Span,
    /// Behind the opening brace.
    pub first_arm: usize,
    /// What it looks for.
    pub keys: Vec<Span>,
}

/// Where the file can load the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opening {
    /// In PHP code, behind something that is complete.
    Code(usize),
    /// In front of the closing tag that ends a statement.
    Unended(usize),
    /// In the text in front of a `<?=`.
    Text(usize),
}

#[derive(Default)]
pub(super) struct Places {
    /// Nothing when there is no code.
    pub opening: Option<Opening>,
    /// Where the test of a `for` without one goes, by the span of its header.
    pub for_tests: HashMap<Span, usize>,
    /// By the span of the `finally`.
    pub finals: HashMap<Span, Finally>,
    /// Calls and `yield`s that stand where PHP can want a reference, or that such a thing is reached through.
    pub arguments: HashSet<Span>,
    /// Every `assert` with its condition alone, in the order of the source.
    pub asserts: Vec<Span>,
    /// What runs when it is called and not when the file is loaded, and every class. Not those in
    /// another one, in the order of the source.
    functions: Vec<Span>,
    pub tables: Vec<Table>,
    /// By where the arrow starts.
    pub null_safe: HashMap<usize, NullSafe>,
    /// There is a static property or a static variable in a function.
    pub has_statics: bool,
}

impl Places {
    pub(super) fn of(program: &Program<'_>) -> Self {
        let mut places = Places {
            opening: opening(program),
            ..Places::default()
        };
        places.walk_program(program, &mut ());
        places
    }

    /// The outermost `assert` around `span`.
    pub(super) fn assert_around(&self, span: Span) -> Option<Span> {
        let next = self.asserts.partition_point(|a| a.start <= span.start);
        let around = *self.asserts.get(next.checked_sub(1)?)?;
        (span.end <= around.end && span != around).then_some(around)
    }

    pub(super) fn is_in_function(&self, span: Span) -> bool {
        let next = self.functions.partition_point(|f| f.start <= span.start);
        let before = next.checked_sub(1).map(|at| self.functions[at]);
        before.is_some_and(|function| span.end <= function.end)
    }

    fn function(&mut self, span: Span) {
        if !self.is_in_function(span) {
            self.functions.push(span);
        }
    }

    fn argument(&mut self, value: &Expression<'_>) {
        let mut at = value.unparenthesized();
        loop {
            at = match at {
                // PHP takes these where it wants a reference, with a notice for most of them.
                Expression::Call(_) | Expression::Yield(_) => {
                    self.arguments.insert(span_of(at));
                    return;
                }
                Expression::ArrayAccess(node) => node.array,
                Expression::Access(Access::Property(node)) => node.object,
                _ => return,
            }
            .unparenthesized();
        }
    }
}

/// Whether PHP can look this up in a table, as far as the text shows: a constant can be a number
/// as well.
fn is_key(it: &Expression<'_>) -> bool {
    match it.unparenthesized() {
        Expression::Literal(Literal::Integer(_) | Literal::String(_)) => true,
        Expression::UnaryPrefix(node) => {
            matches!(
                node.operator,
                UnaryPrefixOperator::Negation(_) | UnaryPrefixOperator::Plus(_)
            ) && matches!(node.operand, Expression::Literal(Literal::Integer(_)))
        }
        _ => false,
    }
}

/// Between the braces of a block.
fn inside(block: &Block<'_>) -> Span {
    Span {
        start: span_of(&block.left_brace).end,
        end: span_of(&block.right_brace).start,
    }
}

/// `declare` and `namespace` have to come first, so the helper is loaded behind them. It goes
/// right behind what is there and not in front of what follows, which can have a comment that
/// PHP keeps with it.
fn opening(program: &Program<'_>) -> Option<Opening> {
    let behind = |terminator: &Terminator<'_>| match terminator {
        Terminator::ClosingTag(tag) | Terminator::TagPair(tag, ..) => {
            Opening::Unended(span_of(tag).start)
        }
        other => Opening::Code(span_of(other).end),
    };
    let mut found = None;
    for statement in program.statements.nodes {
        match statement {
            Statement::OpeningTag(tag) => {
                let tag = match tag {
                    OpeningTag::Full(tag) => span_of(tag).start + "<?php".len(),
                    OpeningTag::Short(tag) => span_of(tag).start + "<?".len(),
                };
                found.get_or_insert(Opening::Code(tag));
            }
            Statement::Inline(_) | Statement::ClosingTag(_) | Statement::Noop(_) => {}
            Statement::Declare(node) => match &node.body {
                DeclareBody::Statement(Statement::Noop(end)) => {
                    found = Some(Opening::Code(span_of(end).end));
                }
                DeclareBody::Statement(Statement::ClosingTag(tag)) => {
                    found = Some(Opening::Unended(span_of(tag).start));
                }
                _ => break,
            },
            Statement::Namespace(node) => {
                found = Some(match &node.body {
                    NamespaceBody::Implicit(body) => behind(&body.terminator),
                    NamespaceBody::BraceDelimited(body) => Opening::Code(inside(body).start),
                });
                break;
            }
            Statement::EchoTag(node) => {
                found.get_or_insert(Opening::Text(span_of(node).start));
                break;
            }
            _ => break,
        }
    }
    found
}

impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for Places {
    fn walk_in_function(&mut self, node: &'ast Function<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_closure(&mut self, node: &'ast Closure<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_arrow_function(&mut self, node: &'ast ArrowFunction<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_class(&mut self, node: &'ast Class<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_interface(&mut self, node: &'ast Interface<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_trait(&mut self, node: &'ast Trait<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_enum(&mut self, node: &'ast Enum<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_anonymous_class(&mut self, node: &'ast AnonymousClass<'arena>, _: &mut ()) {
        self.function(span_of(node));
    }

    fn walk_in_static(&mut self, _: &'ast Static<'arena>, _: &mut ()) {
        self.has_statics = true;
    }

    fn walk_in_plain_property(&mut self, node: &'ast PlainProperty<'arena>, _: &mut ()) {
        self.has_statics |= node.modifiers.contains_static();
    }

    fn walk_in_hooked_property(&mut self, node: &'ast HookedProperty<'arena>, _: &mut ()) {
        self.has_statics |= node.modifiers.contains_static();
    }

    fn walk_in_for(&mut self, node: &'ast For<'arena>, _: &mut ()) {
        if node.conditions.is_empty() {
            let header = Span {
                start: span_of(&node.r#for).start,
                end: span_of(&node.right_parenthesis).end,
            };
            let at = span_of(&node.conditions_semicolon).start;
            self.for_tests.insert(header, at);
        }
    }

    fn walk_in_try(&mut self, node: &'ast Try<'arena>, _: &mut ()) {
        if let Some(last) = &node.finally_clause {
            let caught = node.catch_clauses.iter().map(|clause| &clause.block);
            let parts = Finally {
                before: std::iter::once(&node.block)
                    .chain(caught)
                    .map(inside)
                    .collect(),
                last: inside(&last.block),
            };
            self.finals.insert(span_of(last), parts);
        }
    }

    fn walk_in_argument_list(&mut self, node: &'ast ArgumentList<'arena>, _: &mut ()) {
        for argument in node.arguments.iter() {
            self.argument(argument.value());
        }
    }

    fn walk_in_partial_argument_list(
        &mut self,
        node: &'ast PartialArgumentList<'arena>,
        _: &mut (),
    ) {
        for argument in node.arguments.iter() {
            match argument {
                PartialArgument::Positional(argument) => self.argument(argument.value),
                PartialArgument::Named(argument) => self.argument(argument.value),
                _ => {}
            }
        }
    }

    fn walk_in_match(&mut self, node: &'ast Match<'arena>, _: &mut ()) {
        let mut keys = Vec::new();
        for arm in node.arms.iter() {
            match arm {
                MatchArm::Expression(arm) if arm.conditions.iter().all(|it| is_key(it)) => {
                    keys.extend(arm.conditions.iter().map(|it| span_of(*it)));
                }
                _ => return,
            }
        }
        // PHP makes no table for one.
        if keys.len() < 2 {
            return;
        }
        self.tables.push(Table {
            subject: span_of(node.expression),
            first_arm: span_of(&node.left_brace).end,
            keys,
        });
    }

    fn walk_in_null_safe_property_access(
        &mut self,
        node: &'ast NullSafePropertyAccess<'arena>,
        _: &mut (),
    ) {
        let at = span_of(&node.question_mark_arrow).start;
        self.null_safe.insert(at, NullSafe::property(node));
    }

    fn walk_in_null_safe_method_call(
        &mut self,
        node: &'ast NullSafeMethodCall<'arena>,
        _: &mut (),
    ) {
        let at = span_of(&node.question_mark_arrow).start;
        self.null_safe.insert(at, NullSafe::method(node));
    }

    fn walk_in_function_call(&mut self, node: &'ast FunctionCall<'arena>, _: &mut ()) {
        let Expression::Identifier(name) = node.function else {
            return;
        };
        let name = name.value();
        let name = name.strip_prefix(b"\\").unwrap_or(name);
        let span = span_of(node);
        let is_inside = self.asserts.last().is_some_and(|last| span.end <= last.end);
        let is_assert = name.eq_ignore_ascii_case(b"assert");
        if is_assert && node.argument_list.arguments.len() == 1 && !is_inside {
            self.asserts.push(span);
        }
    }
}
