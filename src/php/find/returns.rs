//! What a function gives back: `return`, and what `sign` and `collection` do with that.

use super::conditions::{acts, number_of};
use super::walk::Spot;
use super::*;

const REFERENCE: &str = "it has to stay a reference";

/// The type of what a function gives back.
#[derive(Debug, Clone, Copy)]
pub(super) struct Returns<'t>(Option<&'t Hint<'t>>);

fn allows_null(hint: &Hint<'_>) -> bool {
    match hint {
        Hint::Null(_) | Hint::Nullable(_) | Hint::Mixed(_) => true,
        Hint::Parenthesized(inner) => allows_null(inner.hint),
        Hint::Union(both) => allows_null(both.left) || allows_null(both.right),
        _ => false,
    }
}

/// An empty value that a type allows, of a union that of the first type that has one.
fn empty(hint: &Hint<'_>) -> Option<&'static str> {
    match hint {
        Hint::Integer(_) => Some("0"),
        Hint::Float(_) => Some("0.0"),
        Hint::String(_) => Some("''"),
        Hint::Bool(_) | Hint::False(_) => Some("false"),
        Hint::Array(_) | Hint::Iterable(_) => Some("[]"),
        Hint::Parenthesized(inner) => empty(inner.hint),
        Hint::Union(both) => empty(both.left).or_else(|| empty(both.right)),
        _ => None,
    }
}

/// Whether `value` is what `instead` says, in whatever way it is written.
fn is_same(value: &Expression<'_>, text: &str, instead: &str) -> bool {
    match value {
        Expression::Array(node) => instead == "[]" && node.elements.is_empty(),
        Expression::LegacyArray(node) => instead == "[]" && node.elements.is_empty(),
        Expression::Literal(Literal::String(_)) => {
            instead == "''" && text.trim_start_matches(['b', 'B']).len() == 2
        }
        _ => text.eq_ignore_ascii_case(instead),
    }
}

impl<'t> Returns<'t> {
    pub(super) fn of(hint: Option<&'t Hint<'t>>) -> Self {
        Returns(hint)
    }

    /// Whether a function can do without a `return`.
    pub(super) fn is_nothing(self) -> bool {
        matches!(self.0, None | Some(Hint::Void(_)))
    }

    /// What takes the place of a value that is given back.
    fn instead(self) -> Option<&'static str> {
        match self.0 {
            None => Some("null"),
            Some(hint) if allows_null(hint) => Some("null"),
            Some(hint) => empty(hint),
        }
    }
}

/// What is left of a generator that has every `yield` in the value it gives back.
const NO_YIELD: &str = "yield from []";

/// A function that the walk is in.
pub(super) struct Running<'t> {
    pub returns: Returns<'t>,
    pub by_reference: bool,
    /// Where its `yield`s start. With one it gives back a generator, whose type says nothing about
    /// its `return`.
    pub yields: Vec<usize>,
    given: Vec<Given<'t>>,
}

/// A `return` with its value, if it has one. An arrow function has a value and no statement.
struct Given<'t> {
    value: Option<&'t Expression<'t>>,
    statement: Option<Span>,
    /// Whether something can run after it when it is not there.
    goes_on: bool,
}

impl<'t> Running<'t> {
    pub(super) fn new(returns: Returns<'t>, by_reference: bool) -> Self {
        Running {
            returns,
            by_reference,
            yields: Vec::new(),
            given: Vec::new(),
        }
    }
}

impl<'t> Finder<'t> {
    /// Whether something runs once this statement is reached, when `goes_on` says that about what
    /// is behind it. Without a `return` in front of it, the code can come here.
    pub(super) fn does_something(&self, statement: &Statement<'_>, goes_on: bool) -> bool {
        match statement {
            Statement::Block(block) => (block.statements.iter().rev())
                .fold(goes_on, |goes_on, inner| {
                    self.does_something(inner, goes_on)
                }),
            // The same as the end of the function.
            Statement::Return(node) => (node.value).is_some_and(|value| {
                !matches!(
                    value.unparenthesized(),
                    Expression::Literal(Literal::Null(_))
                )
            }),
            // A `break` goes to what is behind its loop or `switch`, and so does a `continue` in a
            // `switch`. In a loop that goes to the next round.
            Statement::Break(node) => self.jumps_to(node.level).is_none_or(|(_, after)| after),
            Statement::Continue(node) => match self.jumps_to(node.level) {
                Some((Around::Switch, after)) => after,
                _ => true,
            },
            Statement::Label(_) | Statement::OpeningTag(_) | Statement::ClosingTag(_) => goes_on,
            other => !other.is_noop() || goes_on,
        }
    }

    /// Keeps a `return` for the end of its function. An arrow function gives back a value without
    /// a statement.
    pub(super) fn returns(&mut self, value: Option<&'t Expression<'t>>, statement: Option<Span>) {
        let goes_on = self.goes_on;
        if let Some(running) = self.running.last_mut() {
            running.given.push(Given {
                value,
                statement,
                goes_on,
            });
        } else if let Some(value) = value {
            // A file gives back a value to whoever includes it.
            self.instead_of(value, "null", Some(Place::Expression), false);
        }
    }

    /// Makes the changes of every `return` of a function, now that all of it is known.
    pub(super) fn at_its_end(&mut self, running: Running<'t>, body_end: usize) {
        let must_return = running.yields.is_empty() && !running.returns.is_nothing();
        let returns = if !running.yields.is_empty() {
            Returns(None)
        } else {
            running.returns
        };
        for given in running.given {
            let Given {
                value, statement, ..
            } = given;
            // Nothing can stand around a value that has to stay a reference.
            let place = match statement {
                Some(statement) if running.by_reference => Some(Place::Statement { statement }),
                None if running.by_reference => None,
                _ => Some(Place::Expression),
            };
            let before = self.mutants.len();
            if let (Some(value), Some(instead)) = (value, returns.instead()) {
                let range = span_of(value);
                let is_own = |at: &&usize| range.start <= **at && **at < range.end;
                let own = running.yields.iter().filter(is_own).count();
                // The original is still there with the switch on, so it stays a generator. PHP does
                // not compile a `yield from` in one that gives references.
                let is_all = own > 0 && own == running.yields.len() && !running.by_reference;
                let instead = if is_all { NO_YIELD } else { instead };
                // Taking the `return` away is a change of its own where something comes after it.
                let is_empty_text = instead == "''"
                    && is_same(value.unparenthesized(), self.bare(value).as_str(), instead);
                if is_empty_text && statement.is_some() && !given.goes_on {
                    self.instead_of(value, &format!("'{}'", literals::TEXT), place, false);
                } else {
                    self.instead_of(value, instead, place, own > 0);
                }
            }
            // Without it the function goes on, and at its end that would be the same as `null`.
            // With a type PHP throws an error there, which is a change where the value has none.
            let has_other = self.mutants.len() > before
                || value.is_some_and(|value| {
                    let value = value.unparenthesized();
                    matches!(value, Expression::Literal(literal) if !matches!(literal, Literal::Null(_)))
                });
            let is_missed = |statement: Span| {
                let behind = Span {
                    start: statement.end,
                    end: body_end,
                };
                must_return
                    && !has_other
                    && (self.splice(behind, &[])).contains(|c: char| c != '}' && !c.is_whitespace())
            };
            if let Some(statement) = statement
                && (given.goes_on || is_missed(statement))
            {
                let place = Place::Statement { statement };
                self.emit_at(Mutator::Return, statement, ";".to_string(), place);
            }
        }
    }

    /// Without a place the change is noted as skipped.
    fn instead_of(
        &mut self,
        value: &Expression<'_>,
        instead: &str,
        place: Option<Place>,
        yields: bool,
    ) {
        let value = value.unparenthesized();
        let range = span_of(value);
        if is_same(value, self.text(range), instead) {
            return;
        }
        let Some(place) = place else {
            if self.wanted(Mutator::Return) {
                self.skip(Mutator::Return, range, REFERENCE);
            }
            return;
        };
        // What it does besides giving back a value stays, as in a condition and with Infection.
        let still_runs = match value {
            // The text of a generator that gives nothing would not be true with a `yield` kept.
            Expression::Call(_) | Expression::Instantiation(_) => instead != NO_YIELD,
            // Behind these nothing would be given back, so nothing would change.
            Expression::Throw(_)
            | Expression::Construct(Construct::Exit(_) | Construct::Die(_)) => false,
            // A `yield` in it goes away. As a reference it can be made by reading it.
            _ => place == Place::Expression && !yields && acts(value),
        };
        let mut written = still_runs.then(|| self.kept(range, instead));
        // PHP does not compile an item of such a list where it wants a reference.
        if let Some(written) = &mut written
            && matches!(place, Place::Statement { .. })
        {
            written.push_str(&format!(" ?? {instead}"));
        }
        let original = normalise(self.text(range));
        self.emit_full(
            Mutator::Return,
            range,
            original,
            instead.to_string(),
            written,
            place,
        );
    }

    /// Walks to a value that is given back.
    pub(super) fn given_back(&mut self, value: &'t Expression<'t>) {
        let (hint, by_reference) = match self.running.last() {
            Some(running) => (running.returns.0, running.by_reference),
            None => (None, false),
        };
        if by_reference {
            return self.variable(value, Spot::Fixed);
        }
        let bare = value.unparenthesized();
        let range = span_of(bare);
        match bare {
            Expression::Literal(number) if number_of(number).is_some_and(|n| n != 0.0) => {
                self.emit(Mutator::Sign, range, format!("-{}", self.text(range)));
            }
            Expression::Variable(Variable::Direct(_)) if matches!(hint, Some(Hint::Array(_))) => {
                let text = format!("\\array_slice({}, 0, 1, true)", self.text(range));
                self.emit(Mutator::Collection, range, text);
            }
            _ => {}
        }
        self.expression(value);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Collection, Return, Sign};

    /// What a value becomes in a function of this type.
    fn instead(hint: &str) -> Vec<String> {
        let start = format!("function f(){hint} {{ return ");
        let prefix = format!("1:{} $a -> ", start.len() + 1);
        made(&format!("{start}$a; }}"), Return)
            .iter()
            .map(|m| m.strip_prefix(&prefix).unwrap().to_string())
            .collect()
    }

    #[test]
    fn return_of_a_declared_type_stays_valid() {
        for (hint, expected) in [
            ("", Some("null")),
            (": int", Some("0")),
            (": INT", Some("0")),
            (": float", Some("0.0")),
            (": string", Some("''")),
            (": bool", Some("false")),
            (": array", Some("[]")),
            (": iterable", Some("[]")),
            (": mixed", Some("null")),
            (": ?int", Some("null")),
            (": ?B", Some("null")),
            (": null|B", Some("null")),
            (": B|null", Some("null")),
            (": (B&C)|null", Some("null")),
            (": int|string", Some("0")),
            (": B|string", Some("''")),
            (": B|false", Some("false")),
            (": (B&C)|array", Some("[]")),
            (": static", None),
            (": self", None),
            (": B", None),
            (": \\B\\C", None),
            (": B|C", None),
            (": B&C", None),
            (": object", None),
            (": callable", None),
            (": true", None),
            (": never", None),
        ] {
            let expected: Vec<&str> = expected.into_iter().collect();
            assert_eq!(instead(hint), expected, "{hint}");
        }
        assert!(made("function f(): void { return; }", Return).is_empty());
    }

    #[test]
    fn a_value_that_is_the_same_stays() {
        for src in [
            "function f() { return null; }",
            "function f() { return NULL; }",
            "function f(): int { return 0; }",
            "function f(): array { return []; }",
            "function f(): array { return array(); }",
        ] {
            assert!(made(src, Return).is_empty(), "{src}");
        }
        // `boolean` makes the only one that there is.
        assert!(made("function f(): bool { return true; }", Return).is_empty());
    }

    #[test]
    fn an_empty_text_at_the_end_is_filled() {
        let filled = "'Changed the text!'";
        for hint in ["string", "string|false", "A|string"] {
            for text in ["''", "\"\""] {
                let src = format!("function f(): {hint} {{ return {text}; }}");
                let at = src.find(text).unwrap() + 1;
                assert_eq!(
                    made(&src, Return),
                    [format!("1:{at} {text} -> {filled}")],
                    "{src}"
                );
            }
        }
        let src = "function f(): string { try { return a(); } catch (B) { return ''; } }";
        assert_eq!(made(src, Return)[1], format!("1:63 '' -> {filled}"));
        // These have a change already.
        for src in [
            "function f(): ?string { return ''; }",
            "function f(): int|string { return ''; }",
            "function f() { return ''; }",
            "function f(): string { if ($a) { return ''; } return $b; }",
        ] {
            assert!(!made(src, Return).is_empty());
            assert!(!made(src, Return).concat().contains(filled), "{src}");
        }
        // Only one change where the texts are changed as well.
        let strings = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        let src = "<?php\nfunction f(): string { return ''; }";
        assert_eq!(found_in(src, &strings).mutants.len(), 1);
    }

    /// Without it PHP throws an error, since the function has a type.
    #[test]
    fn a_last_return_without_another_value_goes_away_in_front_of_other_code() {
        for (hint, value, gone) in [
            ("?A", "null", true),
            ("array", "[]", true),
            ("A", "$b", true),
            ("self", "new A()", true),
            // These have another change.
            ("?A", "$b", false),
            ("string", "''", false),
            ("int", "0", false),
            ("bool", "true", false),
        ] {
            let there = |body: &str| {
                let src = format!("function f(): {hint} {{ {body} }}");
                made(&src, Return).iter().any(|m| m.ends_with(" -> ;"))
            };
            let last = format!("return {value};");
            assert_eq!(
                there(&format!("try {{ {last} }} catch (B) {{ c(); }}")),
                gone,
                "{hint}"
            );
            assert_eq!(
                there(&format!("if ($a) {{ {last} }} else {{ c(); }}")),
                gone,
                "{hint}"
            );
            assert!(!there(&last), "{hint}");
            for comment in ["// c\n", "# }\n", "/* c(); */", "/** c */ // d\n"] {
                assert!(!there(&format!("{last} {comment}")), "{hint} {comment}");
                let block = format!("if ($a) {{ {last} {comment} }} {comment}");
                assert!(!there(&block), "{hint} {comment}");
            }
            assert!(
                !there(&format!("try {{ c(); }} catch (B) {{ {last} }}")),
                "{hint}"
            );
        }
        let src = "function f(): \\Generator { try { return null; } finally { yield 1; } }";
        assert!(made(src, Return).is_empty());
        assert!(
            made(
                "function f() { if ($a) { return null; } else { c(); } }",
                Return
            )
            .is_empty()
        );
    }

    #[test]
    fn every_kind_of_function_gives_back_something_else() {
        for src in [
            "class A { function b(): int { return $a; } }",
            "$x = function (): int { return $a; };",
            "$x = fn (): int => $a;",
            "class A { public int $b { get { return $a; } } }",
            "class A { public int $b { get => $a; } }",
            // The value goes into the property.
            "class A { public int $b { set => $a; } }",
        ] {
            let change = format!("1:{} $a -> 0", src.find("$a").unwrap() + 1);
            assert_eq!(made(src, Return), [change], "{src}");
        }
        assert_eq!(made("return $a;", Return), ["1:8 $a -> null"]);
    }

    #[test]
    fn this_and_a_new_object_become_null_where_that_is_allowed() {
        assert_eq!(
            made("class A { function b() { return $this; } }", Return),
            ["1:33 $this -> null"]
        );
        let src = "function f(): ?A { return new A(); }";
        assert_eq!(made(src, Return), ["1:27 new A() -> null"]);
        assert!(made("function f(): A { return new A(); }", Return).is_empty());
    }

    #[test]
    fn what_a_call_does_stays() {
        let mutant = one(
            "function f(): int { return (a(/* b */ 1)); }",
            "1:29 a(/* b */ 1) -> 0",
        );
        assert_eq!(mutant.code(), "[a( 1), 0][1]");
        let mutant = one("function f() { return new A; }", "1:23 new A -> null");
        assert_eq!(mutant.code(), "[new A, null][1]");
        let mutant = one("function f(): bool { return !a(); }", "1:29 !a() -> false");
        assert_eq!(mutant.code(), "[!a(), false][1]");
        let mutant = one("function f() { return $a = 1; }", "1:23 $a = 1 -> null");
        assert_eq!(mutant.code(), "[$a = 1, null][1]");
        // Nothing would be left of the change.
        let mutant = one("$f = fn () => throw $a;", "1:15 throw $a -> null");
        assert_eq!(mutant.code(), "null");
        let mutant = one("function f() { return $a; }", "1:23 $a -> null");
        assert_eq!(mutant.code(), "null");
    }

    #[test]
    fn the_type_of_a_generator_says_nothing_about_its_return() {
        let src = "function f(): \\Generator { return $a; yield; }";
        assert_eq!(
            made(src, Return),
            ["1:28 return $a; -> ;", "1:35 $a -> null"]
        );
    }

    /// Without its only `yield` it would be no generator, and a switch leaves it one.
    #[test]
    fn a_generator_in_one_expression_gives_nothing() {
        for (src, expected) in [
            ("$f = fn () => yield $a;", "1:15 yield $a -> yield from []"),
            (
                "function f() { return [yield $a, yield $b]; }",
                "1:23 [yield $a, yield $b] -> yield from []",
            ),
            (
                "function f() { yield $a; return yield $b; }",
                "1:33 yield $b -> null",
            ),
            (
                "function f() { return g(yield 7); }",
                "1:23 g(yield 7) -> yield from []",
            ),
        ] {
            let mutant = one(src, expected);
            let (_, instead) = expected.split_once(" -> ").unwrap();
            assert_eq!(mutant.code(), instead, "{src}");
        }
        // PHP does not compile a `yield from` here.
        let src = "function &f() { return yield $a; }";
        assert_eq!(made(src, Return), ["1:24 yield $a -> null"]);
    }

    #[test]
    fn a_return_before_other_code_goes_away() {
        assert_eq!(
            made("function f() { if ($a) { return; } b(); return; }", Return),
            ["1:26 return; -> ;"]
        );
        let src = "function f(): B { if ($a) { return $c; } return $d; }";
        assert_eq!(made(src, Return), ["1:29 return $c; -> ;"]);
        // What follows is not in the same function.
        assert!(made("$x = function () { return; }; b();", Return).is_empty());
        let statement = Span { start: 34, end: 44 };
        assert_eq!(
            one(src, "1:29 return $c; -> ;").place,
            Place::Statement { statement }
        );
        // The closing tag is no part of it.
        let src = "function f() { if ($a) { return ?>b<?php } c(); }";
        assert_eq!(made(src, Return), ["1:26 return -> ;"]);
    }

    /// The `return` statements that go away, by the number of the one it is.
    fn go_away(body: &str) -> Vec<usize> {
        let src = format!("function f() {{ {body} }}");
        let starts: Vec<usize> = src.match_indices("return").map(|(at, _)| at + 1).collect();
        (made(&src, Return).iter())
            .filter(|m| m.ends_with(" -> ;"))
            .map(|m| m[2..m.find(' ').unwrap()].parse().unwrap())
            .map(|column: usize| starts.iter().position(|at| *at == column).unwrap())
            .collect()
    }

    #[test]
    fn a_return_in_a_loop_goes_away() {
        for body in [
            "foreach ($a as $b) { $b->c(); if ($b->d()) { return; } }",
            "foreach ($a as $b): return $b; endforeach;",
            "while ($a) return;",
            "for (;;) { return; }",
            "do { if ($a) return; } while ($b);",
            "while ($a) { switch ($b) { case 1: return; } }",
            "while ($a) { if ($b) { return; } continue; }",
        ] {
            assert_eq!(go_away(body), [0], "{body}");
        }
    }

    #[test]
    fn a_return_that_nothing_can_run_after_stays() {
        for body in [
            "if ($a) { return; } else { b(); }",
            "if ($a): return; elseif ($b): c(); else: d(); endif;",
            "if ($a) { return; } return;",
            "if ($a) { return; } return null;",
            "if ($a) { return; } ; ",
            "if ($a) { return; } { }",
            "try { return; } catch (B) { c(); }",
            "try { return; } finally { c(); }",
            "while ($a) { b(function () { return; }); }",
            "switch ($a) { case 1: if ($b) { return; } break; case 2: c(); }",
            "switch ($a) { case 1: b(); break; default: return; }",
            "while ($a) { if ($b) { return; } break; }",
            "while ($a) { switch ($b) { case 1: if ($c) { return; } break 2; } d(); }",
        ] {
            assert!(go_away(body).is_empty(), "{body}");
        }
    }

    #[test]
    fn a_return_goes_away_where_something_can_run_after_it() {
        for (body, gone) in [
            ("if ($a) { return; } else { b(); } c();", vec![0]),
            ("try { return; } finally { b(); } c();", vec![0]),
            // Without it, what the `try` was at goes on.
            ("try { a(); } finally { return; }", vec![0]),
            ("switch ($a) { case 1: return; case 2: b(); }", vec![0]),
            (
                "switch ($a) { case 1: return; case 2: case 3: b(); }",
                vec![0],
            ),
            (
                "switch ($a) { case 1: if ($b) return; break; } c();",
                vec![0],
            ),
            ("while ($a) { if ($b) { return; } break; } c();", vec![0]),
            ("{ return; } b();", vec![0]),
            ("if ($a) { return; } function b() {}", vec![0]),
            ("if ($a) { return 1; } return 2;", vec![0]),
        ] {
            assert_eq!(go_away(body), gone, "{body}");
        }
    }

    #[test]
    fn a_reference_that_is_given_back_stays_one() {
        let src = "function &f() { return $a[1 + 2]; }";
        let mutant = one(src, "1:24 $a[1 + 2] -> null");
        let statement = Span { start: 22, end: 39 };
        assert_eq!(mutant.place, Place::Statement { statement });
        let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
        let whole = |m: &&Mutant| m.span == mutant.span;
        assert_eq!(found.mutants.iter().filter(whole).count(), 1);
        // PHP does not compile this without something behind the list.
        let mutant = one("function &f(): array { return a(); }", "1:31 a() -> []");
        assert_eq!(mutant.code(), "[a(), []][1] ?? []");
    }

    #[test]
    fn what_a_reference_is_taken_from_stays_as_it_is() {
        for src in [
            "function &f($l) { yield array_values($l)[0]; yield 1 => array_values($l)[0]; }",
            "[&$a] = array_values($l)[0]; $a = [&array_values($l)[0]];",
        ] {
            assert!(made(src, Mutator::Unwrap).is_empty(), "{src}");
        }
        let src = "function f($l) { yield array_values($l)[0]; }";
        assert_eq!(made(src, Mutator::Unwrap).len(), 1);
    }

    /// It has no statement that a switch could choose between.
    #[test]
    fn a_reference_without_a_return_is_left_out() {
        for (src, text) in [
            ("$x = fn &(array &$q) => $q;", "$q"),
            ("class A { public $b { &get => $this->c; } }", "$this->c"),
        ] {
            assert!(made(src, Return).is_empty(), "{src}");
            let left_out = (1, text.to_string(), Return, REFERENCE);
            assert_eq!(skipped(src), [left_out], "{src}");
        }
        assert!(skipped("$x = fn &() => null;").is_empty());
    }

    #[test]
    fn a_number_that_is_given_back_is_negated() {
        let src = "function f() { return 5; }";
        assert_eq!(made(src, Sign), ["1:23 5 -> -5"]);
        assert_eq!(made("$x = fn () => 1.5;", Sign), ["1:15 1.5 -> -1.5"]);
        assert_eq!(made("function f() { return -5; }", Sign).len(), 1);
        assert!(made("function f() { return 0; }", Sign).is_empty());
    }

    #[test]
    fn an_array_that_is_given_back_keeps_its_first_item() {
        let src = "function f(): array { return $a; }";
        assert_eq!(
            made(src, Collection),
            ["1:30 $a -> \\array_slice($a, 0, 1, true)"]
        );
        assert!(made("function f(): ?array { return $a; }", Collection).is_empty());
    }
}
