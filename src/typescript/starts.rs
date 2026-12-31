//! Where statements begin that are an expression, for writing a change into the file as text. A
//! line without a semicolon goes on with the next one when that begins with a bracket.

use super::parse::{STACK_BYTES, parse};
use crate::stack::on_stack;
use oxc_allocator::{Allocator, Vec as ArenaVec};
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Start {
    /// Where the expression ends.
    pub end: usize,
    /// What stands before it in its list has no semicolon at its end.
    pub is_open: bool,
}

/// By where they begin. Without those that are the only one behind an `if` or the like: nothing
/// that ends in a value stands before them, and a semicolon would take their place.
pub(crate) fn starts(source: &str, path: &Path) -> HashMap<usize, Start> {
    let found = on_stack(STACK_BYTES, || {
        let allocator = Allocator::default();
        let program = parse(&allocator, source, path).ok()?;
        let mut walk = Starts {
            source,
            all: HashMap::new(),
            after_directive: false,
        };
        walk.visit_program(&program);
        Some(walk.all)
    });
    found.ok().flatten().unwrap_or_default()
}

struct Starts<'s> {
    source: &'s str,
    all: HashMap<usize, Start>,
    /// The next list stands behind a `'use strict'` without a semicolon.
    after_directive: bool,
}

impl Starts<'_> {
    fn is_open(&self, before: Span) -> bool {
        !self.source[..before.end as usize].ends_with(';')
    }

    fn directives(&mut self, all: &[Directive<'_>]) {
        self.after_directive = all.last().is_some_and(|last| self.is_open(last.span));
    }
}

impl<'a> Visit<'a> for Starts<'_> {
    fn visit_program(&mut self, it: &Program<'a>) {
        self.directives(&it.directives);
        walk::walk_program(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        self.directives(&it.directives);
        walk::walk_function_body(self, it);
    }

    fn visit_statements(&mut self, it: &ArenaVec<'a, Statement<'a>>) {
        let mut is_open = std::mem::take(&mut self.after_directive);
        for statement in it {
            if let Statement::ExpressionStatement(node) = statement {
                let end = node.expression.span().end as usize;
                let start = Start { end, is_open };
                self.all.insert(node.span.start as usize, start);
            }
            is_open = self.is_open(statement.span());
        }
        walk::walk_statements(self, it);
    }
}
