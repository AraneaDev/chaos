//! Tests and values: `condition`, `boolean` and `number`.

use super::operators::{is_order, known_comparison};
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
    /// Compared with 0 for being the same.
    Zero,
    /// Behind a `!`, which `logic` takes away.
    Negated,
    /// All that an `empty` holds.
    Quiet,
    /// Its value goes nowhere, so all that counts is what it does.
    Unused,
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
    /// Whether the test is still worked out in front of the constant.
    still_runs: bool,
}

/// Whether working this out can do more than give a value, as far as the text shows: a call, an
/// assignment and what is like one of them. What a function in it does is not done here.
pub(super) fn acts(it: &Expression<'_>) -> bool {
    node_acts(Node::Expression(it))
}

fn node_acts(node: Node<'_, '_>) -> bool {
    !matches!(node, Node::Closure(_) | Node::ArrowFunction(_))
        && (is_act(node) || node.children().into_iter().any(node_acts))
}

/// The same for this node alone.
pub(super) fn is_act(node: Node<'_, '_>) -> bool {
    match node {
        Node::Call(_)
        | Node::Pipe(_)
        | Node::Instantiation(_)
        | Node::AnonymousClass(_)
        | Node::Assignment(_)
        | Node::UnaryPostfix(_)
        | Node::Yield(_)
        | Node::Throw(_)
        | Node::ShellExecuteString(_) => true,
        Node::UnaryPrefix(node) => matches!(
            node.operator,
            UnaryPrefixOperator::PreIncrement(_) | UnaryPrefixOperator::PreDecrement(_)
        ),
        Node::Construct(construct) => {
            !matches!(construct, Construct::Isset(_) | Construct::Empty(_))
        }
        _ => false,
    }
}

/// `\true` and `\false`. Without the backslash they are literals.
pub(super) fn is_boolean(node: &ConstantAccess<'_>) -> bool {
    let name = node.name.value();
    name.eq_ignore_ascii_case(b"\\true") || name.eq_ignore_ascii_case(b"\\false")
}

/// A number as it is written.
pub(super) fn number_of(literal: &Literal<'_>) -> Option<f64> {
    match literal {
        // What is too large for an integer is a float.
        Literal::Integer(number) => Some(number.value.map_or(f64::MAX, |value| value as f64)),
        Literal::Float(number) => Some(number.value.0),
        _ => None,
    }
}

fn comparison(node: &Binary<'_>) -> Option<Kind> {
    let operator = known_comparison(node)?;
    // Not beside an order: with a boolean or `null` the number counts as one too. So `true >= 5` is
    // true, but `true > 5` and `true > 4` are both false.
    let number = |side: &Expression<'_>| match side.unparenthesized() {
        Expression::Literal(literal @ Literal::Integer(_)) if !is_order(operator) => {
            Some(span_of(literal))
        }
        _ => None,
    };
    let sides = [node.lhs, node.rhs].map(|side| side.unparenthesized());
    let has = |is: fn(&Literal<'_>) -> bool| {
        (sides.iter()).any(|side| matches!(side, Expression::Literal(literal) if is(literal)))
    };
    let values = if has(|it| {
        matches!(
            it,
            Literal::String(_) | Literal::True(_) | Literal::False(_)
        )
    }) {
        Values::PhpLiteral
    } else if has(|it| matches!(it, Literal::Integer(_) | Literal::Float(_))) {
        Values::PhpNumber
    } else {
        Values::Php
    };
    Some(Kind::Comparison {
        operator,
        values,
        numbers: [number(node.lhs), number(node.rhs)],
    })
}

impl<'t> Finder<'t> {
    /// Walks the test of a statement or of `?:`, which becomes true and false. A loop that
    /// never ends says nothing, so its test only becomes false.
    pub(super) fn tested(&mut self, test: &'t Expression<'t>, loops: bool) {
        // Only a condition mutator that is on makes a 0 test true or a 1 test false;
        // without it the number is the one mutant that does.
        let still_runs = acts(test);
        let range = span_of(test.unparenthesized());
        // Each of them then holds the whole text of the test, which adds up when tests are in
        // each other.
        let long = still_runs && self.too_long(Mutator::Condition, range);
        let on = self.wanted(Mutator::Condition) && !long;
        let made = Constants {
            always_true: on && !loops,
            always_false: on,
            still_runs,
        };
        self.truth_only(test, made);
        if made.always_true {
            self.always(range, "true", still_runs);
        }
        if made.always_false {
            self.always(range, "false", still_runs);
        }
        if !still_runs {
            self.too_long(Mutator::Condition, range);
        }
        self.turned_around(test);
        self.role = Role::Test;
        self.expression(test);
    }

    /// A condition becomes `value`. When it does something it still does that, so that what
    /// depends on it is not what a test sees: `[f(), true][1]`, shown as `true`.
    fn always(&mut self, range: Span, value: &str, still_runs: bool) {
        let written = still_runs.then(|| self.kept(range, value));
        let original = normalise(self.text(self.behind_void(range)));
        self.answer = Some(Answer::Always(value == "true"));
        let value = value.to_string();
        let place = Place::Expression;
        self.emit_full(Mutator::Condition, range, original, value, written, place);
    }

    /// `value`, once the expression in `range` is worked out.
    pub(super) fn kept(&self, range: Span, value: &str) -> String {
        let first = self.splice(range, &[]);
        // Its `=>` would be that of the list.
        let is_yield = (first.get(..5)).is_some_and(|word| word.eq_ignore_ascii_case("yield"));
        if is_yield {
            format!("[({first}), {value}][1]")
        } else {
            format!("[{first}, {value}][1]")
        }
    }

    /// Notes a comparison, a row and what is only true or false for the code around it. A row gives
    /// a boolean here, whatever its sides are.
    pub(super) fn note_test(&mut self, it: &Expression<'_>, role: Role, side: Option<Side>) {
        let kind = match it {
            Expression::Binary(node) => match node.operator {
                BinaryOperator::And(_) | BinaryOperator::LowAnd(_) => Kind::And,
                BinaryOperator::Or(_) | BinaryOperator::LowOr(_) => Kind::Or,
                _ => comparison(node).unwrap_or(Kind::Other),
            },
            _ => Kind::Other,
        };
        let is_test = matches!(
            role,
            Role::Test | Role::Negated | Role::OrSide | Role::AndSide
        );
        let is_boolean = kind != Kind::Other
            || matches!(it, Expression::Binary(node)
                if matches!(node.operator, BinaryOperator::Instanceof(_)));
        if is_test || is_boolean {
            let span = span_of(it);
            self.tests.push(Test {
                span,
                kind,
                side_of: side,
                is_boolean: true,
                is_harmless: !self.harmful.is_in(span),
            });
        }
    }

    /// `for (;;)` becomes `for (;false;)`.
    pub(super) fn endless_for(&mut self, node: &For<'_>) {
        let header = Span {
            start: span_of(&node.r#for).start,
            end: span_of(&node.right_parenthesis).end,
        };
        let at = span_of(&node.conditions_semicolon).start;
        let test = (Span { start: at, end: at }, "false".to_string());
        let text = self.splice(header, &[test]);
        let statement = self.without_tag(span_of(node));
        self.emit_at(
            Mutator::Condition,
            header,
            text,
            Place::Statement { statement },
        );
    }

    /// Puts a `!` in front of a test, a side of `&&` or `||`, or what is one of those as a value.
    pub(super) fn turned_around(&mut self, it: &Expression<'_>) {
        let it = it.unparenthesized();
        // Where this is too long, the other changes of the same place are too and say so.
        if self.operators <= MAX_OPERATORS && self.needs_not(it) {
            let text = self.negation(it);
            self.emit_as(Answer::Not, Mutator::Condition, span_of(it), text);
        }
    }

    /// Whether a `!` changes something in a way that nothing else does, as in `python::find`. It
    /// tells more than an outcome that is always the same: in a loop, values on both sides can
    /// notice each of those and still give the same with every answer turned around.
    fn needs_not(&self, it: &Expression<'_>) -> bool {
        match it {
            // `logic` takes this one away, and two of them are none.
            Expression::UnaryPrefix(node) => !node.operator.is_not(),
            // The operator is turned around instead.
            Expression::Binary(node) => match node.operator {
                BinaryOperator::Equal(_)
                | BinaryOperator::NotEqual(_)
                | BinaryOperator::AngledNotEqual(_)
                | BinaryOperator::Identical(_)
                | BinaryOperator::NotIdentical(_) => !self.wanted(Mutator::Equality),
                BinaryOperator::LessThan(_)
                | BinaryOperator::LessThanOrEqual(_)
                | BinaryOperator::GreaterThan(_)
                | BinaryOperator::GreaterThanOrEqual(_) => !self.wanted(Mutator::Boundary),
                _ => true,
            },
            // Always true or always false, as the other two changes are.
            Expression::Literal(_) => false,
            Expression::ConstantAccess(node) => !is_boolean(node),
            // These give nothing to turn around.
            Expression::Throw(_)
            | Expression::Construct(Construct::Exit(_) | Construct::Die(_)) => false,
            _ => true,
        }
    }

    /// `a ?: b` is a test and a value in one, so it becomes one of the two, and the one that it
    /// does not choose.
    pub(super) fn either(&mut self, node: &Conditional<'_>) {
        if self.too_long(Mutator::Condition, span_of(node)) {
            return;
        }
        let range = span_of(node);
        let left = self.bare(node.condition);
        self.compared = Some(("?:", FIRST_SIDE));
        self.emit(Mutator::Condition, range, left);
        let right = self.bare(node.r#else);
        let condition = span_of(node.condition.unparenthesized());
        let written = acts(node.condition).then(|| self.kept(condition, &right));
        let original = normalise(self.text(self.behind_void(range)));
        let place = Place::Expression;
        self.compared = Some(("?:", LAST_SIDE));
        self.emit_full(Mutator::Condition, range, original, right, written, place);
        self.compared = None;
        let text = self.other_side(node);
        self.emit(Mutator::Condition, range, text);
    }

    /// A comparison or a logical expression becomes true and false. `acts` says whether it does
    /// something.
    pub(super) fn constants(&mut self, range: Span, role: Role, acts: impl FnOnce() -> bool) {
        if role == Role::Test || self.too_long(Mutator::Condition, range) {
            return;
        }
        if role == Role::Unused {
            // All that is left to change is that it runs.
            return self.always(range, "false", false);
        }
        let still_runs = acts();
        if role != Role::OrSide {
            self.always(range, "true", still_runs);
        }
        if role != Role::AndSide {
            self.always(range, "false", still_runs);
        }
    }

    /// Notes the numbers in `test` whose value only counts as true or false, with the
    /// changes that can turn them, as in `python::find`.
    fn truth_only(&mut self, test: &Expression<'_>, made: Constants) {
        match test.unparenthesized() {
            Expression::Binary(node) => {
                let (is_and, is_or) = match node.operator {
                    BinaryOperator::And(_) | BinaryOperator::LowAnd(_) => (true, false),
                    BinaryOperator::Or(_) | BinaryOperator::LowOr(_) => (false, true),
                    _ => return,
                };
                // One false side makes an `&&` false, one true side an `||` true. A constant
                // also leaves out what runs before that side, or when it still runs what a
                // constant side leaves out behind it.
                let is_quiet = |side: &Expression<'_>| {
                    let side = side.unparenthesized();
                    side.is_variable() || side.is_literal()
                };
                let same = if made.still_runs {
                    [is_quiet(node.rhs), true]
                } else {
                    [true, is_quiet(node.lhs)]
                };
                for (side, same) in [node.lhs, node.rhs].into_iter().zip(same) {
                    let made = Constants {
                        always_true: made.always_true && is_or && same,
                        always_false: made.always_false && is_and && same,
                        ..made
                    };
                    self.truth_only(side, made);
                }
            }
            Expression::UnaryPrefix(node) if node.operator.is_not() => {
                let made = Constants {
                    always_true: made.always_false,
                    always_false: made.always_true,
                    ..made
                };
                self.truth_only(node.operand, made);
            }
            Expression::Literal(number) => {
                let Some(value) = number_of(number) else {
                    return;
                };
                let steps = Steps {
                    up: value == 0.0 && !made.always_true,
                    down: value == 1.0 && !made.always_false,
                };
                // The whole test comes first and knows more than a `!` inside it.
                if let Entry::Vacant(entry) = self.truth_only.entry(span_of(number).start) {
                    entry.insert(steps);
                }
            }
            _ => {}
        }
    }

    pub(super) fn not(&mut self, node: &UnaryPrefix<'_>) {
        self.truth_only(node.operand, Constants::default());
    }

    pub(super) fn boolean(&mut self, range: Span, value: bool) {
        self.emit(Mutator::Boolean, range, (!value).to_string());
    }

    pub(super) fn constant_name(&mut self, range: Span, node: &ConstantAccess<'_>) {
        if is_boolean(node) {
            let is_true = node.name.value().eq_ignore_ascii_case(b"\\true");
            self.boolean(range, is_true);
        }
    }

    /// One more and one less. A number so large that one more is rounded away stays the same,
    /// so that is not a change.
    pub(super) fn number(&mut self, literal: &Literal<'_>) {
        let Some(value) = number_of(literal) else {
            return;
        };
        let range = span_of(literal);
        let number = self.text(range);
        let steps = self.truth_only.get(&range.start).copied().unwrap_or(BOTH);
        let is_float = matches!(literal, Literal::Float(_));
        // One more than the largest integer is a float.
        let is_largest = matches!(literal, Literal::Integer(number)
            if number.value == Some(i64::MAX as u64));
        if steps.up && value + 1.0 != value && !is_largest {
            let text = if is_float && value == 0.0 {
                "1.0".to_string()
            } else {
                format!("{number} + 1")
            };
            self.emit_as(Answer::OneMore, Mutator::Number, range, text);
        }
        if steps.down && (value - 1.0 != value || is_largest) {
            let text = if is_float && value == 1.0 {
                "0.0".to_string()
            } else {
                format!("{number} - 1")
            };
            self.emit_as(Answer::OneLess, Mutator::Number, range, text);
        }
    }

    /// The index in `"$a[0]"`, where only a number as it is can stand. So the whole text changes.
    pub(super) fn index_in_text(&mut self, text: Span, index: &Expression<'_>) {
        let range = span_of(index);
        let Ok(number) = self.text(range).parse::<i64>() else {
            return;
        };
        let changed = [number.checked_add(1), number.checked_sub(1)];
        for changed in changed.into_iter().flatten() {
            let text_now = self.splice(text, &[(range, changed.to_string())]);
            self.emit(Mutator::Number, text, text_now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Boolean, Condition, Number};

    #[test]
    fn a_test_becomes_true_and_false() {
        for src in [
            "if ($a) b();",
            "if ($a) {} else {}",
            "if ($a): endif;",
            "$x = $a ? $b : $c;",
        ] {
            let got = made(src, Condition);
            assert_eq!(got.len(), 3, "{src}");
            assert!(got[0].ends_with(" $a -> true"), "{got:?}");
            assert!(got[1].ends_with(" $a -> false"), "{got:?}");
            assert!(got[2].ends_with(" $a -> !$a"), "{got:?}");
        }
        for src in [
            "if ($a) {} elseif ($b) {}",
            "if ($a) {} else if ($b) {}",
            "if ($a): elseif ($b): endif;",
        ] {
            assert_eq!(made(src, Condition).len(), 6, "{src}");
        }
        // Without the brackets the source has around it.
        assert_eq!(made("if (($a)) b();", Condition)[0], "1:6 $a -> true");
    }

    #[test]
    fn the_test_of_a_loop_never_becomes_true() {
        for (src, change) in [
            ("while ($a) b();", "1:8 $a -> false"),
            ("while ($a): endwhile;", "1:8 $a -> false"),
            ("do b(); while ($a);", "1:16 $a -> false"),
            ("for ($b; $a; $c) d();", "1:10 $a -> false"),
            ("for (; $c, $a;) d();", "1:12 $a -> false"),
            ("while ($a < $b) c();", "1:8 $a < $b -> false"),
            ("while (true) c();", "1:8 true -> false"),
        ] {
            let made = made(src, Condition);
            assert_eq!(made[0], change, "{src}");
            // Only a variable is turned around here.
            let test = change.split(' ').nth(1).unwrap();
            let turned = change.replace("-> false", &format!("-> !{test}"));
            let has_not = change.ends_with("$a -> false");
            assert_eq!(made[1..], vec![turned; usize::from(has_not)], "{src}");
        }
        assert!(made("foreach ($a as $b) c();", Condition).is_empty());
    }

    #[test]
    fn a_for_without_a_test_gets_one() {
        let change = "1:1 for ($i = 0 /* ; */; ; $i++) -> for ($i = 0 ; false; $i++)";
        let src = "for ($i = 0 /* ; */; ; $i++) { a(); }";
        assert_eq!(made(src, Condition), [change]);
        let statement = Span {
            start: 6,
            end: 6 + src.len(),
        };
        assert_eq!(one(src, change).place, Place::Statement { statement });
        assert_eq!(
            made("for (;;) a();", Condition),
            ["1:1 for (;;) -> for (;false;)"]
        );
    }

    #[test]
    fn a_comparison_or_logical_expression_becomes_true_and_false() {
        for op in ["<", "<=", ">", ">=", "==", "!=", "<>", "===", "!==", "xor"] {
            assert_eq!(
                made(&format!("$x = ($a {op} $b);"), Condition),
                [
                    format!("1:7 $a {op} $b -> true"),
                    format!("1:7 $a {op} $b -> false"),
                ]
            );
        }
        assert!(made("$x = $a + $b; $x = $a ?? $b; $x = $a <=> $b;", Condition).is_empty());
    }

    #[test]
    fn inside_and_or_only_the_constant_that_the_whole_does_not_make() {
        assert_eq!(
            made("$x = $a < $b || ($c < $d);", Condition),
            [
                "1:6 $a < $b || ($c < $d) -> true",
                "1:6 $a < $b || ($c < $d) -> false",
                "1:6 $a < $b || ($c < $d) -> !($a < $b || ($c < $d))",
                "1:6 $a < $b || ($c < $d) -> !($a < $b) || !($c < $d)",
                "1:6 $a < $b -> false",
                "1:18 $c < $d -> false",
            ]
        );
        assert_eq!(
            made("if ($a < $b and $c) d();", Condition),
            [
                "1:5 $a < $b and $c -> true",
                "1:5 $a < $b and $c -> false",
                "1:5 $a < $b and $c -> !($a < $b and $c)",
                "1:5 $a < $b and $c -> !($a < $b) and !$c",
                "1:5 $a < $b -> true",
                "1:17 $c -> !$c",
            ]
        );
        // Not in what a function in there tests.
        assert_eq!(made("$x = $a || f($b < $c);", Condition).len(), 8);
        assert_eq!(made("$x = $a || (fn () => $b < $c);", Condition).len(), 8);
    }

    #[test]
    fn a_short_conditional_becomes_one_of_its_sides() {
        assert_eq!(
            made("$x = ($a) ?: $b;", Condition),
            [
                "1:6 ($a) ?: $b -> $a",
                "1:6 ($a) ?: $b -> $b",
                "1:6 ($a) ?: $b -> ($a) ? $b : ($a)",
            ]
        );
    }

    /// Each change of a condition, as the report shows it and as it is written.
    fn both(src: &str) -> Vec<(String, String)> {
        let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
        (found.mutants.iter())
            .filter(|m| m.mutator == Condition && !m.replacement.contains('!'))
            .map(|m| (m.replacement.clone(), m.code().to_string()))
            .collect()
    }

    #[test]
    fn what_a_test_does_stays() {
        for (test, inside) in [
            ("a()", "a()"),
            ("!$a->b(/* c */ 1)", "!$a->b( 1)"),
            ("$a?->b()", "$a?->b()"),
            ("A::b()", "A::b()"),
            ("$a = $b", "$a = $b"),
            ("$a ??= $b", "$a ??= $b"),
            ("[$a, $b] = $c", "[$a, $b] = $c"),
            ("$a++", "$a++"),
            ("--$a", "--$a"),
            ("$a[b()]", "$a[b()]"),
            ("isset($a[b()])", "isset($a[b()])"),
            ("new A", "new A"),
            ("print 1", "print 1"),
            ("include $a", "include $a"),
            ("yield", "(yield)"),
            ("yield $a => 1", "(yield $a => 1)"),
            ("\"{$a->b()}\"", "\"{$a->b()}\""),
        ] {
            let kept = |to: &str| (to.to_string(), format!("[{inside}, {to}][1]"));
            for src in [
                format!("function f() {{ if ({test}) {{}} }}"),
                format!("function f() {{ if ($z) {{}} elseif ({test}) {{}} }}"),
                format!("function f() {{ $x = ({test}) ? 1 : 2; }}"),
            ] {
                let made = both(&src);
                assert_eq!(made[made.len() - 2..], [kept("true"), kept("false")]);
            }
            for src in [
                format!("function f() {{ while ({test}) {{}} }}"),
                format!("function f() {{ do {{}} while ({test}); }}"),
                format!("function f() {{ for (; $z, {test};) {{}} }}"),
            ] {
                assert_eq!(both(&src), [kept("false")], "{src}");
            }
        }
    }

    #[test]
    fn a_test_that_does_nothing_becomes_the_plain_outcome() {
        for test in [
            "$a->b",
            "$a->b > 1",
            "isset($a['b'])",
            "empty($a)",
            "$a instanceof A",
            "function () { a(); }",
            "fn () => a()",
            "a(...)",
            "-$a",
        ] {
            let plain = |to: &str| (to.to_string(), to.to_string());
            let src = format!("if ({test}) b();");
            assert_eq!(both(&src)[..2], [plain("true"), plain("false")], "{src}");
        }
    }

    #[test]
    fn a_side_does_what_it_did() {
        let kept = |inside: &str, to: &str| (to.to_string(), format!("[{inside}, {to}][1]"));
        assert_eq!(
            both("$x = a() > 1 && $b < 2 && ($c = 3) > 2;"),
            [
                kept("a() > 1 && $b < 2 && ($c = 3) > 2", "true"),
                kept("a() > 1 && $b < 2 && ($c = 3) > 2", "false"),
                kept("a() > 1 && $b < 2", "true"),
                kept("a() > 1", "true"),
                ("true".to_string(), "true".to_string()),
                kept("($c = 3) > 2", "true"),
            ]
        );
        assert_eq!(
            both("$x = $a || b() === 1;")[2..],
            [kept("b() === 1", "false")]
        );
        // The left side is worked out before the right one takes its place.
        assert_eq!(
            both("$x = a() ?: $b;"),
            [
                ("a()".to_string(), "a()".to_string()),
                ("$b".to_string(), "[a(), $b][1]".to_string()),
                ("a() ? $b : a()".to_string(), "a() ? $b : a()".to_string()),
            ]
        );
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
            ("$a", "!$a"),
            ("f($a)", "!f($a)"),
            ("$a = f()", "!($a = f())"),
            ("$a ?? $b", "!($a ?? $b)"),
            ("$a instanceof B", "!$a instanceof B"),
            ("$a xor $b", "!($a xor $b)"),
            ("isset($a)", "!isset($a)"),
            ("(bool) $a", "!(bool) $a"),
            ("$a ? $b->c : $d", "!($a ? $b->c : $d)"),
        ] {
            for src in [
                format!("if ({test}) {{}}"),
                format!("$x = ({test}) ? 1 : 2;"),
                format!("while ({test}) {{}}"),
                format!("do {{}} while ({test});"),
                format!("for (; {test};) {{}}"),
            ] {
                assert_eq!(turned(&src)[0], turned_test, "{src}");
            }
        }
    }

    #[test]
    fn what_is_turned_around_in_another_way_gets_no_not() {
        for test in [
            "!$a",
            "!($a && f())",
            "$a == $b",
            "$a <> $b",
            "$a !== $b",
            "$a > $b",
            "1",
            "null",
            "true",
            "\\FALSE",
        ] {
            let src = format!("if ({test}) {{}}");
            let whole = format!("1:5 {test} -> !");
            assert!(
                !made(&src, Condition).iter().any(|m| m.starts_with(&whole)),
                "{src}"
            );
        }
        assert!(
            turned("$x = $a || throw $b;")
                .iter()
                .all(|to| !to.contains("!throw"))
        );
        for (off, src) in [
            (Mutator::Equality, "if ($a === $b) {}"),
            (Mutator::Boundary, "if ($a >= $b) {}"),
        ] {
            let options = FindOptions {
                off: vec![off],
                ..FindOptions::default()
            };
            assert_eq!(made_with(src, &options, Condition).len(), 3, "{src}");
        }
    }

    #[test]
    fn sides_are_turned_around_alone_and_together() {
        assert_eq!(
            turned("$x = $a && f() && ($b || $c > 1);"),
            [
                "!($a && f() && ($b || $c > 1))",
                "!$a && !f() && !($b || $c > 1)",
                "!$a",
                "!f()",
                "!($b || $c > 1)",
                "!$b || !($c > 1)",
                "!$b",
            ]
        );
        // One that is turned around already loses its `!`, and brackets where it needs them.
        assert_eq!(
            turned("$x = !$a || !($b = 1) || $c;")[1],
            "$a || ($b = 1) || !$c"
        );
        // What `boolean` turns around stays. With one other side it is that side alone.
        assert_eq!(
            turned("$x = $a && $b && $c === true;"),
            [
                "!($a && $b && $c === true)",
                "!$a && !$b && $c === true",
                "!$a",
                "!$b"
            ]
        );
        assert_eq!(
            turned("$x = $a && $c === true;"),
            ["!($a && $c === true)", "!$a"]
        );
        assert_eq!(turned("$x = $a instanceof B;"), ["!$a instanceof B"]);
        assert!(turned("$x = !($a instanceof B);").is_empty());
        assert_eq!(turned("$x = !($a && $b);"), ["!$a && !$b", "!$a", "!$b"]);
    }

    /// Nobody sees the value of such a statement, only what runs.
    #[test]
    fn a_value_that_is_not_used_is_not_changed() {
        assert_eq!(
            made("$a && f();", Condition),
            ["1:1 $a && f() -> false", "1:1 $a -> !$a"]
        );
        assert_eq!(
            made("$a > 1 and $b or f();", Condition),
            [
                "1:1 $a > 1 and $b or f() -> false",
                "1:1 $a > 1 and $b -> !($a > 1 and $b)",
                "1:1 $a > 1 and $b -> false",
                "1:1 $a > 1 and $b -> !($a > 1) and !$b",
                "1:1 $a > 1 -> true",
                "1:12 $b -> !$b",
            ]
        );
    }

    /// For PHP it is part of the statement, and nothing can stand in front of it.
    #[test]
    fn a_change_starts_behind_a_void() {
        assert_eq!(
            made("(void) $a && f();", Condition),
            ["1:8 $a && f() -> false", "1:8 $a -> !$a"]
        );
        assert_eq!(
            made("( VOID )/* c */ a() || f();", Condition),
            ["1:17 a() || f() -> a()", "1:17 a() -> !a()"]
        );
        assert_eq!(
            made("for ((void) $a && f(); ; ) {}", Condition)[..2],
            [
                "1:1 for ((void) $a && f(); ; ) -> for ((void) $a && f(); false; )",
                "1:13 $a && f() -> true"
            ]
        );
    }

    /// `false` would leave the left side out too, and a test that sees that says nothing of the
    /// other one.
    #[test]
    fn what_a_statement_does_first_stays() {
        assert_eq!(
            made("a($b) || f();", Condition),
            ["1:1 a($b) || f() -> a($b)", "1:1 a($b) -> !a($b)"]
        );
        assert_eq!(
            made("($a = b()) and f();", Condition),
            [
                "1:1 ($a = b()) and f() -> $a = b()",
                "1:2 $a = b() -> !($a = b())"
            ]
        );
        assert_eq!(
            made("a() || b() || f();", Condition),
            [
                "1:1 a() || b() || f() -> a() || b()",
                "1:1 a() || b() || f() -> !a() || !b() || f()",
                "1:1 a() || b() -> false",
                "1:1 a() -> !a()",
                "1:8 b() -> !b()",
            ]
        );
        // The left side of the row in the brackets, which is not used either.
        assert_eq!(
            made("$a && (b() || f());", Condition),
            [
                "1:1 $a && (b() || f()) -> false",
                "1:1 $a -> !$a",
                "1:8 b() || f() -> b()",
                "1:8 b() -> !b()",
            ]
        );
    }

    #[test]
    fn a_long_chain_in_a_test_is_left_out_once_it_does_something() {
        let deep = format!("{}a(){}", "(".repeat(210), " ? 1 : 2)".repeat(210));
        let count = |deep: &str| {
            let file = format!("<?php\n$x = {deep};");
            let found = find_mutants(&file, Path::new("a.php"), &FindOptions::default()).unwrap();
            let made = (found.mutants.iter()).filter(|m| m.mutator == Condition);
            (made.count(), found.skipped.len())
        };
        assert_eq!(count(&deep), (3 * MAX_OPERATORS, 210 - MAX_OPERATORS));
        assert_eq!(
            count(&deep.replace("a()", "$a")),
            (2 * 210 + MAX_OPERATORS, 210 - MAX_OPERATORS)
        );
    }

    #[test]
    fn booleans_turn_around() {
        assert_eq!(
            made("$x = true; $y = f(FALSE, \\true);", Boolean),
            [
                "1:6 true -> false",
                "1:19 FALSE -> true",
                "1:26 \\true -> false",
            ]
        );
        // The same change as that of the whole test, so it is made once.
        assert!(made("if (true) a();", Boolean).is_empty());
    }

    #[test]
    fn numbers_go_up_and_down() {
        assert_eq!(
            made("$x = 5; $y = 0x1_0; $z = [1.5, -3];", Number),
            [
                "1:6 5 -> 5 + 1",
                "1:6 5 -> 5 - 1",
                "1:14 0x1_0 -> 0x1_0 + 1",
                "1:14 0x1_0 -> 0x1_0 - 1",
                "1:27 1.5 -> 1.5 + 1",
                "1:27 1.5 -> 1.5 - 1",
                "1:33 3 -> 3 + 1",
                "1:33 3 -> 3 - 1",
            ]
        );
        assert_eq!(
            made("$x = 1.0; $y = 0.0;", Number),
            [
                "1:6 1.0 -> 1.0 + 1",
                "1:6 1.0 -> 0.0",
                "1:16 0.0 -> 1.0",
                "1:16 0.0 -> 0.0 - 1",
            ]
        );
    }

    #[test]
    fn a_number_that_stays_the_same_or_does_nothing_is_left_alone() {
        assert!(made("$x = 1e20; 5; $y = 99999999999999999999;", Number).is_empty());
        assert_eq!(
            made("$x = 9223372036854775807;", Number),
            ["1:6 9223372036854775807 -> 9223372036854775807 - 1"]
        );
        assert!(made("while ($a) { break 1; }", Number).is_empty());
    }

    #[test]
    fn where_only_the_truth_counts_only_a_change_that_turns_it() {
        for (src, changes) in [
            ("if ($a && 4) b();", &[][..]),
            ("if ($a && 0) b();", &["1:11 0 -> 0 + 1"]),
            ("if ($a || 0) b();", &[]),
            // The whole made true runs `a` as well.
            ("if (a() || 0) b();", &[]),
            ("if (a() && 1) b();", &[]),
            ("if ($a->b || 0) b();", &["1:14 0 -> 0 + 1"]),
            // Then `a` does not run, and with the whole made true it does.
            ("if (0 || a()) b();", &["1:5 0 -> 0 + 1"]),
            ("if (1 && a()) b();", &["1:5 1 -> 1 - 1"]),
            ("if ((a() || 0) || $b) b();", &[]),
            ("if (0) b();", &[]),
            ("if (1) b();", &[]),
            ("while (0) b();", &["1:8 0 -> 0 + 1"]),
            ("while (1) b();", &[]),
            ("$x = !0;", &["1:7 0 -> 0 + 1"]),
            ("$x = !1;", &["1:7 1 -> 1 - 1"]),
            ("if (!0) b();", &[]),
        ] {
            assert_eq!(made(src, Number), changes, "{src}");
        }
        let off = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        assert_eq!(made_with("if (1) b();", &off, Number), ["1:5 1 -> 1 - 1"]);
    }

    #[test]
    fn a_number_inside_a_text_changes_the_text() {
        assert_eq!(
            made("$x = \"a $b[0] {$c[1]}\";", Number),
            [
                "1:6 \"a $b[0] {$c[1]}\" -> \"a $b[1] {$c[1]}\"",
                "1:6 \"a $b[0] {$c[1]}\" -> \"a $b[-1] {$c[1]}\"",
                "1:19 1 -> 1 + 1",
                "1:19 1 -> 1 - 1",
            ]
        );
        assert!(made("$x = \"a $b[c]\";", Number).is_empty());
    }
}
