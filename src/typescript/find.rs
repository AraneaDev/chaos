//! Finds the places in TypeScript and JavaScript source where a mutant can be made.
//!
//! The walk is a pre-order walk, so a node emits its own mutants before those of its
//! children, as in `python::find`. Each family of mutators has its own file. A change to an
//! operator keeps the operands it had, with brackets around them where the new operator needs
//! those. A replacement of an expression is shown without brackets around the whole, so
//! whoever writes it into a file puts them there.

mod blocks;
mod calls;
mod conditions;
mod harmful;
mod literals;
mod operators;
mod regexes;
#[cfg(test)]
mod testing;

use super::parse::{STACK_BYTES, parse};
use crate::covered::{Harmful, Kind, Repeated, Side, Test, Values};
use crate::find::{
    FindError, FindOptions, Found, LineStarts, SyntaxFailure, line_starts, normalise, numbered,
};
use crate::mutant::{Answer, Mutant, Mutator, Place, Skipped, Span};
use crate::stack::on_stack;
use blocks::{Around, gives_values};
use calls::dot_after;
use conditions::{Role, Steps, is_signed_number};
use harmful::harmful_in;
use literals::{is_named, is_string, looks_up_name};
use operators::side_role;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span as Range};
use oxc_syntax::scope::ScopeFlags;
use std::collections::HashMap;
use std::path::Path;

pub fn find_mutants(source: &str, path: &Path, options: &FindOptions) -> Result<Found, FindError> {
    on_stack(STACK_BYTES, || find_in(source, path, options))
        .map_err(|_| FindError::NoThread)?
        .map_err(FindError::Syntax)
}

fn find_in(source: &str, path: &Path, options: &FindOptions) -> Result<Found, SyntaxFailure> {
    let allocator = Allocator::default();
    let program = parse(&allocator, source, path)?;
    let mut finder = Finder::new(source, &program, options);
    let repeated;
    (finder.harmful, repeated) = harmful_in(&program);
    finder.visit_program(&program);
    Ok(Found {
        mutants: numbered(finder.mutants),
        skipped: finder.skipped,
        tests: finder.tests,
        repeated,
    })
}

const LONG_CHAIN: &str = "one of more than 200 operators or calls in a row";

/// How many operators and calls around another one still let it have mutants. Each mutant
/// holds the whole text of its operator, which adds up in a long chain.
const MAX_OPERATORS: usize = 200;

/// What a function that gives back a value becomes.
pub(super) const EMPTY_ARROW: &str = "() => undefined";

/// A byte order mark is no part of the first line.
const BOM: &str = "\u{feff}";

struct Finder<'s> {
    source: &'s str,
    comments: Vec<Range>,
    options: &'s FindOptions,
    lines: LineStarts,
    /// The line and the offset of the last mutant, and the characters before it on that line. A
    /// line can hold a whole file, so they are not counted anew for each mutant.
    column: (u32, usize, usize),
    scope: Vec<String>,
    /// The name that the function or class at hand gets from what it is assigned to.
    name: Option<String>,
    /// How many operators and calls the walk is inside of, brackets or not.
    operators: usize,
    /// Set just before the walk goes to an expression.
    role: Role,
    /// The same, for an expression whose value goes nowhere, so all that counts is what it does.
    unused: bool,
    /// The loops and switches around, the nearest last.
    around: Vec<Around>,
    /// Whether the class at hand gives values to its fields.
    class_gives_values: bool,
    /// The body of a constructor that cannot be emptied.
    kept_body: Option<Range>,
    /// The call that is taken away together with its statement.
    removed: Option<Range>,
    /// Of the numbers whose truth alone counts, by where they start, the changes that matter.
    truth_only: HashMap<u32, Steps>,
    /// True while a default value of a parameter is recorded.
    default_value: bool,
    /// As in `Mutant`, for the comparison at hand.
    compared: Option<(&'static str, &'static str)>,
    /// As in `Mutant`, for the next one.
    answer: Option<Answer>,
    /// The row whose sides come next, or the one that the next expression is a side of.
    side: Option<Side>,
    harmful: Harmful,
    tests: Vec<Test>,
    mutants: Vec<Mutant>,
    skipped: Vec<Skipped>,
}

impl<'s> Finder<'s> {
    fn new(source: &'s str, program: &Program<'_>, options: &'s FindOptions) -> Self {
        Finder {
            source,
            comments: program.comments.iter().map(|c| c.span).collect(),
            options,
            lines: line_starts(source),
            column: (0, 0, 0),
            scope: Vec::new(),
            name: None,
            operators: 0,
            role: Role::Value,
            unused: false,
            around: Vec::new(),
            class_gives_values: false,
            kept_body: None,
            removed: None,
            truth_only: HashMap::new(),
            default_value: false,
            compared: None,
            answer: None,
            side: None,
            harmful: Harmful::default(),
            tests: Vec::new(),
            mutants: Vec::new(),
            skipped: Vec::new(),
        }
    }

    // Source helpers.

    fn text(&self, range: Range) -> &'s str {
        &self.source[range.start as usize..range.end as usize]
    }

    /// The offset of the first code at or after `at`: past white space and comments.
    fn code_from(&self, mut at: u32) -> u32 {
        loop {
            let rest = &self.source[at as usize..];
            at += (rest.len() - rest.trim_start_matches(is_space).len()) as u32;
            match self.comments.binary_search_by_key(&at, |c| c.start) {
                Ok(index) => at = self.comments[index].end,
                Err(_) => return at,
            }
        }
    }

    /// The range of `word`, which is the first code after `after`.
    fn word_after(&self, after: u32, word: &str) -> Option<Range> {
        let start = self.code_from(after);
        self.source[start as usize..]
            .starts_with(word)
            .then(|| Range::sized(start, word.len() as u32))
    }

    /// The text of `range` with `edits` applied and comments removed.
    fn splice(&self, range: Range, edits: &[(Range, String)]) -> String {
        let mut changes: Vec<(Range, &str)> =
            edits.iter().map(|(r, text)| (*r, text.as_str())).collect();
        let first = self.comments.partition_point(|c| c.start < range.start);
        changes.extend(
            (self.comments[first..].iter())
                .take_while(|c| c.end <= range.end)
                .filter(|c| {
                    !edits
                        .iter()
                        .any(|(r, _)| c.start < r.end && r.start < c.end)
                })
                .map(|c| (*c, self.instead_of_comment(*c))),
        );
        changes.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::new();
        let mut at = range.start;
        for (r, text) in changes {
            out.push_str(self.text(Range::new(at, r.start)));
            out.push_str(text);
            at = r.end;
        }
        out.push_str(self.text(Range::new(at, range.end)));
        out
    }

    /// A comment keeps what stands around it apart, and a line end in it can end a statement.
    fn instead_of_comment(&self, comment: Range) -> &'static str {
        let before = self.source[..comment.start as usize].ends_with(is_space);
        let after = self.source[comment.end as usize..].starts_with(is_space);
        if self.text(comment).contains('\n') {
            "\n"
        } else if before || after {
            ""
        } else {
            " "
        }
    }

    // Recording.

    /// Whether a chain is too long for mutants at this place, which is then noted.
    fn too_long(&mut self, mutator: Mutator, range: Range) -> bool {
        let long = self.operators > MAX_OPERATORS;
        if long && self.wanted(mutator) {
            let line = self.lines.line_of(range.start as usize);
            self.skipped.push(Skipped {
                line,
                span: span_of(range),
                mutator,
                reason: LONG_CHAIN,
            });
        }
        long
    }

    fn wanted(&self, mutator: Mutator) -> bool {
        !self.options.off.contains(&mutator)
    }

    /// The column of an offset on this line, from 1.
    fn column_of(&mut self, at: usize, line: u32) -> u32 {
        let mut line_start = self.lines.start_of(line);
        if line_start == 0 && self.source.starts_with(BOM) {
            line_start = BOM.len().min(at);
        }
        let count = |from: usize, to: usize| self.source[from..to].chars().count();
        let (last_line, last, before) = self.column;
        let before = if last_line != line || (at < last && at - line_start < last - at) {
            count(line_start, at)
        } else if at < last {
            before - count(at, last)
        } else {
            before + count(last, at)
        };
        self.column = (line, at, before);
        before as u32 + 1
    }

    fn emit(&mut self, mutator: Mutator, range: Range, replacement: String) {
        let original = normalise(self.text(range));
        self.emit_full(mutator, range, original, replacement, Place::Expression);
    }

    /// As `emit`, for a change that does this to a test.
    fn emit_as(&mut self, answer: Answer, mutator: Mutator, range: Range, replacement: String) {
        self.answer = Some(answer);
        self.emit(mutator, range, replacement);
    }

    fn emit_full(
        &mut self,
        mutator: Mutator,
        range: Range,
        original: String,
        replacement: String,
        place: Place,
    ) {
        let answer = self.answer.take();
        let start = range.start as usize;
        let line = self.lines.line_of(start);
        if !self.wanted(mutator) || replacement == self.text(range) {
            return;
        }
        let column = self.column_of(start, line);
        self.mutants.push(Mutant {
            id: 0,
            mutator,
            line,
            column,
            function: if self.scope.is_empty() {
                "<module>".to_string()
            } else {
                self.scope.join(".")
            },
            original,
            replacement,
            span: span_of(range),
            place,
            default_value: self.default_value,
            compared: self.compared,
            answer,
            written: None,
        });
    }

    // Walking.

    /// Walks to what an operator or a call works on.
    fn operand(&mut self, walk: impl FnOnce(&mut Self)) {
        self.operators += 1;
        walk(self);
        self.operators -= 1;
    }

    /// Walks to code that is no part of the operators around it, such as the body of a
    /// function.
    fn apart(&mut self, walk: impl FnOnce(&mut Self)) {
        let before = std::mem::take(&mut self.operators);
        walk(self);
        self.operators = before;
    }

    /// Walks inside a function or class of this name, if it has one.
    fn scoped(&mut self, name: Option<String>, walk: impl FnOnce(&mut Self)) {
        let named = name.is_some();
        self.scope.extend(name);
        // No jump leaves a function.
        let around = std::mem::take(&mut self.around);
        self.apart(walk);
        self.around = around;
        if named {
            self.scope.pop();
        }
    }

    /// Walks `value`, which gets its name from what it is assigned to when it is a function or
    /// a class.
    fn named(
        &mut self,
        name: Option<String>,
        value: &Expression<'_>,
        walk: impl FnOnce(&mut Self),
    ) {
        if matches!(
            value.get_inner_expression(),
            Expression::FunctionExpression(_)
                | Expression::ArrowFunctionExpression(_)
                | Expression::ClassExpression(_)
        ) {
            self.name = name;
        }
        walk(self);
        self.name = None;
    }
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn span_of(range: Range) -> Span {
    Span {
        start: range.start as usize,
        end: range.end as usize,
    }
}

fn key_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(name) => Some(name.name.to_string()),
        PropertyKey::PrivateIdentifier(name) => Some(format!("#{}", name.name)),
        PropertyKey::StaticStringLiteral(name) => name.value.as_str().map(str::to_string),
        _ => None,
    }
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_expression(&mut self, it: &Expression<'a>) {
        let role = std::mem::take(&mut self.role);
        let unused = std::mem::take(&mut self.unused);
        let is_value = role == Role::Value && !unused;
        let side = self.side.take();
        self.note_test(it, role, side);
        match it {
            // Brackets change nothing about what an expression is for.
            Expression::ParenthesizedExpression(_) => {
                self.role = role;
                self.side = side;
                self.unused = unused;
            }
            Expression::LogicalExpression(node) => {
                self.constants(node.span, role);
                self.sides_turned_around(it, node, role, unused);
                self.unused = unused;
            }
            Expression::ConditionalExpression(_) | Expression::SequenceExpression(_) => {
                self.unused = unused;
            }
            Expression::BinaryExpression(node)
                if node.operator.is_compare()
                    || node.operator.is_equality()
                    || node.operator.is_relational() =>
            {
                self.constants(node.span, role);
                if is_value && node.operator.is_relational() {
                    self.turned_around(it);
                }
            }
            Expression::PrivateInExpression(_) if is_value => self.turned_around(it),
            _ => {}
        }
        walk::walk_expression(self, it);
    }

    fn visit_binary_expression(&mut self, it: &BinaryExpression<'a>) {
        self.binary(it);
        self.operand(|this| walk::walk_binary_expression(this, it));
    }

    fn visit_logical_expression(&mut self, it: &LogicalExpression<'a>) {
        let unused = std::mem::take(&mut self.unused);
        // Just noted, unless it is a `??`.
        let row = self.tests.len().wrapping_sub(1);
        let is_row = !it.operator.is_coalesce();
        self.logical(it);
        for (side, is_last) in [(&it.left, false), (&it.right, true)] {
            self.role = side_role(it.operator);
            self.unused = unused && is_last;
            self.side = is_row.then_some(Side { row, is_last });
            self.operand(|this| this.visit_expression(side));
        }
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        self.unary(it);
        self.not(it);
        if it.operator.is_not() {
            self.role = Role::Negated;
        }
        self.unused = it.operator.is_void();
        self.operand(|this| walk::walk_unary_expression(this, it));
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        self.update(it);
        walk::walk_update_expression(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.assignment(it);
        self.visit_assignment_target(&it.left);
        let name = it.left.get_identifier_name().map(|name| name.to_string());
        self.named(name, &it.right, |this| this.visit_expression(&it.right));
    }

    // Tests and values.

    fn visit_if_statement(&mut self, it: &IfStatement<'a>) {
        self.tested(&it.test, false);
        self.visit_statement(&it.consequent);
        if let Some(alternate) = &it.alternate {
            self.visit_statement(alternate);
        }
    }

    fn visit_conditional_expression(&mut self, it: &ConditionalExpression<'a>) {
        let unused = std::mem::take(&mut self.unused);
        self.tested(&it.test, false);
        for branch in [&it.consequent, &it.alternate] {
            self.unused = unused;
            self.visit_expression(branch);
        }
    }

    fn visit_sequence_expression(&mut self, it: &SequenceExpression<'a>) {
        let unused = std::mem::take(&mut self.unused);
        for (index, expression) in it.expressions.iter().enumerate() {
            self.unused = unused || index + 1 < it.expressions.len();
            self.visit_expression(expression);
        }
    }

    fn visit_while_statement(&mut self, it: &WhileStatement<'a>) {
        self.tested(&it.test, true);
        self.inside(Around::Loop, |this| this.visit_statement(&it.body));
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.visit_for_statement_left(&it.left);
        self.visit_expression(&it.right);
        self.inside(Around::Loop, |this| this.visit_statement(&it.body));
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.visit_for_statement_left(&it.left);
        self.visit_expression(&it.right);
        self.inside(Around::Loop, |this| this.visit_statement(&it.body));
    }

    fn visit_do_while_statement(&mut self, it: &DoWhileStatement<'a>) {
        self.inside(Around::Loop, |this| this.visit_statement(&it.body));
        self.tested(&it.test, true);
    }

    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        if it.test.is_none() {
            self.endless_for(it);
        }
        if let Some(init) = &it.init {
            self.unused = init.as_expression().is_some();
            self.visit_for_statement_init(init);
        }
        if let Some(test) = &it.test {
            self.tested(test, true);
        }
        if let Some(update) = &it.update {
            self.unused = true;
            self.visit_expression(update);
        }
        self.inside(Around::Loop, |this| this.visit_statement(&it.body));
    }

    fn visit_boolean_literal(&mut self, it: &BooleanLiteral) {
        self.emit(Mutator::Boolean, it.span, (!it.value).to_string());
    }

    fn visit_numeric_literal(&mut self, it: &NumericLiteral<'a>) {
        self.number(it);
    }

    fn visit_big_int_literal(&mut self, it: &BigIntLiteral<'a>) {
        self.big_number(it);
    }

    fn visit_formal_parameter(&mut self, it: &FormalParameter<'a>) {
        self.visit_decorators(&it.decorators);
        self.visit_binding_pattern(&it.pattern);
        if let Some(default) = &it.initializer {
            self.parameter_default(default);
        }
    }

    fn visit_expression_statement(&mut self, it: &ExpressionStatement<'a>) {
        // A number or a text by itself is thrown away, so changing it changes nothing.
        if !is_signed_number(&it.expression) && !is_string(&it.expression) {
            self.lone_call(it);
            self.unused = true;
            walk::walk_expression_statement(self, it);
        }
    }

    // Blocks and jumps.

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        self.function_body(it);
        self.visit_statements(&it.statements);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.block(it);
        self.visit_statements(&it.body);
    }

    fn visit_static_block(&mut self, it: &StaticBlock<'a>) {
        self.static_block(it);
        self.visit_statements(&it.body);
    }

    fn visit_switch_statement(&mut self, it: &SwitchStatement<'a>) {
        self.visit_expression(&it.discriminant);
        self.inside(Around::Switch, |this| this.visit_switch_cases(&it.cases));
    }

    fn visit_switch_case(&mut self, it: &SwitchCase<'a>) {
        self.case(it);
        walk::walk_switch_case(self, it);
    }

    fn visit_labeled_statement(&mut self, it: &LabeledStatement<'a>) {
        self.labeled(it);
    }

    fn visit_break_statement(&mut self, it: &BreakStatement<'a>) {
        self.jump(it.span, it.label.as_ref(), "break");
    }

    fn visit_continue_statement(&mut self, it: &ContinueStatement<'a>) {
        self.jump(it.span, it.label.as_ref(), "continue");
    }

    // Calls.

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if it.optional {
            self.chain(it.span, &it.callee, "");
        }
        self.call(it);
        self.array_call(it.span, "", &it.callee, &it.arguments);
        self.regex_text(&it.callee, &it.arguments);
        self.operand(|this| this.visit_expression(&it.callee));
        if looks_up_name(it) {
            let others = (it.arguments.iter())
                .filter(|argument| !argument.as_expression().is_some_and(is_string));
            for argument in others {
                self.apart(|this| this.visit_argument(argument));
            }
        } else {
            self.visit_arguments(&it.arguments);
        }
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if it.optional {
            self.chain(it.span, &it.object, dot_after(&it.object));
        }
        self.operand(|this| this.visit_expression(&it.object));
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        if it.optional {
            self.chain(it.span, &it.object, dot_after(&it.object));
        }
        self.operand(|this| this.visit_expression(&it.object));
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        if it.optional {
            self.chain(it.span, &it.object, "");
        }
        self.operand(|this| this.visit_expression(&it.object));
        self.apart(|this| this.visit_expression(&it.expression));
    }

    fn visit_throw_statement(&mut self, it: &ThrowStatement<'a>) {
        self.throw(it);
        walk::walk_throw_statement(self, it);
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'a>) {
        if let Some(value) = &it.argument {
            self.returned(value);
            self.visit_expression(value);
        }
    }

    fn visit_arrow_function_body(&mut self, it: &ArrowFunctionBody<'a>) {
        if let Some(value) = it.as_expression() {
            self.returned(value);
        }
        walk::walk_arrow_function_body(self, it);
    }

    // Literals.

    fn visit_array_expression(&mut self, it: &ArrayExpression<'a>) {
        self.array(it);
        walk::walk_array_expression(self, it);
    }

    fn visit_object_expression(&mut self, it: &ObjectExpression<'a>) {
        self.object(it);
        walk::walk_object_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.array_call(it.span, "new ", &it.callee, &it.arguments);
        self.regex_text(&it.callee, &it.arguments);
        self.visit_expression(&it.callee);
        self.visit_arguments(&it.arguments);
    }

    fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
        self.string(it);
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        self.template(it);
        walk::walk_template_literal(self, it);
    }

    fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
        self.regex_literal(it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if !is_string(&it.source) {
            self.visit_expression(&it.source);
        }
        if let Some(options) = it.options.as_ref().filter(|options| !is_string(options)) {
            self.visit_expression(options);
        }
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        let value = it.declaration.as_expression();
        if !value.is_some_and(is_string) {
            walk::walk_export_default_declaration(self, it);
        }
    }

    fn visit_jsx_attribute_value(&mut self, it: &JSXAttributeValue<'a>) {
        if !matches!(it, JSXAttributeValue::StringLiteral(_)) {
            walk::walk_jsx_attribute_value(self, it);
        }
    }

    // Names.

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        self.visit_binding_pattern(&it.id);
        if let Some(init) = &it.init {
            let name = it.id.get_identifier_name().map(|name| name.to_string());
            self.named(name, init, |this| this.visit_expression(init));
        }
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        self.visit_property_key(&it.key);
        self.named(key_name(&it.key), &it.value, |this| {
            this.visit_expression(&it.value)
        });
    }

    fn visit_object_method_property(&mut self, it: &ObjectMethodProperty<'a>) {
        self.visit_property_key(&it.key);
        self.name = key_name(&it.key);
        self.visit_function(&it.value, ScopeFlags::Function);
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        self.visit_decorators(&it.decorators);
        self.method_text(it);
        self.visit_property_key(&it.key);
        self.name = key_name(&it.key);
        self.constructor(it);
        self.visit_function(&it.value, ScopeFlags::Function);
        self.name = None;
    }

    fn visit_accessor_property(&mut self, it: &AccessorProperty<'a>) {
        self.accessor_text(it);
        walk::walk_accessor_property(self, it);
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        self.visit_decorators(&it.decorators);
        self.visit_property_key(&it.key);
        if let Some(value) = &it.value {
            self.named(key_name(&it.key), value, |this| {
                this.visit_expression(value)
            });
        }
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let around = self.name.take();
        // An overload or a declaration has no code.
        if it.body.is_some() {
            let own = it.id.as_ref().map(|id| id.name.to_string());
            self.scoped(own.or(around), |this| walk::walk_function(this, it, flags));
        }
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let name = self.name.take();
        self.scoped(name, |this| {
            this.arrow(it);
            walk::walk_arrow_function_expression(this, it);
        });
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let around = self.name.take();
        if it.declare {
            return;
        }
        self.visit_decorators(&it.decorators);
        if let Some(heritage) = &it.heritage {
            self.visit_expression(&heritage.expression);
        }
        let own = it.id.as_ref().map(|id| id.name.to_string());
        let before = std::mem::replace(&mut self.class_gives_values, gives_values(it));
        self.scoped(own.or(around), |this| this.visit_class_body(&it.body));
        self.class_gives_values = before;
    }

    fn visit_arguments(&mut self, it: &oxc_allocator::Vec<'a, Argument<'a>>) {
        self.apart(|this| walk::walk_arguments(this, it));
    }

    /// The name of a decorator is never changed, only what it is called with.
    fn visit_decorator(&mut self, it: &Decorator<'a>) {
        if let Expression::CallExpression(call) = it.expression.without_parentheses() {
            self.visit_arguments(&call.arguments);
        }
    }

    /// A key is only changed when it is worked out, as in `{ [a + b]: c }`.
    fn visit_property_key(&mut self, it: &PropertyKey<'a>) {
        if let Some(key) = it.as_expression()
            && !is_string(key)
        {
            self.visit_expression(key);
        }
    }

    // Types are not code that runs, and neither is what is only declared. A value in an enum
    // that is worked out later is not allowed everywhere, so enums are left alone.

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        if !it.declare {
            walk::walk_variable_declaration(self, it);
        }
    }

    fn visit_ts_namespace_declaration(&mut self, it: &TSNamespaceDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_namespace_declaration(self, it);
        }
    }

    fn visit_ts_type(&mut self, _: &TSType<'a>) {}
    fn visit_ts_type_annotation(&mut self, _: &TSTypeAnnotation<'a>) {}
    fn visit_ts_type_parameter_declaration(&mut self, _: &TSTypeParameterDeclaration<'a>) {}
    fn visit_ts_type_parameter_instantiation(&mut self, _: &TSTypeParameterInstantiation<'a>) {}
    fn visit_ts_this_parameter(&mut self, _: &TSThisParameter<'a>) {}
    fn visit_ts_index_signature(&mut self, _: &TSIndexSignature<'a>) {}
    fn visit_ts_interface_declaration(&mut self, _: &TSInterfaceDeclaration<'a>) {}
    fn visit_ts_type_alias_declaration(&mut self, _: &TSTypeAliasDeclaration<'a>) {}
    fn visit_ts_enum_declaration(&mut self, _: &TSEnumDeclaration<'a>) {}
    fn visit_ts_external_module_declaration(&mut self, _: &TSExternalModuleDeclaration<'a>) {}
    fn visit_ts_global_declaration(&mut self, _: &TSGlobalDeclaration<'a>) {}
    fn visit_ts_import_equals_declaration(&mut self, _: &TSImportEqualsDeclaration<'a>) {}
    fn visit_import_declaration(&mut self, _: &ImportDeclaration<'a>) {}
    fn visit_export_all_declaration(&mut self, _: &ExportAllDeclaration<'a>) {}
    fn visit_export_from_declaration(&mut self, _: &ExportFromDeclaration<'a>) {}
    fn visit_export_named_declaration(&mut self, _: &ExportNamedDeclaration<'a>) {}
    fn visit_directive(&mut self, _: &Directive<'a>) {}
}

#[cfg(test)]
mod tests;
