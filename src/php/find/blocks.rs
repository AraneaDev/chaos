//! What runs and what does not: `loop`, `branch`, `match` and `exception`.

use super::*;

/// What a `break` or a `continue` can leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Around {
    Loop,
    Switch,
}

/// How the report shows a value that never comes.
const NEVER: &str = "never matches";

/// Whether something can be worked out twice without a trace.
fn is_plain(expr: &Expression<'_>) -> bool {
    match expr.unparenthesized() {
        Expression::Variable(Variable::Direct(_)) => true,
        Expression::Access(Access::Property(node)) => {
            node.property.is_identifier() && is_plain(node.object)
        }
        Expression::ArrayAccess(node) => is_plain(node.array) && is_plain(node.index),
        other => other.is_literal(),
    }
}

/// The variable of a `foreach` that is a reference, also inside a list.
fn is_by_reference(target: &Expression<'_>) -> bool {
    let elements = match target {
        Expression::UnaryPrefix(node) => return node.operator.is_reference(),
        Expression::Array(node) => &node.elements,
        Expression::LegacyArray(node) => &node.elements,
        Expression::List(node) => &node.elements,
        _ => return false,
    };
    (elements.iter()).any(|element| element.get_value().is_some_and(is_by_reference))
}

/// The types of a `catch`, one by one.
fn types<'b, 'a>(hint: &'b Hint<'a>, all: &mut Vec<&'b Hint<'a>>) {
    match hint {
        Hint::Union(both) => {
            types(both.left, all);
            types(both.right, all);
        }
        other => all.push(other),
    }
}

impl<'t> Finder<'t> {
    pub(super) fn emptied(&mut self, mutator: Mutator, block: &Block<'_>, place: Place) {
        let range = span_of(block);
        let original = if self.text(range).contains('\n') {
            format!("{{ {} }}", self.first_of(block.statements.nodes))
        } else {
            normalise(self.text(range))
        };
        self.emit_full(mutator, range, original, "{}".to_string(), None, place);
    }

    /// The first line of some statements, which says which ones they are. All of them would be
    /// all that is nested in them as well.
    fn first_of(&self, body: &[Statement<'_>]) -> String {
        let first = body.first().map_or("", |first| self.text(span_of(first)));
        let line = normalise(first.lines().next().unwrap_or_default());
        if body.len() > 1 || first.contains('\n') {
            format!("{line} ...")
        } else {
            line
        }
    }

    /// Walks the body of a loop or a switch.
    pub(super) fn inside(&mut self, what: Around, walk: impl FnOnce(&mut Self)) {
        self.around.push(what);
        walk(self);
        self.around.pop();
    }

    /// `foreach` over nothing. Says whether it goes by reference, so that the value has to stay
    /// what it is.
    pub(super) fn over_nothing(&mut self, node: &Foreach<'_>) -> bool {
        let by_reference = is_by_reference(node.target.value());
        let place = if by_reference {
            Place::Statement {
                statement: self.without_tag(span_of(node)),
            }
        } else {
            Place::Expression
        };
        let range = span_of(node.expression.unparenthesized());
        self.emit_at(Mutator::Loop, range, "[]".to_string(), place);
        by_reference
    }

    /// `break` and `continue`, each into the other, where that is about a loop. PHP warns about
    /// a `continue` for a `switch` while it reads the file, and it does what `break` does.
    pub(super) fn jump(
        &mut self,
        statement: Span,
        word: mago_span::Span,
        level: Option<&Expression<'_>>,
        to: &str,
    ) {
        let levels = match level.map(Expression::unparenthesized) {
            None => 1,
            Some(Expression::Literal(Literal::Integer(number))) => number.value.unwrap_or(1).max(1),
            Some(_) => return,
        };
        let target = usize::try_from(levels)
            .ok()
            .and_then(|levels| self.around.len().checked_sub(levels))
            .map(|index| self.around[index]);
        if target != Some(Around::Loop) {
            return;
        }
        let word = span_of(&word);
        let range = Span {
            start: word.start,
            end: level.map_or(word.end, |level| span_of(level).end),
        };
        let text = self.splice(range, &[(word, to.to_string())]);
        self.emit_at(Mutator::Loop, range, text, Place::Statement { statement });
    }

    pub(super) fn switch(&mut self, node: &'t Switch<'t>) {
        self.expression(node.expression);
        let cases = node.body.cases();
        // A value that is equal to none that the `switch` can have.
        let never = match node.expression.unparenthesized() {
            Expression::Literal(Literal::True(_)) => "false".to_string(),
            subject if is_plain(subject) => format!("!({})", self.bare(subject)),
            // Only equal to nothing at all.
            _ => "[]".to_string(),
        };
        let mut shares = false;
        for case in cases {
            // One of several names of the same code.
            let is_empty = case.statements().is_empty();
            if let Some(value) = case.expression()
                && (is_empty || shares)
            {
                self.never(Mutator::Branch, value, &never);
            }
            shares = is_empty;
            self.case(case);
            if let SwitchCase::Expression(case) = case {
                self.expression(case.expression);
            }
            self.inside(Around::Switch, |this| match case {
                SwitchCase::Expression(case) => this.statements(case.statements.nodes),
                SwitchCase::Default(case) => this.statements(case.statements.nodes),
            });
        }
    }

    /// The value that something is compared with becomes one that never comes.
    fn never(&mut self, mutator: Mutator, value: &Expression<'_>, never: &str) {
        let range = span_of(value.unparenthesized());
        let original = normalise(self.text(range));
        let shown = if never == "false" { never } else { NEVER };
        self.emit_full(
            mutator,
            range,
            original,
            shown.to_string(),
            (shown != never).then(|| never.to_string()),
            Place::Expression,
        );
    }

    /// A `case` with statements loses them, so that it goes on with the next one.
    fn case(&mut self, case: &SwitchCase<'_>) {
        if case.statements().iter().all(Statement::is_noop) {
            return;
        }
        let range = span_of(case);
        let separator = span_of(case.separator());
        let header = Span {
            start: range.start,
            end: separator.end,
        };
        let original = if self.text(range).contains('\n') {
            let header = normalise(self.text(header));
            format!("{header} {}", self.first_of(case.statements()))
        } else {
            normalise(self.text(range))
        };
        self.emit_full(
            Mutator::Branch,
            range,
            original,
            self.splice(header, &[]),
            None,
            Place::MatchCase {
                guard: None,
                colon: separator.start,
            },
        );
    }

    pub(super) fn r#match(&mut self, node: &'t Match<'t>) {
        self.expression(node.expression);
        let on_true = matches!(
            node.expression.unparenthesized(),
            Expression::Literal(Literal::True(_))
        );
        // `NAN` is not even identical to itself.
        let never = if on_true { "false" } else { "\\NAN" };
        for arm in node.arms.nodes {
            match arm {
                MatchArm::Expression(arm) => {
                    for condition in arm.conditions.nodes {
                        self.never(Mutator::Match, condition, never);
                        self.apart(|this| this.expression(condition));
                    }
                }
                MatchArm::Default(arm) if node.arms.len() > 1 => {
                    let range = span_of(arm.expression.unparenthesized());
                    let text = "throw new \\UnhandledMatchError()".to_string();
                    self.emit(Mutator::Match, range, text);
                }
                MatchArm::Default(_) => {}
            }
            let value = match arm {
                MatchArm::Expression(arm) => arm.expression,
                MatchArm::Default(arm) => arm.expression,
            };
            self.apart(|this| this.expression(value));
        }
    }

    pub(super) fn r#try(&mut self, node: &'t Try<'t>) {
        self.statements(node.block.statements.nodes);
        let several = node.catch_clauses.len() > 1;
        for clause in node.catch_clauses.nodes {
            self.not_caught(clause, several);
            self.statements(clause.block.statements.nodes);
        }
        if let Some(last) = &node.finally_clause {
            if !last.block.statements.iter().all(Statement::is_noop) {
                let statement = span_of(&last.block);
                self.emptied(Mutator::Branch, &last.block, Place::Statement { statement });
            }
            self.statements(last.block.statements.nodes);
        }
    }

    /// A `catch` throws what it has caught again, all of it when there are several, and each of
    /// its types when it has more than one.
    fn not_caught(&mut self, clause: &TryCatchClause<'_>, several: bool) {
        let range = Span {
            start: span_of(&clause.r#catch).start,
            end: span_of(&clause.right_parenthesis).end,
        };
        let variable = clause.variable.as_ref().map(span_of);
        let place = Place::CatchBody {
            insert_at: span_of(&clause.block.left_brace).end,
            variable_at: (variable.is_none()).then(|| span_of(&clause.hint).end),
        };
        let name = variable.map_or("$chaosCaught", |variable| self.text(variable));
        let original = normalise(&self.splice(range, &[]));
        let mut changes = Vec::new();
        if several && !clause.block.statements.iter().all(Statement::is_noop) {
            let rethrow = format!("throw {name};");
            changes.push((format!("{original} {{ {rethrow} }}"), rethrow));
        }
        let mut all = Vec::new();
        types(&clause.hint, &mut all);
        let all: Vec<&str> = all
            .into_iter()
            .map(|hint| self.text(span_of(hint)))
            .collect();
        for (index, left_out) in all.iter().enumerate().filter(|_| all.len() > 1) {
            let mut others = all.clone();
            others.remove(index);
            let variable = variable.map_or(String::new(), |v| format!(" {}", self.text(v)));
            changes.push((
                format!("catch ({}{variable})", others.join(" | ")),
                format!("if ({name} instanceof {left_out}) {{ throw {name}; }}"),
            ));
        }
        for (shown, written) in changes {
            let original = original.clone();
            self.emit_full(
                Mutator::Exception,
                range,
                original,
                shown,
                Some(written),
                place,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Branch, Exception, Loop, Match};

    #[test]
    fn a_foreach_goes_over_nothing() {
        for src in [
            "foreach ($a as $b) c();",
            "foreach ($a as $b => $c): d(); endforeach;",
            "foreach ($a as [$b, $c]) {}",
        ] {
            assert_eq!(made(src, Loop), ["1:10 $a -> []"], "{src}");
            assert_eq!(one(src, "1:10 $a -> []").place, Place::Expression);
        }
        // Nothing can stand around the value here.
        for src in [
            "foreach ($a as &$b) c();",
            "foreach ($a as $b => &$c) {}",
            "foreach ($a as [$b, &$c]) {}",
        ] {
            let statement = Span {
                start: 6,
                end: 6 + src.len(),
            };
            assert_eq!(
                one(src, "1:10 $a -> []").place,
                Place::Statement { statement }
            );
        }
    }

    #[test]
    fn break_and_continue_become_each_other_in_a_loop() {
        assert_eq!(
            made("while ($a) { if ($b) break; continue; }", Loop),
            ["1:22 break -> continue", "1:29 continue -> break"]
        );
        assert_eq!(
            made("for (;;) { do { break 2; } while ($a); }", Loop),
            ["1:17 break 2 -> continue 2"]
        );
        let src = "for (;;) switch ($a) { case 1: continue 2; }";
        assert_eq!(made(src, Loop), ["1:32 continue 2 -> break 2"]);
        for src in [
            "switch ($a) { case 1: break; }",
            "for (;;) switch ($a) { case 1: break; }",
            "for (;;) switch ($a) { case 1: if ($b) { continue; } }",
            // A function in a loop is not in that loop.
            "for (;;) { f(function () { switch ($a) { case 1: break; } }); }",
        ] {
            assert!(made(src, Loop).is_empty(), "{src}");
        }
        let src = "while ($a) { break ; }";
        let statement = Span { start: 19, end: 26 };
        assert_eq!(
            one(src, "1:14 break -> continue").place,
            Place::Statement { statement }
        );
    }

    #[test]
    fn a_case_is_emptied() {
        assert_eq!(
            made(
                "switch ($a) { case 1: b(); break; default: { c(); } }",
                Branch
            ),
            [
                "1:15 case 1: b(); break; -> case 1:",
                "1:35 default: { c(); } -> default:",
            ]
        );
        assert_eq!(
            made(
                "switch ($a) {\n  case 1 /* : */ ; b();\n    c();\n}",
                Branch
            ),
            ["2:3 case 1 /* : */ ; b(); ... -> case 1  ;"]
        );
        let src = "switch ($a): case 1: b(); endswitch;";
        assert_eq!(made(src, Branch), ["1:14 case 1: b(); -> case 1:"]);
    }

    #[test]
    fn a_case_that_shares_its_code_never_matches() {
        let src = "switch ($a) { case 1: case 2: b(); case 3: c(); }";
        assert_eq!(
            made(src, Branch),
            [
                "1:20 1 -> never matches",
                "1:23 case 2: b(); -> case 2:",
                "1:28 2 -> never matches",
                "1:36 case 3: c(); -> case 3:",
            ]
        );
        for (subject, never) in [
            ("$a", "!($a)"),
            ("$a->b['c']", "!($a->b['c'])"),
            ("(f())", "[]"),
        ] {
            let src = format!("switch ({subject}) {{ case 1: case 2: b(); }}");
            let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
            let never_matches = found.mutants.iter().filter(|m| m.replacement == NEVER);
            let written: Vec<_> = never_matches.map(Mutant::code).collect();
            assert_eq!(written, [never, never], "{src}");
        }
        let src = "switch (true) { case $a: case $b: c(); }";
        has(src, Branch, &["1:22 $a -> false", "1:31 $b -> false"]);
    }

    #[test]
    fn an_arm_of_a_match_is_never_chosen() {
        let src = "$x = match ($a) { 1 => $b, 2, 3 => $c, default => $d };";
        assert_eq!(
            made(src, Match),
            [
                "1:19 1 -> never matches",
                "1:28 2 -> never matches",
                "1:31 3 -> never matches",
                "1:51 $d -> throw new \\UnhandledMatchError()",
            ]
        );
        assert_eq!(one(src, "1:19 1 -> never matches").code(), "\\NAN");
        let src = "$x = match (true) { $a > 1 => $b, $c => $d };";
        assert_eq!(
            made(src, Match),
            ["1:21 $a > 1 -> false", "1:35 $c -> false"]
        );
        assert!(made("$x = match ($a) { default => $d };", Match).is_empty());
    }

    #[test]
    fn a_catch_throws_again_what_it_caught() {
        let src = "try { a(); } catch (A $e) { b(); } catch (B) { c(); } catch (C $f) {}";
        assert_eq!(
            made(src, Exception),
            [
                "1:14 catch (A $e) -> catch (A $e) { throw $e; }",
                "1:36 catch (B) -> catch (B) { throw $chaosCaught; }",
            ]
        );
        let named = one(src, "1:14 catch (A $e) -> catch (A $e) { throw $e; }");
        assert_eq!(named.code(), "throw $e;");
        let place = Place::CatchBody {
            insert_at: 6 + 27,
            variable_at: None,
        };
        assert_eq!(named.place, place);
        let bare = one(src, "1:36 catch (B) -> catch (B) { throw $chaosCaught; }");
        let place = Place::CatchBody {
            insert_at: 6 + 46,
            variable_at: Some(6 + 43),
        };
        assert_eq!(bare.place, place);
        assert!(made("try { a(); } catch (A $e) { b(); }", Exception).is_empty());
        assert!(made("try { a(); } finally { b(); }", Exception).is_empty());
    }

    #[test]
    fn a_catch_of_several_types_leaves_each_of_them_out() {
        let src = "try { a(); } catch (A|\\B\\C $e) {}";
        let change = "1:14 catch (A|\\B\\C $e) -> catch (A $e)";
        assert_eq!(
            made(src, Exception),
            ["1:14 catch (A|\\B\\C $e) -> catch (\\B\\C $e)", change]
        );
        assert_eq!(
            one(src, change).code(),
            "if ($e instanceof \\B\\C) { throw $e; }"
        );
    }

    #[test]
    fn a_finally_is_emptied() {
        let src = "try { a(); } finally { b(); }";
        assert_eq!(made(src, Branch), ["1:22 { b(); } -> {}"]);
        let statement = Span { start: 27, end: 35 };
        assert_eq!(
            one(src, "1:22 { b(); } -> {}").place,
            Place::Statement { statement }
        );
        assert!(made("try { a(); } finally { /* b */ }", Branch).is_empty());
    }
}
