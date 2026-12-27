//! Calls and statements: `call`, `unwrap`, a plain assignment that is left out, and the methods
//! that `logic` swaps.

use super::conditions::OPPOSITES;
use super::*;

/// Calls on a logger are never left out and nothing in them changes.
const LOGGERS: [&str; 2] = ["log", "tracing"];

/// Macros that do something, as a call does.
const ACTS: [&str; 5] = ["bail", "ensure", "panic", "write", "writeln"];

/// A method, how many arguments it has, and the one that takes its place.
const SWAPS: [(Mutator, usize, [&str; 2]); 10] = [
    (Mutator::Logic, 1, ["any", "all"]),
    (Mutator::Logic, 0, ["min", "max"]),
    (Mutator::Logic, 1, ["min", "max"]),
    (Mutator::Logic, 1, ["min_by_key", "max_by_key"]),
    (Mutator::Logic, 0, OPPOSITES[0]),
    (Mutator::Logic, 0, OPPOSITES[1]),
    (Mutator::Unwrap, 1, ["find", "rfind"]),
    (Mutator::Unwrap, 1, ["starts_with", "ends_with"]),
    (Mutator::Unwrap, 0, ["first", "last"]),
    (Mutator::Unwrap, 0, ["trim_start", "trim_end"]),
];

fn other_name(name: &str, arguments: usize) -> Option<(Mutator, &'static str)> {
    SWAPS.iter().find_map(|(kind, count, [one, other])| {
        let to = if name == *one {
            other
        } else if name == *other {
            one
        } else {
            return None;
        };
        (*count == arguments).then_some((*kind, *to))
    })
}

/// Methods that give a part of what they are on, so that this can be the whole of it.
fn trims(name: &str, arguments: usize) -> bool {
    match name {
        "trim" | "trim_start" | "trim_end" | "trim_ascii" | "trim_ascii_start"
        | "trim_ascii_end" => arguments == 0,
        "trim_matches" | "trim_start_matches" | "trim_end_matches" => arguments == 1,
        _ => false,
    }
}

/// Methods that give a changed copy.
fn changes_a_copy(name: &str, arguments: usize) -> bool {
    match name {
        "to_lowercase" | "to_uppercase" | "to_ascii_lowercase" | "to_ascii_uppercase" => {
            arguments == 0
        }
        // `Option::replace` has one, and gives something else.
        "replace" => arguments == 2,
        _ => false,
    }
}

/// Methods that can give a part of what they are on, or a reference to an item of it.
fn gives_a_part(name: &str) -> bool {
    matches!(
        name,
        "first" | "last" | "find" | "rfind" | "min" | "max" | "min_by_key" | "max_by_key"
    )
}

/// Whether what this gives, or what it is a part of, can be gone at the end of the switch around
/// it. Only what has a name, or is written out as a text, stays.
fn is_temporary(mut it: &Expr) -> bool {
    loop {
        it = match without_brackets(it) {
            Expr::Path(_) | Expr::Lit(_) => return false,
            Expr::Field(node) => &node.base,
            Expr::Index(node) => &node.expr,
            Expr::Reference(node) => &node.expr,
            Expr::Unary(node) if matches!(node.op, UnOp::Deref(_)) => &node.expr,
            _ => return true,
        };
    }
}

/// `log::a()`, and everything behind it in `tracing::a().b(1)?.c`.
pub(super) fn is_on_a_logger(mut it: &Expr) -> bool {
    loop {
        it = match without_brackets(it) {
            Expr::MethodCall(node) => &node.receiver,
            Expr::Field(node) => &node.base,
            Expr::Await(node) => &node.base,
            Expr::Try(node) => &node.expr,
            Expr::Index(node) => &node.expr,
            Expr::Call(node) => match without_brackets(&node.func) {
                Expr::Path(path) => return is_of_a_logger(&path.path),
                other => other,
            },
            _ => return false,
        };
    }
}

/// `log::a` and `tracing::b::c`.
pub(super) fn is_of_a_logger(path: &Path) -> bool {
    let names = &path.segments;
    names.len() > 1 && LOGGERS.iter().any(|name| names[0].ident == name)
}

/// Whether all that this does is a call: also with `?` or `.await` behind it.
fn is_only_a_call(mut it: &Expr) -> bool {
    loop {
        it = match it {
            Expr::Paren(node) => &node.expr,
            Expr::Try(node) => &node.expr,
            Expr::Await(node) => &node.base,
            Expr::Call(_) | Expr::MethodCall(_) => return !is_on_a_logger(it),
            Expr::Macro(node) => return acts(&node.mac),
            _ => return false,
        };
    }
}

fn acts(mac: &Macro) -> bool {
    ACTS.contains(&name_of(&mac.path).as_str())
}

/// `std::cmp::min` and `cmp::max`, or one of them by its own name.
fn least_or_most(node: &ExprCall) -> Option<&'static str> {
    let Expr::Path(path) = without_brackets(&node.func) else {
        return None;
    };
    let names = &path.path.segments;
    let of_cmp = names.len() == 1 || names.iter().rev().nth(1).is_some_and(|n| n.ident == "cmp");
    if !of_cmp || node.args.len() != 2 {
        return None;
    }
    match name_of(&path.path).as_str() {
        "min" => Some("max"),
        "max" => Some("min"),
        _ => None,
    }
}

impl Finder<'_> {
    /// A statement that is a call or an assignment and nothing else goes away.
    pub(super) fn statement(&mut self, it: &Stmt) {
        let kind = match it {
            Stmt::Expr(value, Some(_)) if is_only_a_call(value) => Mutator::Call,
            Stmt::Expr(Expr::Assign(_), Some(_)) => Mutator::Assignment,
            // `let _ = f();` is a call too.
            Stmt::Local(node)
                if matches!(node.pat, Pat::Wild(_))
                    && !is_test(&node.attrs)
                    && (node.init.as_ref()).is_some_and(|init| {
                        init.diverge.is_none() && is_only_a_call(&init.expr)
                    }) =>
            {
                Mutator::Call
            }
            Stmt::Macro(node)
                if node.semi_token.is_some() && acts(&node.mac) && !is_test(&node.attrs) =>
            {
                Mutator::Call
            }
            _ => return,
        };
        let statement = span_of(it);
        if !self.too_long(kind, statement) {
            let place = Place::Statement { statement };
            self.emit_at(kind, statement, ";".to_string(), place);
        }
    }

    /// The last value of a block that can only give `()`.
    pub(super) fn unit_block(&mut self, block: &Block) {
        if !self
            .unit_blocks
            .insert(place_of(block.brace_token.span.open()).start)
        {
            return;
        }
        match block.stmts.last() {
            Some(Stmt::Expr(value, None)) => self.unit_value(value),
            Some(Stmt::Macro(node))
                if node.semi_token.is_none() && acts(&node.mac) && !is_test(&node.attrs) =>
            {
                self.nothing_instead(Mutator::Call, span_of(node));
            }
            _ => {}
        }
    }

    /// A value that can only be `()`: the calls and assignments that make it are left out.
    pub(super) fn unit_value(&mut self, it: &Expr) {
        if is_test(attributes_of(it)) {
            return;
        }
        match it {
            Expr::Paren(node) => self.unit_value(&node.expr),
            Expr::Block(node) => self.unit_block(&node.block),
            Expr::Unsafe(node) => self.unit_block(&node.block),
            Expr::If(node) => {
                self.unit_block(&node.then_branch);
                if let Some((_, other)) = &node.else_branch {
                    self.unit_value(other);
                }
            }
            Expr::Match(node) => {
                for arm in node.arms.iter().filter(|arm| !is_test(&arm.attrs)) {
                    self.unit_value(&arm.body);
                }
            }
            Expr::Assign(_) => self.nothing_instead(Mutator::Assignment, span_of(it)),
            _ if is_only_a_call(it) => self.nothing_instead(Mutator::Call, span_of(it)),
            _ => {}
        }
    }

    fn nothing_instead(&mut self, kind: Mutator, range: Span) {
        if !self.too_long(kind, range) {
            self.emit(kind, range, "()".to_string());
        }
    }

    pub(super) fn call(&mut self, it: &Expr, node: &ExprCall) {
        if let Some(other) = least_or_most(node)
            && !self.too_long(Mutator::Logic, place_of(node.paren_token.span.open()))
        {
            // The other one does not have to be imported.
            let name = (span_of(&*node.func), format!("::std::cmp::{other}"));
            let range = span_of(it);
            let text = self.splice(range, &[name]);
            self.emit(Mutator::Logic, range, text);
        }
        self.operators += 1;
        visit::visit_expr_call(self, node);
        self.operators -= 1;
    }

    /// `chain` is the whole chain that this call is in, when it is not the last link.
    pub(super) fn method_call(
        &mut self,
        it: &Expr,
        node: &ExprMethodCall,
        role: Role,
        chain: Option<Span>,
    ) {
        let whole = if self.is_long() {
            chain
        } else {
            chain.or_else(|| Some(span_of(it)))
        };
        self.method(it, node, role, chain);
        self.operators += 1;
        self.link(whole, &node.receiver);
        if let Some(types) = &node.turbofish {
            self.visit_angle_bracketed_generic_arguments(types);
        }
        for argument in &node.args {
            self.visit_expr(argument);
        }
        self.operators -= 1;
    }

    fn method(&mut self, it: &Expr, node: &ExprMethodCall, role: Role, chain: Option<Span>) {
        let (name, count) = (node.method.to_string(), node.args.len());
        let name = name.as_str();
        let at = place_of(node.method.span());
        let swap = other_name(name, count);
        let is_trim = trims(name, count);
        // Behind a `!` this is what `logic` does with the `!` itself.
        let is_empty = name == "is_empty" && count == 0 && role != Role::Negated;
        if let Some((kind, _)) = swap
            && self.too_long(kind, at)
        {
            return;
        }
        let on_what = is_trim || changes_a_copy(name, count);
        if on_what && self.too_long(Mutator::Unwrap, at)
            || is_empty && self.too_long(Mutator::Logic, at)
        {
            return;
        }
        // It can give a part of something that is gone at the end of the switch. That has to stay
        // for the rest of the chain.
        let is_part = is_trim || gives_a_part(name);
        let around = chain.filter(|_| is_part && is_temporary(&node.receiver));

        let mut changes = Vec::new();
        if on_what {
            let receiver = self.bare(&node.receiver);
            let text = if is_trim {
                format!("&({receiver})[..]")
            } else {
                format!("({receiver}).to_owned()")
            };
            changes.push((Mutator::Unwrap, text));
        }
        if let Some((kind, other)) = swap {
            let text = self.splice(span_of(it), &[(at, other.to_string())]);
            changes.push((kind, text));
        }
        if is_empty {
            changes.push((Mutator::Logic, format!("!{}", self.bare(it))));
        }
        for (kind, text) in changes {
            match around {
                Some(around) => {
                    let text = self.splice(around, &[(span_of(it), format!("({text})"))]);
                    self.emit(kind, around, text);
                }
                None => self.emit(kind, span_of(it), text),
            }
        }
        if count == 1 {
            self.argument(name, &node.args[0], at);
        }
    }

    /// What lets everything through, or nothing.
    fn argument(&mut self, name: &str, argument: &Expr, at: Span) {
        let (it, text) = match (name, without_brackets(argument)) {
            ("filter" | "take_while", Expr::Closure(closure)) => (&*closure.body, "true"),
            ("skip_while", Expr::Closure(closure)) => (&*closure.body, "false"),
            ("skip", _) => (argument, "0"),
            ("take", _) => (argument, "usize::MAX"),
            _ => return,
        };
        if !self.too_long(Mutator::Unwrap, at) {
            let range = span_of(without_brackets(it));
            self.emit(Mutator::Unwrap, range, text.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Assignment, Call, Logic, Unwrap};

    #[test]
    fn a_call_whose_result_is_unused_is_left_out() {
        for src in [
            "a();",
            "a.b(1);",
            "a()?;",
            "a.b().await;",
            "a.b().await?;",
            "let _ = a();",
            "write!(a, \"b\")?;",
            "bail!(\"a\");",
        ] {
            let change = format!("1:1 {src} -> ;");
            assert_eq!(made(src, Call), [change.as_str()]);
            let statement = Span {
                start: START,
                end: START + src.len(),
            };
            assert_eq!(one(src, &change).place, Place::Statement { statement });
        }
        for src in [
            "let a = b();",
            "a;",
            "a?;",
            "println!(\"a\");",
            "assert!(a);",
            "b! { a() }",
            "return a();",
        ] {
            assert!(made(src, Call).is_empty(), "{src}");
        }
    }

    #[test]
    fn a_call_that_gives_nothing_at_the_end_is_left_out() {
        for (src, expected) in [
            ("a()", vec!["1:1 a() -> ()"]),
            ("if a { b() } c = d", vec!["1:8 b() -> ()"]),
            ("while a { if b { c() } else { d()? } }", {
                vec!["1:18 c() -> ()", "1:31 d()? -> ()"]
            }),
            ("for a in b { { c() } }", vec!["1:16 c() -> ()"]),
            ("loop { unsafe { a() } }", vec!["1:17 a() -> ()"]),
            (
                "match a { b => c(), _ => { d() } } return;",
                vec!["1:16 c() -> ()", "1:28 d() -> ()"],
            ),
            ("let a = if b { c() } else { d() };", vec![]),
            ("let a = || b();", vec![]),
        ] {
            assert_eq!(made(src, Call), expected, "{src}");
        }
        assert_eq!(made("if a { b = 1 }", Assignment), ["1:8 b = 1 -> ()"]);
        assert!(made_in("fn f() -> u8 { a() }", Call).is_empty());
    }

    #[test]
    fn an_assignment_is_left_out() {
        assert_eq!(made("a.b = c;", Assignment), ["1:1 a.b = c; -> ;"]);
        assert!(made("let a = b;", Assignment).is_empty());
    }

    #[test]
    fn a_logger_is_left_alone() {
        for src in [
            "log::info!(\"{}\", a + 1);",
            "warn!(a = b < 1, \"c\");",
            "tracing::info!(a = !b);",
            "log::logger().flush();",
            "tracing::a(b + 1);",
            "log::a().b(x + 1)?;",
            "tracing::a(1).b(2 + 3).c;",
            "log::a(1)?.b[2].c(3).await;",
        ] {
            let file = format!("fn f() -> ! {{ {src} }}");
            assert_eq!(
                found_in(&file, &FindOptions::default()).mutants,
                [],
                "{src}"
            );
        }
    }

    #[test]
    fn a_method_becomes_the_other_one() {
        for (kind, count, [one, other]) in SWAPS {
            let arguments = if count == 0 { "" } else { "b" };
            for [from, to] in [[one, other], [other, one]] {
                let src = format!("x = a.{from}({arguments});");
                let expected = format!("1:5 a.{from}({arguments}) -> a.{to}({arguments})");
                assert!(made(&src, kind).contains(&expected), "{src}");
            }
        }
        assert!(made("x = a.any(); x = a.first(1); x = a.find(b, c);", Logic).is_empty());
        assert_eq!(
            made(
                "x = cmp::min(a, 1); y = max(a, b); z = c::max(a, b);",
                Logic
            ),
            [
                "1:5 cmp::min(a, 1) -> ::std::cmp::max(a, 1)",
                "1:25 max(a, b) -> ::std::cmp::min(a, b)"
            ]
        );
    }

    #[test]
    fn is_empty_is_turned_around_once() {
        assert_eq!(
            made("x = a.is_empty();", Logic),
            ["1:5 a.is_empty() -> !a.is_empty()"]
        );
        assert_eq!(
            made("x = !a.is_empty();", Logic),
            ["1:5 !a.is_empty() -> a.is_empty()"]
        );
        assert!(made("if a.is_empty() {}", Logic).is_empty());
    }

    #[test]
    fn a_text_function_becomes_the_text() {
        for (call, expected) in [
            ("a.trim()", "&(a)[..]"),
            ("a.b.trim_matches('c')", "&(a.b)[..]"),
            ("a.trim_end_matches(b)", "&(a)[..]"),
            ("a.to_lowercase()", "(a).to_owned()"),
            ("a.to_ascii_uppercase()", "(a).to_owned()"),
            ("a.replace(b, c)", "(a).to_owned()"),
        ] {
            assert_eq!(
                made(&format!("x = {call};"), Unwrap),
                [format!("1:5 {call} -> {expected}")]
            );
        }
        assert!(made("x = a.replace(b); x = a.trim(1);", Unwrap).is_empty());
    }

    #[test]
    fn a_part_of_something_that_goes_away_changes_with_the_chain_around_it() {
        assert_eq!(
            made("x = a.b().trim().c()?.d;", Unwrap),
            ["1:5 a.b().trim().c()?.d -> (&(a.b())[..]).c()?.d"]
        );
        assert_eq!(
            made("x = a().first().b();", Unwrap),
            ["1:5 a().first().b() -> (a().last()).b()"]
        );
        for on in [
            "a().b",
            "a()[0]",
            "(*a.b().unwrap())",
            "(&a())",
            "(a + b)",
            "a?",
            "a.await",
            "(a as B)",
            "(if a { b } else { c })",
            "(match a { b => c })",
            "{ a }",
            "a!(b)",
            "[a, b]",
            "S { a }.b.c",
        ] {
            let made = made(&format!("x = {on}.trim().c();"), Unwrap);
            let bare = on.strip_prefix('(').and_then(|on| on.strip_suffix(')'));
            let bare = bare.unwrap_or(on);
            let expected = format!("1:5 {on}.trim().c() -> (&({bare})[..]).c()");
            assert_eq!(made, [expected]);
        }
        // Each of these can give a reference to an item.
        for method in ["first()", "last()", "find(c)", "max()", "min_by_key(c)"] {
            let src = format!("x = a().b().{method}.d();");
            let all = [made(&src, Unwrap), made(&src, Logic)].concat();
            assert!(all[0].contains(".d() -> (a().b()."), "{all:?}");
        }
        // What a variable holds stays.
        for on in ["a.b", "a[0]", "(*a)", "(&a.b)", "\"a\""] {
            let made = made(&format!("x = {on}.trim().c();"), Unwrap);
            assert!(made[0].starts_with(&format!("1:5 {on}.trim() -> ")));
        }
        assert_eq!(
            made("x = a.trim().b();", Unwrap),
            ["1:5 a.trim() -> &(a)[..]"]
        );
        assert_eq!(made("x = c(a().trim());", Unwrap).len(), 1);
    }

    #[test]
    fn a_choice_lets_everything_through_or_nothing() {
        assert_eq!(
            made(
                "x = a.filter(|b| b.c()).skip_while(|b| d(b)).take_while(|_| { e });",
                Unwrap
            ),
            [
                "1:18 b.c() -> true",
                "1:40 d(b) -> false",
                "1:61 { e } -> true"
            ]
        );
        assert_eq!(
            made("x = a.skip(n + 1).take(b);", Unwrap),
            ["1:12 n + 1 -> 0", "1:24 b -> usize::MAX"]
        );
        assert!(made("x = a.filter(b); x = a.take();", Unwrap).is_empty());
    }
}
