//! What does more than give a value: `covered` asks whether leaving a test out leaves out one of
//! these.

use super::*;

/// Methods and functions that only give an answer, by name. A project can give one of its own the
/// same name, so only names that hardly mean anything else are here.
const HARMLESS: [&str; 38] = [
    "Boolean",
    "Number",
    "String",
    "at",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "concat",
    "endsWith",
    "entries",
    "get",
    "has",
    "hasOwn",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "isArray",
    "isFinite",
    "isInteger",
    "isNaN",
    "isSafeInteger",
    "join",
    "keys",
    "lastIndexOf",
    "match",
    "max",
    "min",
    "slice",
    "split",
    "startsWith",
    "substring",
    "test",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
];

/// These call what they are given, so that has to be written out.
const CALLS_BACK: [&str; 6] = ["every", "filter", "find", "findIndex", "map", "some"];

/// The code in a file that does more than give a value, in the order of the text.
#[derive(Default)]
pub(super) struct Harmful(Vec<Range>);

impl Harmful {
    pub(super) fn of(program: &Program<'_>) -> Harmful {
        let mut found = Harmful::default();
        found.visit_program(program);
        found.0.sort_unstable_by_key(|range| range.start);
        found
    }

    pub(super) fn is_in(&self, range: Range) -> bool {
        let first = self.0.partition_point(|it| it.start < range.start);
        (self.0[first..].iter())
            .take_while(|it| it.start < range.end)
            .any(|it| it.end <= range.end)
    }
}

fn is_harmless(it: &CallExpression<'_>) -> bool {
    let name = match it.callee.get_inner_expression() {
        Expression::Identifier(name) => name.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return false,
    };
    let is_written_out = |argument: &Argument<'_>| {
        matches!(
            argument,
            Argument::ArrowFunctionExpression(_) | Argument::FunctionExpression(_)
        )
    };
    HARMLESS.contains(&name)
        || CALLS_BACK.contains(&name) && it.arguments.first().is_some_and(is_written_out)
}

impl<'a> Visit<'a> for Harmful {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if !is_harmless(it) {
            self.0.push(it.span);
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.0.push(it.span);
        walk::walk_new_expression(self, it);
    }

    fn visit_tagged_template_expression(&mut self, it: &TaggedTemplateExpression<'a>) {
        self.0.push(it.span);
        walk::walk_tagged_template_expression(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.0.push(it.span);
        walk::walk_import_expression(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.0.push(it.span);
        walk::walk_assignment_expression(self, it);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        self.0.push(it.span);
        walk::walk_update_expression(self, it);
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        if it.operator.is_delete() {
            self.0.push(it.span);
        }
        walk::walk_unary_expression(self, it);
    }

    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.0.push(it.span);
        walk::walk_await_expression(self, it);
    }

    fn visit_yield_expression(&mut self, it: &YieldExpression<'a>) {
        self.0.push(it.span);
        walk::walk_yield_expression(self, it);
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        self.0.push(it.span);
        walk::walk_class(self, it);
    }
}
