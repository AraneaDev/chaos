//! Macros. For the parser what is in one is only tokens, so just the ones that are known here are
//! read. The text that says how the rest is printed never changes.

use super::*;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;

/// How many values come before the text that says how to print the rest.
fn values_before_format(name: &str) -> Option<usize> {
    Some(match name {
        "format" | "print" | "println" | "eprint" | "eprintln" | "panic" | "anyhow" | "bail" => 0,
        "assert" | "debug_assert" | "ensure" | "write" | "writeln" => 1,
        "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => 2,
        _ => return None,
    })
}

/// What stands between the brackets of a `matches!`, without the value.
struct Matches {
    pattern: Pat,
    guard: Option<Expr>,
}

impl syn::parse::Parse for Matches {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        input.parse::<Expr>()?;
        input.parse::<Token![,]>()?;
        let pattern = Pat::parse_multi_with_leading_vert(input)?;
        let guard = if input.peek(Token![if]) {
            input.parse::<Token![if]>()?;
            Some(input.parse()?)
        } else {
            None
        };
        input.parse::<Option<Token![,]>>()?;
        Ok(Matches { pattern, guard })
    }
}

impl Finder<'_> {
    pub(super) fn read_macro(&mut self, mac: &Macro) {
        let name = name_of(&mac.path);
        match name.as_str() {
            "vec" => {
                if let Ok(repeat) = mac.parse_body_with(|input: ParseStream<'_>| {
                    let value: Expr = input.parse()?;
                    input.parse::<Token![;]>()?;
                    Ok([value, input.parse()?])
                }) {
                    // Here the length is a value like any other.
                    repeat.iter().for_each(|value| self.visit_expr(value));
                } else {
                    self.values(mac, None);
                }
            }
            "matches" => {
                let Ok(parts) = mac.parse_body::<Matches>() else {
                    return;
                };
                self.visit_pat(&parts.pattern);
                if let Some(guard) = &parts.guard {
                    self.guard(guard);
                }
            }
            name => {
                if let Some(format) = values_before_format(name) {
                    self.values(mac, Some(format));
                }
            }
        }
    }

    /// `format` is the place of the text that says how to print.
    fn values(&mut self, mac: &Macro, format: Option<usize>) {
        let Ok(values) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        else {
            return;
        };
        for (index, value) in values.iter().enumerate() {
            match value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(_), ..
                }) if format == Some(index) => {}
                // `a = 1` gives a value a name.
                Expr::Assign(named) if format.is_some_and(|format| index > format) => {
                    self.visit_expr(&named.right);
                }
                _ => self.visit_expr(value),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Arithmetic, Boundary, Condition, Number};

    #[test]
    fn the_values_in_a_known_macro_change() {
        let first = [
            "assert!",
            "debug_assert!",
            "ensure!",
            "anyhow::ensure!",
            "assert_eq!",
        ];
        for name in first {
            let src = format!("x = {name}(a < b, c + d);");
            assert_eq!(made(&src, Boundary).len(), 4, "{src}");
            assert_eq!(made(&src, Arithmetic).len(), 4, "{src}");
        }
        for name in [
            "assert_ne!",
            "debug_assert_eq!",
            "debug_assert_ne!",
            "format!",
            "print!",
            "println!",
            "eprint!",
            "eprintln!",
            "write!",
            "writeln!",
            "panic!",
            "anyhow!",
            "bail!",
            "vec!",
        ] {
            for src in [
                format!("{name}(a + b);"),
                format!("x = {name}[a, c, \"d\", a + b,];"),
            ] {
                assert_eq!(made(&src, Arithmetic).len(), 4, "{src}");
            }
        }
        assert_eq!(made("vec![a + 1; b + 1];", Arithmetic).len(), 8);
    }

    #[test]
    fn other_macros_are_left_alone() {
        for src in [
            "dbg!(a + b);",
            "a! { b < c }",
            "x = json!({ \"a\": 1 + 2 });",
        ] {
            let found = found_in(&format!("fn f() -> ! {{ {src} }}"), &FindOptions::default());
            let inside = (found.mutants.iter()).filter(|m| m.place == Place::Expression);
            assert_eq!(inside.count(), 0, "{src}");
        }
    }

    #[test]
    fn the_format_never_changes() {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        for (src, count) in [
            ("println!(\"a\");", 0),
            ("println!(\"a {} {b}\", \"c\", b = \"d\");", 2),
            ("assert!(a, \"b {}\", \"c\");", 1),
            ("assert_eq!(\"a\", b, \"c\");", 1),
            ("write!(a, \"b\")?;", 0),
        ] {
            let made = made_with(src, &options, Mutator::String);
            assert_eq!(made.len(), count, "{made:?}");
        }
        assert!(made("println!(\"{}\", a = 1);", Mutator::Assignment).is_empty());
    }

    #[test]
    fn only_the_guard_of_a_matches_changes() {
        let src = "x = matches!(a + 1, Some(1 | 2) if b < 3);";
        assert!(made(src, Arithmetic).is_empty());
        assert_eq!(made(src, Condition).len(), 2);
        assert_eq!(made(src, Number), ["1:40 3 -> 4", "1:40 3 -> 2"]);
        assert_eq!(skipped(src).len(), 2);
        assert!(made("x = matches!(a, b);", Condition).is_empty());
    }

    #[test]
    fn one_change_is_made_once() {
        let file = "fn f() { assert!({ if x { a() } if x { a() } y }); }";
        let found = found_in(file, &FindOptions::default());
        let mut seen = HashSet::new();
        for m in &found.mutants {
            assert!(seen.insert((m.span, m.code().to_string())), "{m:?}");
        }
        let tests = made_in(file, Condition);
        assert_eq!(tests.len(), 6, "{tests:?}");
        assert_eq!(made_in(file, Mutator::Call).len(), 2);
        // Several kinds make this one, and the first is the one that counts.
        let found = found_in("fn f() { while true {} }", &FindOptions::default());
        let to_false = (found.mutants.iter()).filter(|m| m.replacement == "false");
        assert_eq!(to_false.count(), 1);
    }
}
