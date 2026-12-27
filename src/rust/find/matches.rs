//! `match`: an arm that is left out.

use super::conditions::has_let;
use super::*;

/// A pattern and its guard. The guard is a part of the pattern in the tree.
fn parts(arm: &Arm) -> (&Pat, Option<&Expr>) {
    match &arm.pat {
        Pat::Guard(node) => (&node.pat, Some(&node.guard)),
        other => (other, None),
    }
}

impl Finder<'_> {
    pub(super) fn r#match(&mut self, node: &ExprMatch) {
        self.in_place(None, &node.expr);
        let arms: Vec<&Arm> = (node.arms.iter())
            .filter(|arm| !is_test(&arm.attrs))
            .collect();
        // Without an arm for all the rest the compiler does not let one go.
        let has_rest = (arms.iter()).any(|arm| matches!(parts(arm), (Pat::Wild(_), None)));
        for arm in arms {
            let (pattern, guard) = parts(arm);
            // Once the guard is false the arm is left out as well.
            let by_guard =
                guard.is_some_and(|guard| !has_let(guard) && self.wanted(Mutator::Condition));
            let is_rest = matches!((pattern, guard), (Pat::Wild(_), None));
            let range = span_of(pattern);
            if has_rest && !is_rest && !by_guard && !self.too_long(Mutator::Match, range) {
                let place = Place::MatchCase {
                    guard: guard.map(span_of),
                    colon: place_of(arm.fat_arrow_token.spans[0]).start,
                };
                self.emit_at(Mutator::Match, range, "never matches".to_string(), place);
            }
            self.visit_pat(pattern);
            if let Some(guard) = guard {
                self.guard(guard);
            }
            self.visit_expr(&arm.body);
        }
    }

    pub(super) fn guard(&mut self, guard: &Expr) {
        if has_let(guard) {
            self.skip(Mutator::Condition, span_of(guard), LET_GUARD);
        }
        self.tested(guard, false, None);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Condition, Match, Number};

    #[test]
    fn an_arm_is_left_out_when_there_is_one_for_the_rest() {
        let src = "match a { 1 | 2 => b, Some(c) if d => c, #[e] f => g, _ => h }";
        assert_eq!(
            made(src, Match),
            ["1:11 1 | 2 -> never matches", "1:47 f -> never matches"]
        );
        let m = one(src, "1:11 1 | 2 -> never matches");
        let colon = START + src.find("=>").unwrap();
        assert_eq!(m.place, Place::MatchCase { guard: None, colon });
        for src in [
            "match a { 1 => b, c => d }",
            "match a { 1 => b, _ if c => d, e => f }",
            "match a { _ => b }",
        ] {
            assert!(made(src, Match).is_empty(), "{src}");
        }
    }

    #[test]
    fn an_arm_with_a_guard_changes_by_its_guard() {
        let src = "match a { b if c < 1 => d, _ => e }";
        assert_eq!(
            made(src, Condition),
            ["1:16 c < 1 -> true", "1:16 c < 1 -> false"]
        );
        let options = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        assert_eq!(made_with(src, &options, Match), ["1:11 b -> never matches"]);
        let src = "match a { b if let Some(c) = d => c, _ => e }";
        assert_eq!(made(src, Match), ["1:11 b -> never matches"]);
        assert_eq!(skipped(src)[0].3, LET_GUARD);
    }

    #[test]
    fn a_pattern_stays() {
        let src = "match a { -1 | 2..=3 => b, _ => c }";
        assert!(made(src, Number).is_empty());
        let noted = |text: &str| (1, text.to_string(), Number, PATTERN);
        assert_eq!(skipped(src), [noted("-1"), noted("2"), noted("3")]);
        assert_eq!(skipped("if let Some(1) = a {}"), [noted("1")]);
        assert_eq!(skipped("let (1, a) = b else { c };"), [noted("1")]);
    }
}
