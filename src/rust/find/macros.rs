//! Macros. For the parser what is in one is only tokens, so just the ones that are known here are
//! read. The text that says how the rest is printed never changes.

use super::loggers::is_log_macro;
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

/// Macros of Rust itself with nothing in them that runs.
const NOTHING_RUNS: [&str; 10] = [
    "cfg",
    "compile_error",
    "concat",
    "env",
    "include",
    "include_bytes",
    "include_str",
    "module_path",
    "option_env",
    "stringify",
];

/// Macros that show the code of their only argument when they fail.
pub(in crate::rust) fn shows_its_code(name: &str) -> bool {
    matches!(name, "assert" | "debug_assert" | "ensure")
}

/// What stands between the brackets of a `matches!`.
pub(in crate::rust) struct Matches {
    pub value: Expr,
    pub pattern: Pat,
    pub guard: Option<Expr>,
}

impl syn::parse::Parse for Matches {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let value = input.parse()?;
        input.parse::<Token![,]>()?;
        let pattern = Pat::parse_multi_with_leading_vert(input)?;
        let guard = if input.peek(Token![if]) {
            input.parse::<Token![if]>()?;
            Some(input.parse()?)
        } else {
            None
        };
        input.parse::<Option<Token![,]>>()?;
        Ok(Matches {
            value,
            pattern,
            guard,
        })
    }
}

/// `a; b`, as in a `vec!`.
pub(in crate::rust) fn repeated(mac: &Macro) -> Option<[Expr; 2]> {
    let parts = mac.parse_body_with(|input: ParseStream<'_>| {
        let value: Expr = input.parse()?;
        input.parse::<Token![;]>()?;
        Ok([value, input.parse()?])
    });
    parts.ok()
}

/// One `static` of a `thread_local!`.
pub(in crate::rust) struct ThreadLocal {
    attributes: Vec<Attribute>,
    ty: Type,
    /// It is worked out when a thread first asks for it, unless it is a `const {}`.
    pub value: Expr,
}

/// `None` when this is another macro.
pub(in crate::rust) fn thread_locals(mac: &Macro) -> Option<Vec<ThreadLocal>> {
    if name_of(&mac.path) != "thread_local" {
        return None;
    }
    let all = mac.parse_body_with(|input: ParseStream<'_>| {
        let mut all = Vec::new();
        while !input.is_empty() {
            let attributes = input.call(Attribute::parse_outer)?;
            input.parse::<Visibility>()?;
            input.parse::<Token![static]>()?;
            input.parse::<Ident>()?;
            input.parse::<Token![:]>()?;
            let ty = input.parse()?;
            input.parse::<Token![=]>()?;
            all.push(ThreadLocal {
                attributes,
                ty,
                value: input.parse()?,
            });
            if !input.is_empty() {
                input.parse::<Token![;]>()?;
            }
        }
        Ok(all)
    });
    all.ok()
}

impl Finder<'_> {
    pub(super) fn read_macro(&mut self, mac: &Macro) {
        let name = name_of(&mac.path);
        let name = name.as_str();
        if mac.tokens.is_empty() {
            return;
        }
        let was_read = match (name, values_before_format(name)) {
            ("vec", _) => self.items(mac),
            ("matches", _) => self.matches(mac),
            ("thread_local", _) => self.thread_locals(mac),
            (_, Some(format)) => self.values(mac, Some(format)),
            _ => {
                // In a constant nothing could change either, whatever is in it.
                let is_constant = self.blocked == Some(CONSTANT);
                if !is_log_macro(name) && !is_constant && !NOTHING_RUNS.contains(&name) {
                    self.skip(Mutator::Call, span_of(mac), UNKNOWN_MACRO);
                }
                return;
            }
        };
        if !was_read {
            self.skip(Mutator::Call, span_of(mac), UNREAD_MACRO);
        }
    }

    /// Of a `vec!`: `a, b` or `a; b`. All of these say whether they could read the macro.
    fn items(&mut self, mac: &Macro) -> bool {
        let Some(repeat) = repeated(mac) else {
            return self.values(mac, None);
        };
        // Here the length is a value like any other.
        repeat.iter().for_each(|value| self.visit_expr(value));
        true
    }

    fn matches(&mut self, mac: &Macro) -> bool {
        let Ok(parts) = mac.parse_body::<Matches>() else {
            return false;
        };
        self.apart(MATCHED, |this| this.visit_expr(&parts.value));
        self.pattern(
            &parts.pattern,
            &patterns::Around {
                value: &parts.value,
                arms: &[],
                cannot: None,
            },
        );
        self.visit_pat(&parts.pattern);
        if let Some(guard) = &parts.guard {
            self.guard(guard);
        }
        true
    }

    fn thread_locals(&mut self, mac: &Macro) -> bool {
        let Some(all) = thread_locals(mac) else {
            return false;
        };
        for one in all.iter().filter(|one| !is_test(&one.attributes)) {
            self.visit_type(&one.ty);
            self.visit_expr(&one.value);
        }
        true
    }

    /// `format` is the place of the text that says how to print.
    fn values(&mut self, mac: &Macro, format: Option<usize>) -> bool {
        let Ok(values) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        else {
            return false;
        };
        let is_test = shows_its_code(&name_of(&mac.path));
        for (index, value) in values.iter().enumerate() {
            // These macros look at what they get, also where `write!` writes to. Only a test is a
            // value.
            self.is_place = format.is_some() && !(is_test && index == 0);
            match value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(_), ..
                }) if format == Some(index) => self.is_place = false,
                // `a = 1` gives a value a name.
                Expr::Assign(named) if format.is_some_and(|format| index > format) => {
                    self.visit_expr(&named.right);
                }
                _ => self.visit_expr(value),
            }
        }
        true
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
    fn what_is_not_read_in_a_macro_is_noted_once() {
        let noted = |src: &str, reason| (1, src.to_string(), Mutator::Call, reason);
        for src in [
            "dbg!(a + b)",
            "json!({ \"a\": 1 + 2, \"b\": 3 })",
            "tokio::select! { a = b => c }",
            "own::vec_of![1]",
            "todo!(\"a\")",
        ] {
            assert_eq!(skipped(&format!("x = {src};")), [noted(src, UNKNOWN_MACRO)]);
            assert_eq!(skipped(&format!("{src};")), [noted(src, UNKNOWN_MACRO)]);
        }
        for src in ["log::append!(b)", "tracing::a!(b)"] {
            assert_eq!(skipped(&format!("{src};")), [noted(src, UNKNOWN_MACRO)]);
        }
        for src in [
            "vec![a => b]",
            "assert!(a b)",
            "println!(\"\" a)",
            "matches!(a)",
        ] {
            assert_eq!(skipped(&format!("x = {src};")), [noted(src, UNREAD_MACRO)]);
        }
        assert_eq!(skipped_in("thread_local! { a }").len(), 1);
        assert_eq!(skipped_in("impl A { a! { 1 } }").len(), 1);
        assert_eq!(skipped("println!(\"{}\", dbg!(a));").len(), 1);
    }

    #[test]
    fn nothing_is_noted_where_no_change_is_missed() {
        for src in [
            "a!();",
            "println!();",
            "info!(\"{}\", a + 1);",
            "log::warn!(a);",
            "tracing::span_enabled!(b);",
            "let _a = debug_span!(\"a\", b = 1);",
            "x = concat!(\"a\", \"b\");",
            "x = include_str!(\"a\");",
            "#[cfg(test)] a!(b);",
            "x = a(#[cfg(test)] a!(b));",
        ] {
            assert!(skipped(src).is_empty(), "{src}");
        }
        for file in [
            "macro_rules! a { (b) => { 1 + 2 } }",
            "const A: u8 = b!(1);",
            "static A: B = c!(1);",
            "fn f(a: b!(1)) {}",
            "#[test] fn f() { a!(1) }",
        ] {
            assert!(skipped_in(file).is_empty(), "{file}");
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
        let reasons: Vec<_> = skipped(src).iter().map(|s| s.3).collect();
        assert_eq!(reasons, [MATCHED, MATCHED, PATTERN, PATTERN]);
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
