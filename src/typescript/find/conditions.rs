//! Tests and values: `condition`, `boolean` and `number`.

use super::operators::is_primitive;
use super::*;
use std::collections::hash_map::Entry;

/// What an expression is for, as far as that decides which constants take its place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Role {
    #[default]
    Value,
    /// Its constants are made already.
    Test,
    /// A side of `||`. Made true it makes the whole true, which the whole already does.
    OrSide,
    /// A side of `&&`, the other way around.
    AndSide,
    /// Behind a `!`, which `logic` takes away.
    Negated,
}

/// Which of the two changes of a number are made.
#[derive(Debug, Clone, Copy)]
pub(super) struct Steps {
    up: bool,
    down: bool,
}

const BOTH: Steps = Steps {
    up: true,
    down: true,
};

/// The constants that the condition mutator puts in the place of a whole test.
#[derive(Debug, Clone, Copy, Default)]
struct Constants {
    always_true: bool,
    always_false: bool,
}

/// The value of a number with its sign, when that is all there is.
fn signed_number(expr: &Expression<'_>) -> Option<f64> {
    match expr.without_parentheses() {
        Expression::NumericLiteral(number) => Some(number.value),
        Expression::UnaryExpression(node) => match (node.operator, &node.argument) {
            (UnaryOperator::UnaryNegation, Expression::NumericLiteral(n)) => Some(-n.value),
            (UnaryOperator::UnaryPlus, Expression::NumericLiteral(n)) => Some(n.value),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn is_signed_number(expr: &Expression<'_>) -> bool {
    signed_number(expr).is_some()
}

/// Whether this is always the same value, as far as the text shows.
pub(super) fn is_constant(expr: &Expression<'_>) -> bool {
    match expr.without_parentheses() {
        Expression::TemplateLiteral(node) => node.expressions.is_empty(),
        Expression::Identifier(name) => name.name == "undefined",
        other => other.is_literal(),
    }
}

/// Whether this only gives true or false, as far as the text shows, also without a `!` in front.
fn is_boolean(expr: &Expression<'_>) -> bool {
    match expr.without_parentheses() {
        Expression::BooleanLiteral(_) | Expression::PrivateInExpression(_) => true,
        Expression::UnaryExpression(node) => match node.operator {
            UnaryOperator::LogicalNot => is_boolean(&node.argument),
            operator => operator.is_delete(),
        },
        Expression::BinaryExpression(node) => {
            node.operator.is_compare()
                || node.operator.is_equality()
                || node.operator.is_relational()
        }
        Expression::LogicalExpression(node) => is_boolean(&node.left) && is_boolean(&node.right),
        _ => false,
    }
}

impl Finder<'_> {
    /// Walks the test of a statement or of `?:`, which becomes true and false. A loop that
    /// never ends says nothing, so its test only becomes false.
    pub(super) fn tested<'a>(&mut self, test: &Expression<'a>, loops: bool) {
        // Only a condition mutator that is on makes a 0 test true or a 1 test false;
        // without it the number is the one mutant that does.
        let on = !self.options.off.contains(&Mutator::Condition);
        let made = Constants {
            always_true: on && !loops,
            always_false: on,
        };
        self.truth_only(test, made);
        let range = test.without_parentheses().span();
        if !loops {
            self.always(range, true);
        }
        self.always(range, false);
        // A `!` that was not made is only reported as skipped where one was due.
        if self.needs_not(test) && !self.too_long(Mutator::Condition, range) {
            self.turned_around(test);
        }
        self.role = Role::Test;
        self.visit_expression(test);
    }

    /// Puts a `!` in front of a test, a side of `&&` or `||`, or what is one of those as a value.
    pub(super) fn turned_around(&mut self, it: &Expression<'_>) {
        // Where this is too long, the other changes of the same place are too and say so.
        if self.operators <= MAX_OPERATORS && self.needs_not(it) {
            let it = it.without_parentheses();
            let text = self.negation(it);
            self.emit_as(Answer::Not, Mutator::Condition, it.span(), text);
        }
    }

    fn always(&mut self, range: Range, value: bool) {
        let answer = Answer::Always(value);
        self.emit_as(answer, Mutator::Condition, range, value.to_string());
    }

    /// Notes a comparison, a row and what is only true or false for the code around it.
    pub(super) fn note_test(&mut self, it: &Expression<'_>, role: Role, side: Option<Side>) {
        let kind = match it {
            Expression::ParenthesizedExpression(_) => return,
            Expression::LogicalExpression(node) => match node.operator {
                LogicalOperator::And => Kind::And,
                LogicalOperator::Or => Kind::Or,
                LogicalOperator::Coalesce => Kind::Other,
            },
            Expression::BinaryExpression(node)
                if node.operator.is_compare() || node.operator.is_equality() =>
            {
                let sides = [&node.left, &node.right].map(|side| side.without_parentheses());
                Kind::Comparison {
                    operator: node.operator.as_str(),
                    values: if sides.iter().any(|side| is_primitive(side)) {
                        Values::JavaScriptLiteral
                    } else {
                        Values::JavaScript
                    },
                    numbers: sides.map(|side| match side {
                        Expression::NumericLiteral(number) if number.value.fract() == 0.0 => {
                            Some(span_of(number.span))
                        }
                        _ => None,
                    }),
                }
            }
            _ => Kind::Other,
        };
        if kind == Kind::Other && role == Role::Value && !is_boolean(it) {
            return;
        }
        let is_test = match side {
            Some(side) => self.tests[side.row].is_boolean,
            None => matches!(role, Role::Test | Role::Negated),
        };
        self.tests.push(Test {
            span: span_of(it.span()),
            kind,
            side_of: side,
            is_boolean: is_test || is_boolean(it),
            is_harmless: !self.harmful.is_in(span_of(it.span())),
        });
    }

    /// Whether a `!` changes something in a way that nothing else does, as in `python::find`. It
    /// tells more than an outcome that is always the same: in a loop, values on both sides can
    /// notice each of those and still give the same with every answer turned around.
    fn needs_not(&self, it: &Expression<'_>) -> bool {
        match it.without_parentheses() {
            // `logic` takes this one away, and two of them are none.
            Expression::UnaryExpression(node) => !node.operator.is_not(),
            // The operator is turned around instead.
            Expression::BinaryExpression(node) if node.operator.is_equality() => {
                !self.wanted(Mutator::Equality)
            }
            Expression::BinaryExpression(node) if node.operator.is_compare() => {
                !self.wanted(Mutator::Boundary)
            }
            // Always true or always false, as the other two changes are.
            other => !is_constant(other),
        }
    }

    /// `for (;;)` becomes `for (;false;)`.
    pub(super) fn endless_for(&mut self, node: &ForStatement<'_>) {
        let before_init = || self.word_after(node.span.start + 3, "(").map(|at| at.end);
        let after_init =
            (node.init.as_ref()).map_or_else(before_init, |init| Some(init.span().end));
        let header = after_init.and_then(|at| {
            let first = self.word_after(at, ";")?;
            let second = self.word_after(first.end, ";")?;
            let after = (node.update.as_ref()).map_or(second.end, |update| update.span().end);
            let close = self.word_after(after, ")")?;
            Some((second, Range::new(node.span.start, close.end)))
        });
        let Some((second, header)) = header else {
            return;
        };
        let test = (Range::empty(second.start), "false".to_string());
        self.emit_full(
            Mutator::Condition,
            header,
            normalise(self.text(header)),
            self.splice(header, &[test]),
            Place::Statement {
                statement: span_of(node.span),
            },
        );
    }

    /// A comparison, `&&`, `||` or `??` becomes true and false.
    pub(super) fn constants(&mut self, range: Range, role: Role) {
        if role == Role::Test || self.too_long(Mutator::Condition, range) {
            return;
        }
        if role != Role::OrSide {
            self.always(range, true);
        }
        if role != Role::AndSide {
            self.always(range, false);
        }
    }

    /// Notes the numbers in `test` whose value only counts as true or false, with the
    /// changes that can turn them, as in `python::find`.
    fn truth_only(&mut self, test: &Expression<'_>, made: Constants) {
        match test.without_parentheses() {
            Expression::LogicalExpression(node) if !node.operator.is_coalesce() => {
                // One false side makes an `&&` false, one true side an `||` true. A constant
                // also leaves out what runs before that side.
                let mut nothing_ran = true;
                for side in [&node.left, &node.right] {
                    let made = Constants {
                        always_true: made.always_true && node.operator.is_or() && nothing_ran,
                        always_false: made.always_false && node.operator.is_and() && nothing_ran,
                    };
                    self.truth_only(side, made);
                    let side = side.without_parentheses();
                    nothing_ran &= side.is_identifier_reference() || side.is_literal();
                }
            }
            Expression::UnaryExpression(node) if node.operator.is_not() => {
                let made = Constants {
                    always_true: made.always_false,
                    always_false: made.always_true,
                };
                self.truth_only(&node.argument, made);
            }
            Expression::NumericLiteral(number) => {
                let steps = Steps {
                    up: number.value == 0.0 && !made.always_true,
                    down: number.value == 1.0 && !made.always_false,
                };
                // The whole test comes first and knows more than a `!` inside it.
                if let Entry::Vacant(entry) = self.truth_only.entry(number.span.start) {
                    entry.insert(steps);
                }
            }
            _ => {}
        }
    }

    pub(super) fn not(&mut self, node: &UnaryExpression<'_>) {
        if node.operator.is_not() {
            self.truth_only(&node.argument, Constants::default());
        }
    }

    pub(super) fn number(&mut self, node: &NumericLiteral<'_>) {
        let steps = self.truth_only.get(&node.span.start).copied();
        self.one_more_and_less(node.span, node.value, steps.unwrap_or(BOTH));
    }

    /// One more and one less. A number so large that one more is rounded away stays the same,
    /// so that is not a change.
    fn one_more_and_less(&mut self, range: Range, value: f64, steps: Steps) {
        let number = self.text(range);
        if steps.up && value + 1.0 != value {
            let text = format!("{number} + 1");
            self.emit_as(Answer::OneMore, Mutator::Number, range, text);
        }
        if steps.down && value - 1.0 != value {
            let text = format!("{number} - 1");
            self.emit_as(Answer::OneLess, Mutator::Number, range, text);
        }
    }

    pub(super) fn big_number(&mut self, node: &BigIntLiteral<'_>) {
        let number = self.text(node.span);
        for step in ["+ 1n", "- 1n"] {
            self.emit(Mutator::Number, node.span, format!("{number} {step}"));
        }
    }

    /// The default value of a parameter. A number is changed together with its sign and is
    /// marked, so that the report can say so.
    pub(super) fn parameter_default(&mut self, default: &Expression<'_>) {
        let number = signed_number(default).filter(|_| self.options.number_defaults);
        let Some(value) = number else {
            self.visit_expression(default);
            return;
        };
        let default = default.without_parentheses();
        self.default_value = true;
        if let Expression::UnaryExpression(node) = default {
            self.unary(node);
        }
        self.one_more_and_less(default.span(), value, BOTH);
        self.default_value = false;
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Boolean, Condition, Number};

    #[test]
    fn a_test_becomes_true_and_false() {
        for src in ["if (a) b;", "if (a) {} else {}", "x = a ? b : c;"] {
            let got = made(src, Condition);
            assert_eq!(got.len(), 3, "{src}");
            assert!(got[0].ends_with(" a -> true"), "{got:?}");
            assert!(got[1].ends_with(" a -> false"), "{got:?}");
            assert!(got[2].ends_with(" a -> !a"), "{got:?}");
        }
        // Without the brackets the source has around it.
        assert_eq!(made("if ((a)) b;", Condition)[0], "1:6 a -> true");
    }

    #[test]
    fn the_test_of_a_loop_never_becomes_true() {
        for (src, change) in [
            ("while (a) b;", "1:8 a -> false"),
            ("do b; while (a);", "1:14 a -> false"),
            ("for (b; a; c) d;", "1:9 a -> false"),
            ("while (a < b) c;", "1:8 a < b -> false"),
            ("while (true) c;", "1:8 true -> false"),
        ] {
            let made = made(src, Condition);
            assert_eq!(made[0], change, "{src}");
            // Only a name is turned around here.
            let turned = change.replace("-> false", "-> !a");
            let has_not = change.ends_with("a -> false");
            assert_eq!(made[1..], vec![turned; usize::from(has_not)], "{src}");
        }
        assert!(made("for (const a of b) c; for (const a in b) c;", Condition).is_empty());
    }

    #[test]
    fn a_for_without_a_test_gets_one() {
        assert_eq!(
            made("for (;;) a();", Condition),
            ["1:1 for (;;) -> for (;false;)"]
        );
        assert_eq!(
            made("for (let i = 0 /* ; */; ; i++) { a(); }", Condition),
            ["1:1 for (let i = 0 /* ; */; ; i++) -> for (let i = 0 ; false; i++)"]
        );
    }

    #[test]
    fn a_comparison_or_logical_expression_becomes_true_and_false() {
        for op in ["<", "<=", ">", ">=", "==", "!=", "===", "!==", "??"] {
            assert_eq!(
                made(&format!("x = a {op} b;"), Condition),
                [
                    format!("1:5 a {op} b -> true"),
                    format!("1:5 a {op} b -> false"),
                ]
            );
        }
        for op in ["in", "instanceof"] {
            assert_eq!(
                made(&format!("x = a {op} b;"), Condition),
                [
                    format!("1:5 a {op} b -> true"),
                    format!("1:5 a {op} b -> false"),
                    format!("1:5 a {op} b -> !(a {op} b)"),
                ]
            );
        }
        assert!(made("x = a + b;", Condition).is_empty());
    }

    #[test]
    fn inside_and_or_only_the_constant_that_the_whole_does_not_make() {
        assert_eq!(
            made("x = a < b || (c < d);", Condition),
            [
                "1:5 a < b || (c < d) -> true",
                "1:5 a < b || (c < d) -> false",
                "1:5 a < b || (c < d) -> !(a < b || (c < d))",
                "1:5 a < b || (c < d) -> !(a < b) || !(c < d)",
                "1:5 a < b -> false",
                "1:15 c < d -> false",
            ]
        );
        assert_eq!(
            made("if (a < b && c) d;", Condition),
            [
                "1:5 a < b && c -> true",
                "1:5 a < b && c -> false",
                "1:5 a < b && c -> !(a < b && c)",
                "1:5 a < b && c -> !(a < b) && !c",
                "1:5 a < b -> true",
                "1:14 c -> !c",
            ]
        );
        assert_eq!(made("while (a && b && c) d;", Condition).len(), 7);
        assert_eq!(made("x = (a < b) ?? c;", Condition).len(), 4);
        // Not in what a function in there tests.
        assert_eq!(made("x = a || (() => b < c);", Condition).len(), 8);
        assert_eq!(made("x = a || f(b < c);", Condition).len(), 8);
    }

    /// What a `!` is typed in front of, and all sides turned around.
    fn turned(src: &str) -> Vec<String> {
        (made(src, Condition).into_iter())
            .filter_map(|m| Some(m.split_once(" -> ")?.1.to_string()))
            .filter(|to| to.contains('!'))
            .collect()
    }

    #[test]
    fn a_test_is_turned_around() {
        for (test, turned_test) in [
            ("a", "!a"),
            ("((a))", "!a"),
            ("f(x)", "!f(x)"),
            ("a?.b", "!a?.b"),
            ("a!", "!a!"),
            ("a[0]", "!a[0]"),
            ("new A()", "!new A()"),
            ("typeof a", "!typeof a"),
            ("-a", "!-a"),
            ("a++", "!a++"),
            ("a + b", "!(a + b)"),
            ("a ** b", "!(a ** b)"),
            ("a as B", "!(a as B)"),
            ("a satisfies B", "!(a satisfies B)"),
            ("<B>a", "!<B>a"),
            ("a instanceof B", "!(a instanceof B)"),
            ("\"k\" in o", "!(\"k\" in o)"),
            ("a = f()", "!(a = f())"),
            ("a ? b : c", "!(a ? b : c)"),
            ("a ?? b", "!(a ?? b)"),
            ("a, b", "!(a, b)"),
            ("() => a", "!(() => a)"),
            ("`a${b}`", "!`a${b}`"),
            ("await a", "!await a"),
            ("yield a", "!(yield a)"),
            ("f(/* c */ x)", "!f( x)"),
        ] {
            for src in [
                format!("if ({test}) {{}}"),
                format!("x = ({test}) ? 1 : 2;"),
                format!("while ({test}) {{}}"),
                format!("do {{}} while ({test});"),
                format!("for (; {test};) {{}}"),
            ] {
                let src = format!("async function* g() {{ {src} }}");
                assert_eq!(turned(&src)[0], turned_test, "{src}");
            }
        }
        assert_eq!(
            turned("class A { #a; f(o) { if (#a in o) {} return #a in o; } }"),
            ["!(#a in o)", "!(#a in o)"]
        );
    }

    #[test]
    fn what_is_turned_around_in_another_way_gets_no_not() {
        for test in [
            "!a",
            "!(a && f())",
            "a == b",
            "a != b",
            "a === b",
            "a !== b",
            "a < b",
            "a <= b",
            "a > b",
            "a >= b",
            "1",
            "1n",
            "true",
            "null",
            "undefined",
            "\"a\"",
            "`a`",
            "/a/",
        ] {
            let src = format!("if ({test}) {{}}");
            let whole = format!("1:5 {test} -> !");
            assert!(
                !made(&src, Condition).iter().any(|m| m.starts_with(&whole)),
                "{src}"
            );
        }
        for value in ["a", "f()", "!a", "a ?? b", "a + b"] {
            assert!(turned(&format!("x = {value};")).is_empty(), "{value}");
        }
        // Nothing else turns them around when that kind is off.
        for (off, ops) in [
            (Mutator::Equality, ["==", "!=", "===", "!=="]),
            (Mutator::Boundary, ["<", "<=", ">", ">="]),
        ] {
            let options = FindOptions {
                off: vec![off],
                ..FindOptions::default()
            };
            for op in ops {
                assert_eq!(
                    made_with(&format!("if (a {op} b) c;"), "a.ts", &options, Condition),
                    [
                        format!("1:5 a {op} b -> true"),
                        format!("1:5 a {op} b -> false"),
                        format!("1:5 a {op} b -> !(a {op} b)"),
                    ]
                );
            }
        }
    }

    #[test]
    fn sides_are_turned_around_alone_and_together() {
        for (src, at) in [("if (a && b) c;", 5), ("x = a && b;", 5)] {
            assert_eq!(
                made(src, Condition),
                [
                    format!("1:{at} a && b -> true"),
                    format!("1:{at} a && b -> false"),
                    format!("1:{at} a && b -> !(a && b)"),
                    format!("1:{at} a && b -> !a && !b"),
                    format!("1:{at} a -> !a"),
                    format!("1:{} b -> !b", at + 5),
                ]
            );
        }
        assert_eq!(turned("x = a || b;"), ["!(a || b)", "!a || !b", "!a", "!b"]);
        // The brackets change nothing about what is one row.
        assert_eq!(
            turned("x = a && (f() && (b || c > 1));"),
            [
                "!(a && (f() && (b || c > 1)))",
                "!a && (!f() && !(b || c > 1))",
                "!a",
                "!f()",
                "!(b || c > 1)",
                "!b || !(c > 1)",
                "!b",
            ]
        );
        // One that is turned around already loses its `!`.
        assert_eq!(turned("x = !a || !(b = 1) || c;")[1], "a || (b = 1) || !c");
        // Text that is always the same stays. With one other side it is that side alone.
        assert_eq!(turned("x = a || \"b\";"), ["!(a || \"b\")", "!a"]);
        assert_eq!(
            turned("x = a || b || 5;"),
            ["!(a || b || 5)", "!a || !b || 5", "!a", "!b"]
        );
        // `logic` takes the `!` away, so the whole gets no other one.
        assert_eq!(turned("x = !(a && b);"), ["!a && !b", "!a", "!b"]);
        assert!(turned("x = !(a instanceof B);").is_empty());
        assert_eq!(turned("x = (a && b) ?? c;")[0], "!(a && b)");
    }

    #[test]
    fn a_test_deep_in_a_long_chain_says_that_it_gets_no_not() {
        for (test, left_out) in [("a", 1), ("!a", 0), ("a === b", 0)] {
            let src = format!("x = ({test} ? 1 : 2){};", " + 1".repeat(210));
            let found = find_mutants(&src, Path::new("a.ts"), &FindOptions::default()).unwrap();
            let made = (found.mutants.iter()).filter(|m| m.mutator == Condition);
            let made: Vec<_> = made.map(|m| m.replacement.as_str()).collect();
            assert_eq!(made, ["true", "false"], "{test}");
            let skipped = (found.skipped.iter()).filter(|s| s.mutator == Condition);
            assert_eq!(skipped.count(), left_out, "{test}");
        }
    }

    /// Nobody sees the value of what comes last there, only what runs.
    #[test]
    fn a_value_that_is_not_used_is_not_turned_around() {
        for src in [
            "a && f();",
            "(a && f());",
            "void (a && f());",
            "for (a && f(); b < c; ) {}",
            "for (; b < c; a && f()) {}",
            "b < c ? a && f() : 0;",
            "b < c ? 0 : a && f();",
            "x = (a && f(), 0);",
            "a && f(), 0;",
        ] {
            assert_eq!(turned(src), ["!a"], "{src}");
        }
        assert_eq!(turned("x = (0, a && f());").len(), 4);
        assert_eq!(turned("x = () => a && f();").len(), 4);
        assert_eq!(
            turned("a() || b() || f();"),
            ["!a() || !b() || f()", "!a()", "!b()"]
        );
        assert_eq!(
            turned("a && (b && f());"),
            ["!a && (!b && f())", "!a", "!b"]
        );
        assert_eq!(turned("a && (b || f());"), ["!a", "!b"]);
        assert!(turned("a instanceof B;").is_empty());
    }

    #[test]
    fn booleans_turn_around() {
        assert_eq!(
            made("x = true; y = f(false);", Boolean),
            ["1:5 true -> false", "1:17 false -> true"]
        );
        // The same change as that of the whole test, so it is made once.
        assert!(made("if (true) a;", Boolean).is_empty());
    }

    #[test]
    fn numbers_go_up_and_down() {
        assert_eq!(
            made("x = 5; y = 0x10; z = [1.5, -3];", Number),
            [
                "1:5 5 -> 5 + 1",
                "1:5 5 -> 5 - 1",
                "1:12 0x10 -> 0x10 + 1",
                "1:12 0x10 -> 0x10 - 1",
                "1:23 1.5 -> 1.5 + 1",
                "1:23 1.5 -> 1.5 - 1",
                "1:29 3 -> 3 + 1",
                "1:29 3 -> 3 - 1",
            ]
        );
        assert_eq!(
            made("x = 5n;", Number),
            ["1:5 5n -> 5n + 1n", "1:5 5n -> 5n - 1n"]
        );
    }

    #[test]
    fn a_number_that_stays_the_same_or_does_nothing_is_left_alone() {
        assert!(made("x = 1e20; 5; -5;", Number).is_empty());
        assert_eq!(made("x = 9007199254740992;", Number).len(), 1);
    }

    #[test]
    fn a_default_value_is_marked_and_changed_with_its_sign() {
        let src = "function f(a = -5, { b = 1 } = {}) { const c = 2; }";
        assert_eq!(
            made(src, Number),
            [
                "1:16 -5 -> -5 + 1",
                "1:16 -5 -> -5 - 1",
                "1:26 1 -> 1 + 1",
                "1:26 1 -> 1 - 1",
                "1:48 2 -> 2 + 1",
                "1:48 2 -> 2 - 1",
            ]
        );
        let marked = |options: &FindOptions| {
            let found = all_with(src, "a.ts", options);
            found.iter().filter(|m| m.default_value).count()
        };
        // The change of the sign is one too.
        assert_eq!(marked(&FindOptions::default()), 3);
        let options = FindOptions {
            number_defaults: false,
            ..FindOptions::default()
        };
        assert_eq!(marked(&options), 0);
    }

    #[test]
    fn where_only_the_truth_counts_only_a_change_that_turns_it() {
        for (src, changes) in [
            ("if (a && 4) b;", &[][..]),
            ("if (a && 0) b;", &["1:10 0 -> 0 + 1"]),
            ("if (a || 0) b;", &[]),
            ("if (a() || 0) b;", &["1:12 0 -> 0 + 1"]),
            ("if (0) b;", &[]),
            ("if (1) b;", &[]),
            ("while (0) b;", &["1:8 0 -> 0 + 1"]),
            ("while (1) b;", &[]),
            ("x = !0;", &["1:6 0 -> 0 + 1"]),
            ("x = !1;", &["1:6 1 -> 1 - 1"]),
            ("if (!0) b;", &[]),
            ("x = f(1) ? a : b;", &["1:7 1 -> 1 + 1", "1:7 1 -> 1 - 1"]),
        ] {
            assert_eq!(made(src, Number), changes, "{src}");
        }
        let off = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        assert_eq!(
            made_with("if (1) b;", "a.ts", &off, Number),
            ["1:5 1 -> 1 - 1"]
        );
    }
}
