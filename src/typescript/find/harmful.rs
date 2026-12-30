//! What does more than give a value: `covered` asks whether leaving a test out leaves out one of
//! these.

use super::*;

/// Functions of the language that only give an answer.
const FUNCTIONS: [&str; 5] = ["Boolean", "Number", "String", "isFinite", "isNaN"];

const OF_OBJECTS: [(&str, &str); 11] = [
    ("Array", "isArray"),
    ("Math", "max"),
    ("Math", "min"),
    ("Number", "isFinite"),
    ("Number", "isInteger"),
    ("Number", "isNaN"),
    ("Number", "isSafeInteger"),
    ("Object", "entries"),
    ("Object", "hasOwn"),
    ("Object", "keys"),
    ("Object", "values"),
];

/// Methods that only give an answer, whatever they are called on. A name that a project would also
/// give to something with an effect is not here: `cache.get`, `room.join`, `pane.split`.
const METHODS: [&str; 17] = [
    "charAt",
    "charCodeAt",
    "codePointAt",
    "endsWith",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "lastIndexOf",
    "slice",
    "startsWith",
    "substring",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
];

/// These call what they are given, so that has to be written out.
const CALLS_BACK: [&str; 6] = ["every", "filter", "find", "findIndex", "map", "some"];

/// The code in a file that does more than give a value, in the order of the text. A property is not
/// in it, though reading one can raise or run a getter: a test that only expects that catches
/// "always true" and "always false", and then what they cover is passed over.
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

/// With `g` or `y` it remembers where it was.
fn is_plain_regex(it: &Expression<'_>) -> bool {
    matches!(it.without_parentheses(), Expression::RegExpLiteral(it)
        if !it.regex.flags.intersects(RegExpFlags::G | RegExpFlags::Y))
}

fn is_harmless(it: &CallExpression<'_>) -> bool {
    let member = match it.callee.get_inner_expression() {
        Expression::Identifier(name) => return FUNCTIONS.contains(&name.name.as_str()),
        Expression::StaticMemberExpression(member) => member,
        _ => return false,
    };
    let name = member.property.name.as_str();
    if let Expression::Identifier(object) = &member.object
        && OF_OBJECTS.contains(&(object.name.as_str(), name))
    {
        return true;
    }
    let first = it.arguments.first();
    match name {
        "test" => is_plain_regex(&member.object),
        "match" => (first.and_then(Argument::as_expression)).is_some_and(is_plain_regex),
        _ if CALLS_BACK.contains(&name) => matches!(
            first,
            Some(Argument::ArrowFunctionExpression(_) | Argument::FunctionExpression(_))
        ),
        _ => METHODS.contains(&name),
    }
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
