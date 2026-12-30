//! What is tested: `condition`.

use super::operators::{is_equality, is_order, sign_of};
use super::*;
use crate::mutant::Answer;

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

/// Whether there is a `let` in a test. Nothing can stand around one, no brackets either.
pub(in crate::rust) fn has_let(it: &Expr) -> bool {
    match it {
        Expr::Let(_) => true,
        Expr::Binary(node) => {
            matches!(node.op, BinOp::And(_)) && (has_let(&node.right) || has_let(&node.left))
        }
        _ => false,
    }
}

/// From the `if` to the end of its last block, without its attributes.
pub(in crate::rust) fn whole_if(node: &ExprIf) -> Span {
    let mut end = &node.then_branch;
    let mut last = node;
    while let Some((_, other)) = &last.else_branch {
        match &**other {
            Expr::If(next) => {
                last = next;
                end = &next.then_branch;
            }
            Expr::Block(next) => {
                end = &next.block;
                break;
            }
            _ => break,
        }
    }
    Span {
        start: place_of(node.if_token.span).start,
        end: place_of(end.brace_token.span.close()).end,
    }
}

/// Names of methods that give the opposite of each other.
pub(super) const OPPOSITES: [[&str; 2]; 2] = [["is_some", "is_none"], ["is_ok", "is_err"]];

impl Finder<'_> {
    /// The test of an `if` or a `while`, which is `statement`, or a guard. It becomes true, false
    /// and turned around. A loop that never ends says nothing, so its test never becomes true.
    pub(super) fn tested(&mut self, test: &Expr, loops: bool, statement: Option<Span>) {
        self.note_tests(test);
        if has_let(test) {
            let kind = if loops {
                Mutator::Loop
            } else {
                Mutator::Condition
            };
            let range = span_of(test);
            if let Some(statement) = statement
                && !self.too_long(kind, range)
            {
                let place = Place::Statement { statement };
                self.emit_at(kind, range, "false".to_string(), place);
            }
        } else if self.is_long() {
            let kind = if loops && !self.wanted(Mutator::Condition) {
                Mutator::Loop
            } else {
                Mutator::Condition
            };
            self.too_long(kind, span_of(test));
        } else {
            let range = span_of(without_brackets(test));
            if !loops {
                self.always(true, Mutator::Condition, range);
            }
            self.always(false, Mutator::Condition, range);
            if loops {
                // The same change, for when the other kind is off.
                self.always(false, Mutator::Loop, range);
            }
            self.turned_around(test);
        }
        self.role = Role::Test;
        self.visit_expr(test);
    }

    /// Puts a `!` in front of a test, a side of `&&` or `||`, or what is one of those as a value.
    pub(super) fn turned_around(&mut self, it: &Expr) {
        let it = without_brackets(it);
        // Where this is too long, the other changes of the same place are too and say so.
        if !self.is_long() && self.needs_not(it) {
            let text = self.negation(it);
            self.emit_as(Answer::Not, Mutator::Condition, span_of(it), text);
        }
    }

    /// Whether a `!` changes something in a way that nothing else does, as in `python::find`. It
    /// tells more than an outcome that is always the same: in a loop, values on both sides can
    /// notice each of those and still give the same with every answer turned around.
    fn needs_not(&self, it: &Expr) -> bool {
        match it {
            // `logic` takes this one away, and two of them are none.
            Expr::Unary(node) => !matches!(node.op, UnOp::Not(_)),
            // The operator is turned around instead. For numbers that is `<=` for a `>`.
            Expr::Binary(node) if is_equality(sign_of(&node.op)) => !self.wanted(Mutator::Equality),
            Expr::Binary(node) if is_order(sign_of(&node.op)) => !self.wanted(Mutator::Boundary),
            // The other name is put there instead.
            Expr::MethodCall(node) if node.args.is_empty() => {
                let has_opposite = (OPPOSITES.iter().flatten()).any(|name| node.method == name);
                !(has_opposite && self.wanted(Mutator::Logic))
            }
            // Always true or always false, as the other two changes are, or no value at all.
            Expr::Lit(_) | Expr::Let(_) | Expr::Return(_) | Expr::Break(_) | Expr::Continue(_) => {
                false
            }
            _ => true,
        }
    }

    /// `!x`, with brackets where the `!` would take only a part of it.
    pub(super) fn negation(&self, it: &Expr) -> String {
        let text = self.bare(it);
        match without_brackets(it) {
            Expr::Path(_)
            | Expr::Lit(_)
            | Expr::Call(_)
            | Expr::MethodCall(_)
            | Expr::Field(_)
            | Expr::Index(_)
            | Expr::Macro(_)
            | Expr::Await(_)
            | Expr::Try(_)
            | Expr::Unary(_) => format!("!{text}"),
            _ => format!("!({text})"),
        }
    }

    fn always(&mut self, value: bool, kind: Mutator, range: Span) {
        self.emit_as(Answer::Always(value), kind, range, value.to_string());
    }

    /// A comparison, `&&` or `||` becomes true and false.
    pub(super) fn constants(&mut self, range: Span, role: Role) {
        if role == Role::Test {
            return;
        }
        if role != Role::OrSide {
            self.always(true, Mutator::Condition, range);
        }
        if role != Role::AndSide {
            self.always(false, Mutator::Condition, range);
        }
    }

    pub(super) fn r#if(&mut self, node: &ExprIf) {
        self.tested(&node.cond, false, Some(whole_if(node)));
        if node.else_branch.is_none() {
            self.unit_block(&node.then_branch);
        }
        self.visit_block(&node.then_branch);
        if let Some((_, other)) = &node.else_branch {
            self.visit_expr(other);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Condition, Loop};

    #[test]
    fn a_test_becomes_true_and_false_and_turned_around() {
        for (src, at) in [
            ("if a { b() }", "1:4"),
            ("if a { b } else { c };", "1:4"),
            ("if ((a)) {}", "1:6"),
            ("match b { _ if a => {}, _ => {} }", "1:16"),
        ] {
            let all = ["true", "false", "!a"].map(|to| format!("{at} a -> {to}"));
            assert_eq!(made(src, Condition), all, "{src}");
        }
        assert_eq!(made("if a {} else if b {}", Condition).len(), 6);
    }

    #[test]
    fn the_not_stands_in_front_of_all_of_it() {
        for (test, turned) in [
            ("a.b", "!a.b"),
            ("*a", "!*a"),
            ("a[1]", "!a[1]"),
            ("a!(b)", "!a!(b)"),
            ("a.b()? /* c */", "!a.b()?"),
            ("a as bool", "!(a as bool)"),
            ("{ a }", "!({ a })"),
        ] {
            let made = made(&format!("if {test} {{}}"), Condition);
            assert!(made[2].ends_with(&format!("-> {turned}")), "{made:?}");
        }
    }

    #[test]
    fn a_not_is_left_out_where_another_change_does_the_same() {
        for test in ["!a", "a == b", "a < b", "a.is_some()", "a.is_err()"] {
            let made = made(&format!("if {test} {{}}"), Condition);
            assert_eq!(made.len(), 2, "{made:?}");
        }
        let options = FindOptions {
            off: vec![Mutator::Equality, Mutator::Boundary, Mutator::Logic],
            ..FindOptions::default()
        };
        for test in ["a == b", "a < b", "a.is_some()", "a.is_err()"] {
            let made = made_with(&format!("if {test} {{}}"), &options, Condition);
            assert_eq!(made.len(), 3, "{made:?}");
        }
        assert_eq!(made("if true {}", Condition), ["1:4 true -> false"]);
    }

    #[test]
    fn the_test_of_a_loop_never_becomes_true() {
        assert_eq!(
            made("while a { b(); }", Condition),
            ["1:7 a -> false", "1:7 a -> !a"]
        );
        assert_eq!(made("while a < b { c(); }", Condition).len(), 1);
    }

    #[test]
    fn an_if_let_never_matches() {
        let src = "if let Some(a) = b { c(a); } else if d {} else { e() }";
        let change = "1:4 let Some(a) = b -> false";
        assert_eq!(made(src, Condition)[0], change);
        assert_eq!(made(src, Condition).len(), 4);
        let statement = Span {
            start: START,
            end: START + src.len(),
        };
        assert_eq!(one(src, change).place, Place::Statement { statement });
    }

    #[test]
    fn a_let_among_other_tests_is_left_alone() {
        assert_eq!(
            made("if a && b && let Some(c) = d && c < 1 && e {}", Condition),
            [
                "1:4 a && b && let Some(c) = d && c < 1 && e -> false",
                "1:4 a && b -> true",
                "1:4 a -> !a",
                "1:9 b -> !b",
                "1:33 c < 1 -> true",
                "1:42 e -> !e",
            ]
        );
        assert!(made("while let Some(a) = b && c {}", Condition) == ["1:26 c -> !c"]);
        assert_eq!(
            made("while let Some(a) = b && c {}", Loop),
            ["1:7 let Some(a) = b && c -> false"]
        );
    }

    #[test]
    fn a_comparison_or_logical_expression_becomes_true_and_false() {
        for op in ["<", "<=", ">", ">=", "==", "!="] {
            assert_eq!(
                made(&format!("x = (a {op} b);"), Condition),
                [
                    format!("1:6 a {op} b -> true"),
                    format!("1:6 a {op} b -> false"),
                ]
            );
        }
        assert!(made("x = a + b; x = a & b;", Condition).is_empty());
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
            made("if a < b && !c { d(); }", Condition),
            [
                "1:4 a < b && !c -> true",
                "1:4 a < b && !c -> false",
                "1:4 a < b && !c -> !(a < b && !c)",
                "1:4 a < b && !c -> !(a < b) && c",
                "1:4 a < b -> true",
            ]
        );
    }

    #[test]
    fn a_let_inside_a_long_row_is_noted() {
        for (src, kind) in [("if let a = b {}", Condition), ("while let a = b {}", Loop)] {
            let src = format!("x = {{ {src} }}{};", " + a".repeat(250));
            let noted = (1, "let a = b".to_string(), kind, LONG_CHAIN);
            assert!(skipped(&src).contains(&noted));
        }
    }

    #[test]
    fn a_long_ladder_has_its_changes() {
        let file = format!("fn f() {{ if a {{}} {} }}", "else if a {} ".repeat(1000));
        let found = find_mutants(&file, &FindOptions::default()).unwrap();
        let tests = (found.mutants.iter()).filter(|m| m.mutator == Condition);
        assert_eq!(tests.count(), 3003);
    }
}
