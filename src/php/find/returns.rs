//! What a function gives back: `return`, and what `sign` and `collection` do with that.

use super::conditions::number_of;
use super::walk::Spot;
use super::*;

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

/// A function that the walk is in.
pub(super) struct Running<'t> {
    pub returns: Returns<'t>,
    pub by_reference: bool,
    /// Whether it gives back a generator, whose type says nothing about its `return`.
    pub yields: bool,
    /// Where its last statement so far starts.
    pub last: usize,
    given: Vec<(Option<&'t Expression<'t>>, Option<Span>)>,
}

impl<'t> Running<'t> {
    pub(super) fn new(returns: Returns<'t>, by_reference: bool) -> Self {
        Running {
            returns,
            by_reference,
            yields: false,
            last: 0,
            given: Vec::new(),
        }
    }
}

impl<'t> Finder<'t> {
    /// Keeps a `return` for the end of its function. An arrow function gives back a value without
    /// a statement.
    pub(super) fn returns(&mut self, value: Option<&'t Expression<'t>>, statement: Option<Span>) {
        if let Some(running) = self.running.last_mut() {
            running.given.push((value, statement));
        } else if let Some(value) = value {
            // A file gives back a value to whoever includes it.
            self.instead_of(value, "null", Place::Expression);
        }
    }

    /// Makes the changes of every `return` of a function, now that all of it is known.
    pub(super) fn at_its_end(&mut self, running: Running<'t>) {
        let returns = if running.yields {
            Returns(None)
        } else {
            running.returns
        };
        for (value, statement) in running.given {
            // Nothing can stand around a value that has to stay a reference.
            let place = match statement {
                Some(statement) if running.by_reference => Place::Statement { statement },
                _ => Place::Expression,
            };
            if let (Some(value), Some(instead)) = (value, returns.instead()) {
                self.instead_of(value, instead, place);
            }
            // Without it the function goes on, and at its end that would be the same as `null`.
            if let Some(statement) = statement
                && statement.start < running.last
            {
                let place = Place::Statement { statement };
                self.emit_at(Mutator::Return, statement, ";".to_string(), place);
            }
        }
    }

    fn instead_of(&mut self, value: &Expression<'_>, instead: &str, place: Place) {
        let value = value.unparenthesized();
        let range = span_of(value);
        if self.text(range).eq_ignore_ascii_case(instead) {
            return;
        }
        // What a call does besides giving back a value stays, as with Infection. So does what a
        // new object does.
        let acts = matches!(value, Expression::Call(_) | Expression::Instantiation(_));
        let written = acts.then(|| format!("[{}, {instead}][1]", self.splice(range, &[])));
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
            "function f(): string { return ''; }",
            "function f(): array { return []; }",
        ] {
            assert!(made(src, Return).is_empty(), "{src}");
        }
        // `boolean` makes the only one that there is.
        assert!(made("function f(): bool { return true; }", Return).is_empty());
    }

    #[test]
    fn every_kind_of_function_gives_back_something_else() {
        for src in [
            "class A { function b(): int { return $a; } }",
            "$x = function (): int { return $a; };",
            "$x = fn (): int => $a;",
            "class A { public int $b { get { return $a; } } }",
            "class A { public int $b { get => $a; } }",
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

    #[test]
    fn a_reference_that_is_given_back_stays_one() {
        let src = "function &f() { return $a[1 + 2]; }";
        let mutant = one(src, "1:24 $a[1 + 2] -> null");
        let statement = Span { start: 22, end: 39 };
        assert_eq!(mutant.place, Place::Statement { statement });
        let found = found_in(&format!("<?php\n{src}"), &FindOptions::default());
        let whole = |m: &&Mutant| m.span == mutant.span;
        assert_eq!(found.mutants.iter().filter(whole).count(), 1);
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
