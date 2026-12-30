//! Calls and statements: `call`, `unwrap`, a plain assignment that is left out, and the methods
//! that `logic` swaps.

use super::conditions::OPPOSITES;
use super::*;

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

/// Whether this can give a part of something that is gone at the end of the switch around it, or a
/// reference to an item of it.
pub(in crate::rust) fn gives_a_part_of_a_temporary(name: &str, node: &ExprMethodCall) -> bool {
    match name {
        "first" | "last" | "find" | "rfind" | "min_by_key" | "max_by_key" => {}
        // One of the two, and mostly a number.
        "min" | "max" if node.args.len() == 1 => {
            return refers_to_a_temporary(&node.receiver) || refers_to_a_temporary(&node.args[0]);
        }
        "min" | "max" => {}
        _ if trims(name, node.args.len()) => {}
        _ => return false,
    }
    is_temporary(&node.receiver)
}

/// Whether this shows that it is a reference into something temporary.
fn refers_to_a_temporary(it: &Expr) -> bool {
    match without_brackets(it) {
        Expr::Reference(_) => is_temporary(it),
        Expr::MethodCall(node) => {
            let name = node.method.to_string();
            let name = name.as_str();
            gives_a_part_of_a_temporary(name, node)
                || LOOKS.contains(&name) && is_temporary(&node.receiver)
        }
        _ => false,
    }
}

/// Methods that give another look at what they are on.
const LOOKS: [&str; 6] = [
    "as_bytes",
    "as_mut",
    "as_mut_slice",
    "as_ref",
    "as_slice",
    "as_str",
];

/// Methods that give an iterator.
const ITERATORS: [&str; 15] = [
    "bytes",
    "char_indices",
    "chars",
    "chunks",
    "drain",
    "into_iter",
    "iter",
    "iter_mut",
    "keys",
    "lines",
    "rsplit",
    "split",
    "split_whitespace",
    "values",
    "values_mut",
];

/// Methods that give another iterator, and that nothing else has.
const ADAPTERS: [&str; 15] = [
    "by_ref",
    "chain",
    "cycle",
    "enumerate",
    "filter_map",
    "flat_map",
    "fuse",
    "map_while",
    "peekable",
    "rev",
    "scan",
    "skip",
    "skip_while",
    "step_by",
    "take_while",
];

/// The same, but an `Option` has these too.
const OF_BOTH: [&str; 7] = [
    "cloned", "copied", "filter", "flatten", "inspect", "map", "zip",
];

/// Methods that give an iterator with items of its own.
const OWN_ITEMS: [&str; 7] = [
    "bytes",
    "char_indices",
    "chars",
    "cloned",
    "copied",
    "drain",
    "into_iter",
];

fn is_adapter(name: &str, arguments: usize) -> bool {
    ADAPTERS.contains(&name) || name == "take" && arguments == 1
}

/// Whether what comes out can stay when what this gives goes away, as with an iterator.
fn looks_through(name: &str, arguments: usize) -> bool {
    trims(name, arguments)
        || is_adapter(name, arguments)
        || [&LOOKS[..], &ITERATORS, &OF_BOTH]
            .iter()
            .any(|all| all.contains(&name))
}

/// Whether this is an iterator with a closure in it. Two of those are never of the same type, so
/// they cannot be the two sides of a switch. `a.first().map(|b| c)` is none.
pub(in crate::rust) fn holds_a_closure(mut node: &ExprMethodCall) -> bool {
    let (mut has_closure, mut is_iterator) = (false, false);
    loop {
        let name = node.method.to_string();
        let name = name.as_str();
        let starts = ITERATORS.contains(&name);
        let is_adapter = is_adapter(name, node.args.len());
        if !starts && !is_adapter && !OF_BOTH.contains(&name) {
            return false;
        }
        has_closure |= (node.args.iter()).any(|it| matches!(it, Expr::Closure(_)));
        is_iterator |= starts || is_adapter;
        if starts || has_closure && is_iterator {
            return has_closure;
        }
        match without_brackets(&node.receiver) {
            Expr::MethodCall(on) => node = on,
            _ => return false,
        }
    }
}

/// Whether the methods in this say that it is an iterator.
fn is_iterator(mut it: &Expr) -> bool {
    while let Expr::MethodCall(node) = without_brackets(it) {
        let name = node.method.to_string();
        let name = name.as_str();
        if ITERATORS.contains(&name) || is_adapter(name, node.args.len()) {
            return true;
        }
        if !OF_BOTH.contains(&name) {
            return false;
        }
        it = &node.receiver;
    }
    false
}

/// Whether what this gives, or what it is a part of, can be gone at the end of the switch around
/// it. Only what has a name, or is written out as a text, stays.
fn is_temporary(mut it: &Expr) -> bool {
    loop {
        it = match without_brackets(it) {
            Expr::Path(_) | Expr::Lit(_) | Expr::Range(_) => return false,
            Expr::MethodCall(node) => {
                let name = node.method.to_string();
                let joins = matches!(name.as_str(), "chain" | "zip");
                if OWN_ITEMS.contains(&name.as_str()) {
                    return false;
                }
                if !looks_through(&name, node.args.len())
                    || joins && node.args.iter().any(is_temporary)
                {
                    return true;
                }
                &node.receiver
            }
            Expr::Field(node) => &node.base,
            Expr::Index(node) => &node.expr,
            Expr::Reference(node) => &node.expr,
            Expr::Unary(node) if matches!(node.op, UnOp::Deref(_)) => &node.expr,
            _ => return true,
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
    /// Whether all that this does is a call: also with `?` or `.await` behind it. One on a logger is
    /// never left out.
    fn is_only_a_call(&self, mut it: &Expr) -> bool {
        loop {
            it = match it {
                Expr::Paren(node) => &node.expr,
                Expr::Try(node) => &node.expr,
                Expr::Await(node) => &node.base,
                Expr::Call(_) | Expr::MethodCall(_) => return !self.loggers.has_made(it),
                Expr::Macro(node) => return acts(&node.mac),
                _ => return false,
            };
        }
    }

    /// A statement that is a call or an assignment and nothing else goes away.
    pub(super) fn statement(&mut self, it: &Stmt) {
        let kind = match it {
            Stmt::Expr(value, Some(_)) if self.is_only_a_call(value) => Mutator::Call,
            Stmt::Expr(Expr::Assign(_), Some(_)) => Mutator::Assignment,
            // `let _ = f();` is a call too.
            Stmt::Local(node)
                if matches!(node.pat, Pat::Wild(_))
                    && !is_test(&node.attrs)
                    && (node.init.as_ref()).is_some_and(|init| {
                        init.diverge.is_none() && self.is_only_a_call(&init.expr)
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
            _ if self.is_only_a_call(it) => self.nothing_instead(Mutator::Call, span_of(it)),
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
            let name = (span_of(&*node.func), format!("::core::cmp::{other}"));
            let range = span_of(it);
            let text = self.splice(range, &[name]);
            self.emit(Mutator::Logic, range, text);
        }
        self.operators += 1;
        // `(a.b)(c)` calls `b` where it is.
        self.is_place = true;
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
        let whole = if chain.is_some() || self.is_long() || holds_a_closure(node) {
            chain
        } else {
            Some(span_of(it))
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
        // By its name only: a method such as `values` can give a list, which does have a `first`.
        if name == "last" && swap.is_some() && is_iterator(&node.receiver) {
            return self.skip(Mutator::Unwrap, at, NO_FIRST);
        }
        let on_what = is_trim || changes_a_copy(name, count);
        if on_what && self.too_long(Mutator::Unwrap, at)
            || is_empty && self.too_long(Mutator::Logic, at)
        {
            return;
        }
        // It can give a part of something that is gone at the end of the switch. That has to stay
        // for the rest of the chain.
        let around = chain.filter(|_| gives_a_part_of_a_temporary(name, node));

        let mut changes = Vec::new();
        if on_what {
            let receiver = self.bare(&node.receiver);
            let text = if is_trim {
                format!("&({receiver})[..]")
            } else {
                format!("({receiver}).to_owned()")
            };
            changes.push((Mutator::Unwrap, text, None));
        }
        if let Some((kind, other)) = swap {
            let text = self.splice(span_of(it), &[(at, other.to_string())]);
            let turns = OPPOSITES.iter().flatten().any(|name| *name == other);
            changes.push((kind, text, turns.then_some(Answer::Not)));
        }
        if is_empty {
            let text = format!("!{}", self.bare(it));
            changes.push((Mutator::Logic, text, Some(Answer::Not)));
        }
        for (kind, text, answer) in changes {
            match around {
                Some(around) => {
                    let text = self.splice(around, &[(span_of(it), format!("({text})"))]);
                    self.emit(kind, around, text);
                }
                None => {
                    self.answer = answer;
                    self.emit(kind, span_of(it), text);
                    self.answer = None;
                }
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
            // As a test in its place becomes.
            self.answer = text.parse().ok().map(Answer::Always);
            self.emit(Mutator::Unwrap, range, text.to_string());
            self.answer = None;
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
            "tracing::dispatcher::a(b + 1);",
            "log::logger().b(x + 1)?;",
            "tracing::Span::current().b(2 + 3).c;",
            "log::set_logger(1)?.b[2].c(3).await;",
        ] {
            let file = format!("fn f() -> ! {{ {src} }}");
            assert_eq!(
                found_in(&file, &FindOptions::default()).mutants,
                [],
                "{src}"
            );
        }
    }

    /// Of the crates only what is in them, and nothing of a module with such a name.
    #[test]
    fn a_module_of_the_project_is_no_logger() {
        let count = |file: &str| made_in(file, Call).len();
        assert_eq!(count("fn f() { log::append(a); tracing::b::c(d); }"), 2);
        assert_eq!(
            count("fn f() { log::max_level(); tracing::field::debug(d); }"),
            0
        );
        for names_it in [
            "mod log;",
            "mod log { fn a() {} }",
            "use crate::log;",
            "use super::{a, log};",
            "use self::a::log::{self, b};",
            "use a as log;",
            "mod b { use crate::log; }",
        ] {
            let file = format!("{names_it} fn f() {{ log::set_logger(a); tracing::field::b(); }}");
            assert_eq!(count(&file), 1, "{names_it}");
        }
        for other in [
            "use log;",
            "use ::log;",
            "use log::{self, a};",
            "use crate::log::a;",
            "use log as a;",
        ] {
            let file = format!("{other} fn f() {{ log::set_logger(a); }}");
            assert_eq!(count(&file), 0, "{other}");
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
                "1:5 cmp::min(a, 1) -> ::core::cmp::max(a, 1)",
                "1:25 max(a, b) -> ::core::cmp::min(a, b)"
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

    /// What changes for `src`, in this kind: the text that the switch is around.
    fn held(src: &str, kind: Mutator) -> Vec<std::string::String> {
        (made(src, kind).iter())
            .map(|change| change.split(" -> ").next().unwrap())
            .map(|change| change.split_once(' ').unwrap().1.to_string())
            .collect()
    }

    /// An iterator over a variable can go away, its items stay.
    #[test]
    fn an_item_of_what_stays_changes_on_its_own() {
        for (src, kind, expected) in [
            (
                "x = v.iter().max().unwrap().name == b;",
                Logic,
                "v.iter().max()",
            ),
            (
                "x = &v.iter().find(c).unwrap().name;",
                Unwrap,
                "v.iter().find(c)",
            ),
            (
                "println!(\"{}\", v.iter().max_by_key(c).unwrap().name);",
                Logic,
                "v.iter().max_by_key(c)",
            ),
            (
                "v.iter_mut().find(c).unwrap().n += 1;",
                Unwrap,
                "v.iter_mut().find(c)",
            ),
            (
                "for i in v.iter().max().into_iter().map(|p| p.n) {}",
                Logic,
                "v.iter().max()",
            ),
            (
                "x = a.b.iter().rev().filter(|p| p.c).min().unwrap().n;",
                Logic,
                "a.b.iter().rev().filter(|p| p.c).min()",
            ),
            (
                "x = a.values().zip(b.keys()).max().c();",
                Logic,
                "a.values().zip(b.keys()).max()",
            ),
            (
                "x = a().into_iter().max().unwrap().n;",
                Logic,
                "a().into_iter().max()",
            ),
            (
                "x = a().chars().rev().find(b).c();",
                Unwrap,
                "a().chars().rev().find(b)",
            ),
            ("x = (0..n).find(b).c();", Unwrap, "(0..n).find(b)"),
            (
                "x = a.as_slice().first().c();",
                Unwrap,
                "a.as_slice().first()",
            ),
            (
                "x = a.as_str().trim().trim_matches(b).c();",
                Unwrap,
                "a.as_str().trim().trim_matches(b)",
            ),
            ("x = a.len().max(1).c();", Logic, "a.len().max(1)"),
        ] {
            assert_eq!(held(src, kind)[0], expected, "{src}");
        }
        for (src, kind, expected) in [
            (
                "x = a().iter().max().unwrap().n;",
                Logic,
                "a().iter().max().unwrap().n",
            ),
            (
                "x = a.lock().unwrap().iter().min().unwrap().n;",
                Logic,
                "a.lock().unwrap().iter().min().unwrap().n",
            ),
            (
                "x = a.iter().zip(b().iter()).max().c();",
                Logic,
                "a.iter().zip(b().iter()).max().c()",
            ),
            ("x = a.max(&b()).len();", Logic, "a.max(&b()).len()"),
            (
                "x = a().trim().max(b).len();",
                Logic,
                "a().trim().max(b).len()",
            ),
            (
                "x = a().as_str().min(b).len();",
                Logic,
                "a().as_str().min(b).len()",
            ),
            (
                "x = b.max(a().trim()).len();",
                Logic,
                "b.max(a().trim()).len()",
            ),
            (
                "x = a().trim().max(b).min(c).len();",
                Logic,
                "a().trim().max(b).min(c).len()",
            ),
            (
                "x = *a().iter().max().unwrap();",
                Logic,
                "*a().iter().max().unwrap()",
            ),
        ] {
            let all = held(src, kind);
            assert!(
                !all.is_empty() && all.iter().all(|one| one == expected),
                "{src}: {all:?}"
            );
        }
    }

    #[test]
    fn the_largest_of_a_part_changes_with_the_chain_around_it() {
        for src in [
            "x = a().first().max(v.first()).unwrap().n;",
            "x = a().iter().max().max(v.first()).unwrap().n;",
            "x = v.first().max(a().first()).unwrap().n;",
        ] {
            let whole = src.trim_start_matches("x = ").trim_end_matches(';');
            for change in held(src, Logic) {
                assert_eq!(change, whole);
            }
        }
        // Numbers, and parts of what stays.
        for src in [
            "x = a.len().max(b.len()).c();",
            "x = v.trim().max(w.trim()).c();",
        ] {
            assert!(!held(src, Logic)[0].ends_with(".c()"), "{src}");
        }
    }

    #[test]
    fn an_iterator_has_a_last_and_no_first() {
        for on in [
            "a.lines()",
            "a.iter().map(|b| b.c)",
            "a().split(b).rev()",
            "(a.b(c).skip(1))",
        ] {
            let src = format!("x = {on}.last();");
            assert!(
                made(&src, Unwrap).iter().all(|m| !m.contains("first")),
                "{src}"
            );
            let noted = (1, "last".to_string(), Unwrap, NO_FIRST);
            assert!(skipped(&src).contains(&noted), "{src}");
        }
        for src in [
            "x = a.last();",
            "x = a().as_slice().last();",
            "x = a.values().first();",
        ] {
            assert_eq!(made(src, Unwrap).len(), 1, "{src}");
            assert!(skipped(src).is_empty(), "{src}");
        }
    }

    /// A switch gives a value, and cannot stand where a place is needed or move out of one.
    #[test]
    fn a_chain_that_ends_in_a_place_is_held_where_it_can_be_a_value() {
        let link = "a().first().unwrap()";
        for (src, expected) in [
            ("x = @.n;", "@.n"),
            ("x = @.n + 1;", "@.n"),
            ("let x: u8 = @.n;", "@.n"),
            ("f(@.n[0]);", "@.n[0]"),
            ("assert!(@.n);", "@.n"),
            ("x = @.n.len();", "@.n.len()"),
            ("x = &@.n.len();", "@.n.len()"),
            ("x = @.n == b;", "@.n == b"),
            ("x = b < &@.n[1..];", "b < &@.n[1..]"),
            ("x = (*@).n != b;", "(*@).n != b"),
            ("x = @ == b;", "@ == b"),
            ("x = &@.n;", "@"),
            ("x = &mut (@.n[0]);", "@"),
            ("x = &@.b[1..];", "@"),
            ("@.n = 1;", "@"),
            ("@.n.m += 1;", "@"),
            ("*@.n += 1;", "@"),
            ("match @.n { _ => {} }", "@"),
            ("if let b = @.n {}", "@"),
            ("let ref x = @.n;", "@"),
            ("let S { x } = @.n;", "@"),
            ("let _ = @.n;", "@"),
            ("println!(\"{}{a}\", @.n);", "@"),
            ("println!(\"{a}\", a = @.n);", "@"),
            ("assert_eq!(@.n, b);", "@"),
            ("write!(@.n, \"\");", "@"),
            ("writeln!(@.n, \"\");", "@"),
            ("ensure!(@.n);", "@.n"),
            ("(@.n)(b);", "@"),
        ] {
            let src = src.replace('@', link);
            assert_eq!(held(&src, Unwrap), [expected.replace('@', link)], "{src}");
        }
        assert_eq!(
            made("x = a().trim() == b;", Unwrap),
            ["1:5 a().trim() == b -> (&(a())[..]) == b"]
        );
    }

    /// Two closures are never of the same type, and an iterator has the one it is made with in its
    /// own.
    #[test]
    fn a_chain_that_holds_a_closure_is_not_the_end_of_a_switch() {
        for (src, expected) in [
            ("x = a().trim().chars().map(|c| c);", "a().trim().chars()"),
            (
                "x = a().trim().split(b).rev().filter(|c| d).map(|c| c).skip(e);",
                "a().trim().split(b).rev()",
            ),
            (
                "x = a().trim().chars().map(|c| c).collect();",
                "a().trim().chars().map(|c| c).collect()",
            ),
            (
                "x = a().trim().chars().map(b);",
                "a().trim().chars().map(b)",
            ),
            (
                "x = a().trim().split_once(b).map(|c| c);",
                "a().trim().split_once(b).map(|c| c)",
            ),
        ] {
            assert_eq!(held(src, Unwrap)[0], expected, "{src}");
        }
    }

    #[test]
    fn a_logger_in_a_comparison_is_left_alone() {
        for src in [
            "x = log::logger().trim() == b;",
            "x = *log::logger().trim();",
            "x = &log::logger(1).b;",
        ] {
            let found = found_in(&format!("fn f() {{ {src} }}"), &FindOptions::default());
            assert!(
                !found
                    .mutants
                    .iter()
                    .any(|m| m.mutator == Unwrap || m.original == "1"),
                "{src}"
            );
        }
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
