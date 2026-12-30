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

/// The code that does more than give a value. A property is not in it, though reading one can raise
/// or run a getter: a test that only expects that catches "always true" and "always false", and
/// then what they cover is passed over.
///
/// The code that one call can run more than once is found on the way.
pub(super) fn harmful_in(program: &Program<'_>) -> (Harmful, Repeated) {
    let mut found = Collector::default();
    found.visit_program(program);
    (Harmful::new(found.harmful), Repeated::new(found.repeated))
}

#[derive(Default)]
struct Collector {
    harmful: Vec<Span>,
    repeated: Vec<Span>,
    /// How many functions, arguments of a call, tagged templates and JSX elements are around this place.
    around: usize,
}

impl Collector {
    fn function(&mut self, span: Span, walk: impl FnOnce(&mut Self)) {
        if self.around > 0 {
            self.repeated.push(span);
        }
        self.around += 1;
        walk(self);
        self.around -= 1;
    }

    /// Each object that is made asks what is in a field. A static one is asked once, with the class.
    fn field(&mut self, is_static: bool, value: Option<&Expression<'_>>) {
        if let Some(value) = value
            && !is_static
            && self.around > 0
        {
            self.repeated.push(span_of(value.span()));
        }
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

impl<'a> Visit<'a> for Collector {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if !is_harmless(it) {
            self.harmful.push(span_of(it.span));
        }
        self.visit_expression(&it.callee);
        self.visit_arguments(&it.arguments);
    }

    fn visit_arguments(&mut self, it: &oxc_allocator::Vec<'a, Argument<'a>>) {
        self.around += 1;
        walk::walk_arguments(self, it);
        self.around -= 1;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.function(span_of(it.span), |this| {
            walk::walk_function(this, it, flags)
        });
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.function(span_of(it.span), |this| {
            walk::walk_arrow_function_expression(this, it);
        });
    }

    fn visit_while_statement(&mut self, it: &WhileStatement<'a>) {
        self.repeated.push(span_of(it.span));
        walk::walk_while_statement(self, it);
    }

    fn visit_do_while_statement(&mut self, it: &DoWhileStatement<'a>) {
        self.repeated.push(span_of(it.span));
        walk::walk_do_while_statement(self, it);
    }

    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        let mut span = span_of(it.span);
        if let Some(init) = &it.init {
            span.start = span_of(init.span()).end;
        }
        self.repeated.push(span);
        walk::walk_for_statement(self, it);
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.repeated.push(span_of(it.left.span()));
        self.repeated.push(span_of(it.body.span()));
        walk::walk_for_in_statement(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.repeated.push(span_of(it.left.span()));
        self.repeated.push(span_of(it.body.span()));
        walk::walk_for_of_statement(self, it);
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        self.field(it.r#static, it.value.as_ref());
        walk::walk_property_definition(self, it);
    }

    fn visit_accessor_property(&mut self, it: &AccessorProperty<'a>) {
        self.field(it.r#static, it.value.as_ref());
        walk::walk_accessor_property(self, it);
    }

    /// It becomes a call, with what is in it as arguments.
    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        self.around += 1;
        walk::walk_jsx_element(self, it);
        self.around -= 1;
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.harmful.push(span_of(it.span));
        self.visit_expression(&it.callee);
        self.visit_arguments(&it.arguments);
    }

    fn visit_tagged_template_expression(&mut self, it: &TaggedTemplateExpression<'a>) {
        self.harmful.push(span_of(it.span));
        self.visit_expression(&it.tag);
        self.around += 1;
        self.visit_template_literal(&it.quasi);
        self.around -= 1;
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_import_expression(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_assignment_expression(self, it);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_update_expression(self, it);
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        if it.operator.is_delete() {
            self.harmful.push(span_of(it.span));
        }
        walk::walk_unary_expression(self, it);
    }

    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_await_expression(self, it);
    }

    fn visit_yield_expression(&mut self, it: &YieldExpression<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_yield_expression(self, it);
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        self.harmful.push(span_of(it.span));
        walk::walk_class(self, it);
    }
}
