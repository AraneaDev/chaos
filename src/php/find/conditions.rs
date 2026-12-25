//! Tests and values: `condition`, `boolean` and `number`.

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

/// A number as it is written.
pub(super) fn number_of(literal: &Literal<'_>) -> Option<f64> {
    match literal {
        // What is too large for an integer is a float.
        Literal::Integer(number) => Some(number.value.map_or(f64::MAX, |value| value as f64)),
        Literal::Float(number) => Some(number.value.0),
        _ => None,
    }
}

impl<'t> Finder<'t> {
    /// Walks the test of a statement or of `?:`, which becomes true and false. A loop that
    /// never ends says nothing, so its test only becomes false.
    pub(super) fn tested(&mut self, test: &'t Expression<'t>, loops: bool) {
        // Only a condition mutator that is on makes a 0 test true or a 1 test false;
        // without it the number is the one mutant that does.
        let on = self.wanted(Mutator::Condition);
        let made = Constants {
            always_true: on && !loops,
            always_false: on,
        };
        self.truth_only(test, made);
        let range = span_of(test.unparenthesized());
        if !loops {
            self.emit(Mutator::Condition, range, "true".to_string());
        }
        self.emit(Mutator::Condition, range, "false".to_string());
        self.role = Role::Test;
        self.expression(test);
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

    /// `a ?: b` is a test and a value in one, so it becomes one of the two.
    pub(super) fn either(&mut self, node: &Conditional<'_>) {
        if self.too_long(Mutator::Condition, span_of(node)) {
            return;
        }
        for side in [node.condition, node.r#else] {
            let text = self.bare(side);
            self.emit(Mutator::Condition, span_of(node), text);
        }
    }

    /// A comparison or a logical expression becomes true and false.
    pub(super) fn constants(&mut self, range: Span, role: Role) {
        if role == Role::Test || self.too_long(Mutator::Condition, range) {
            return;
        }
        if role != Role::OrSide {
            self.emit(Mutator::Condition, range, "true".to_string());
        }
        if role != Role::AndSide {
            self.emit(Mutator::Condition, range, "false".to_string());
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
                // also leaves out what runs before that side.
                let mut nothing_ran = true;
                for side in [node.lhs, node.rhs] {
                    let made = Constants {
                        always_true: made.always_true && is_or && nothing_ran,
                        always_false: made.always_false && is_and && nothing_ran,
                    };
                    self.truth_only(side, made);
                    let side = side.unparenthesized();
                    nothing_ran &= side.is_variable() || side.is_literal();
                }
            }
            Expression::UnaryPrefix(node) if node.operator.is_not() => {
                let made = Constants {
                    always_true: made.always_false,
                    always_false: made.always_true,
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

    /// `\true` and `\false`. Without the backslash they are literals.
    pub(super) fn constant_name(&mut self, range: Span, node: &ConstantAccess<'_>) {
        for (name, value) in [("\\true", true), ("\\false", false)] {
            if node.name.value().eq_ignore_ascii_case(name.as_bytes()) {
                self.boolean(range, value);
            }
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
            self.emit(Mutator::Number, range, text);
        }
        if steps.down && (value - 1.0 != value || is_largest) {
            let text = if is_float && value == 1.0 {
                "0.0".to_string()
            } else {
                format!("{number} - 1")
            };
            self.emit(Mutator::Number, range, text);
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
            assert_eq!(got.len(), 2, "{src}");
            assert!(got[0].ends_with(" $a -> true"), "{got:?}");
            assert!(got[1].ends_with(" $a -> false"), "{got:?}");
        }
        for src in [
            "if ($a) {} elseif ($b) {}",
            "if ($a) {} else if ($b) {}",
            "if ($a): elseif ($b): endif;",
        ] {
            assert_eq!(made(src, Condition).len(), 4, "{src}");
        }
        // Without the brackets the source has around it.
        assert_eq!(made("if (($a)) b();", Condition)[0], "1:6 $a -> true");
    }

    #[test]
    fn the_test_of_a_loop_only_becomes_false() {
        for (src, change) in [
            ("while ($a) b();", "1:8 $a -> false"),
            ("while ($a): endwhile;", "1:8 $a -> false"),
            ("do b(); while ($a);", "1:16 $a -> false"),
            ("for ($b; $a; $c) d();", "1:10 $a -> false"),
            ("for (; $c, $a;) d();", "1:12 $a -> false"),
            ("while ($a < $b) c();", "1:8 $a < $b -> false"),
            ("while (true) c();", "1:8 true -> false"),
        ] {
            assert_eq!(made(src, Condition), [change], "{src}");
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
        for op in [
            "<",
            "<=",
            ">",
            ">=",
            "==",
            "!=",
            "<>",
            "===",
            "!==",
            "instanceof",
            "&&",
            "||",
        ] {
            assert_eq!(
                made(&format!("$x = $a {op} $b;"), Condition),
                [
                    format!("1:6 $a {op} $b -> true"),
                    format!("1:6 $a {op} $b -> false"),
                ]
            );
        }
        for op in ["and", "or", "xor"] {
            assert_eq!(made(&format!("$x = ($a {op} $b);"), Condition).len(), 2);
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
                "1:6 $a < $b -> false",
                "1:18 $c < $d -> false",
            ]
        );
        assert_eq!(
            made("if ($a < $b and $c) d();", Condition),
            [
                "1:5 $a < $b and $c -> true",
                "1:5 $a < $b and $c -> false",
                "1:5 $a < $b -> true",
            ]
        );
        // Not in what a function in there tests.
        assert_eq!(made("$x = $a || f($b < $c);", Condition).len(), 4);
        assert_eq!(made("$x = $a || (fn () => $b < $c);", Condition).len(), 4);
    }

    #[test]
    fn a_short_conditional_becomes_one_of_its_sides() {
        assert_eq!(
            made("$x = ($a) ?: $b;", Condition),
            ["1:6 ($a) ?: $b -> $a", "1:6 ($a) ?: $b -> $b"]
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
            ("if (a() || 0) b();", &["1:12 0 -> 0 + 1"]),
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
