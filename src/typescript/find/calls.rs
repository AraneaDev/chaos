//! Calls, what they give back and how they are reached: `call`, `return`, `chain`, and the
//! methods that `logic` swaps.

use super::*;

/// Methods that give back a part or another order of what they are called on.
const LEFT_OUT: [&str; 8] = [
    "charAt",
    "filter",
    "reverse",
    "slice",
    "sort",
    "substr",
    "substring",
    "trim",
];

/// Methods that become each other.
const PARTNERS: [(&str, &str); 13] = [
    ("some", "every"),
    ("min", "max"),
    ("startsWith", "endsWith"),
    ("trimStart", "trimEnd"),
    ("toUpperCase", "toLowerCase"),
    ("toLocaleUpperCase", "toLocaleLowerCase"),
    ("setDate", "setTime"),
    ("setFullYear", "setMonth"),
    ("setHours", "setMinutes"),
    ("setSeconds", "setMilliseconds"),
    ("setUTCFullYear", "setUTCMonth"),
    ("setUTCHours", "setUTCMinutes"),
    ("setUTCSeconds", "setUTCMilliseconds"),
];

fn partner(name: &str) -> Option<&'static str> {
    if name == "setUTCDate" {
        return Some("setTime");
    }
    PARTNERS.iter().find_map(|(a, b)| match name {
        _ if name == *a => Some(*b),
        _ if name == *b => Some(*a),
        _ => None,
    })
}

/// The member that a call calls, also when it is a chain in brackets: `(a?.b)()`.
fn method_of<'b, 'a>(callee: &'b Expression<'a>) -> Option<&'b MemberExpression<'a>> {
    match callee.without_parentheses() {
        Expression::ChainExpression(chain) => chain.expression.as_member_expression(),
        other => other.as_member_expression(),
    }
}

fn is_undefined(value: &Expression<'_>) -> bool {
    matches!(value, Expression::Identifier(name) if name.name == "undefined")
}

/// The chain that ends at the brackets around it, as in `(a?.b)` and `(a?.b)!`, and how many `!`
/// are there.
fn in_brackets<'b, 'a>(mut expr: &'b Expression<'a>) -> Option<(&'b Expression<'a>, usize)> {
    let (mut marks, mut ended) = (0, false);
    loop {
        expr = match expr {
            Expression::ParenthesizedExpression(node) => {
                ended = true;
                &node.expression
            }
            Expression::TSNonNullExpression(node) => {
                marks += 1;
                &node.expression
            }
            Expression::ChainExpression(_) if ended => return Some((expr, marks)),
            _ => return None,
        };
    }
}

/// A dot for after `object`. Right after a number it would be part of that.
pub(super) fn dot_after(object: &Expression<'_>) -> &'static str {
    match object {
        Expression::NumericLiteral(_) => " .",
        _ => ".",
    }
}

/// The call that a statement consists of, also behind an `await`.
fn lone_call<'b, 'a>(expr: &'b Expression<'a>) -> Option<&'b CallExpression<'a>> {
    let expr = expr.without_parentheses();
    let expr = match expr {
        Expression::AwaitExpression(node) => node.argument.without_parentheses(),
        _ => expr,
    };
    let call = match expr {
        Expression::CallExpression(call) => call,
        Expression::ChainExpression(chain) => match &chain.expression {
            ChainElement::CallExpression(call) => call,
            _ => return None,
        },
        _ => return None,
    };
    (!call.callee.is_super()).then_some(call)
}

impl Finder<'_> {
    /// A statement that is only a call goes away.
    pub(super) fn lone_call(&mut self, node: &ExpressionStatement<'_>) {
        if let Some(call) = lone_call(&node.expression) {
            self.remove(node.span);
            self.removed = Some(call.span);
        }
    }

    pub(super) fn throw(&mut self, node: &ThrowStatement<'_>) {
        if let Expression::NewExpression(_) = node.argument.without_parentheses() {
            self.remove(node.span);
        }
    }

    fn remove(&mut self, statement: Range) {
        self.emit_full(
            Mutator::Call,
            statement,
            normalise(self.text(statement)),
            ";".to_string(),
            Place::Statement {
                statement: span_of(statement),
            },
        );
    }

    pub(super) fn call(&mut self, node: &CallExpression<'_>) {
        // Without the call `super` has no meaning by itself.
        if node.callee.is_super() || self.too_long(Mutator::Call, node.span) {
            return;
        }
        if self.removed != Some(node.span) {
            self.emit(Mutator::Call, node.span, "undefined".to_string());
        }
        let Some(method) = method_of(&node.callee) else {
            return;
        };
        let object = method.object().without_parentheses();
        let name = match method {
            MemberExpression::StaticMemberExpression(method) => method.property.name.as_str(),
            // A variable between brackets is taken for the name of the method, as Stryker does.
            MemberExpression::ComputedMemberExpression(method) => {
                match method.expression.without_parentheses() {
                    Expression::Identifier(name) => name.name.as_str(),
                    _ => return,
                }
            }
            MemberExpression::PrivateFieldExpression(_) => return,
        };
        if LEFT_OUT.contains(&name) && !object.is_super() {
            let text = self.splice(object.span(), &[]);
            self.emit(Mutator::Call, node.span, text);
        } else if let Some(other) = partner(name)
            && let Some(edit) = self.renamed(method, other)
        {
            let text = self.splice(node.span, &[edit]);
            self.emit(Mutator::Logic, node.span, text);
        }
    }

    /// The edit that makes `method` be called `name`.
    fn renamed(&self, method: &MemberExpression<'_>, name: &str) -> Option<(Range, String)> {
        let computed = match method {
            MemberExpression::StaticMemberExpression(method) => {
                return Some((method.property.span, name.to_string()));
            }
            other => other.span(),
        };
        // The `?.` in front of a bracket is the dot already.
        let object = method.object();
        let (after, dot) = if method.optional() {
            (self.word_after(object.span().end, "?.")?.end, "")
        } else {
            (object.span().end, dot_after(object))
        };
        let open = self.word_after(after, "[")?;
        let range = Range::new(open.start, computed.end);
        Some((range, format!("{dot}{name}")))
    }

    /// A value that a function gives back becomes `undefined`.
    pub(super) fn returned(&mut self, value: &Expression<'_>) {
        let value = value.without_parentheses();
        if !is_undefined(value) {
            self.emit(Mutator::Return, value.span(), "undefined".to_string());
        }
    }

    /// A function that gives back a value also becomes `() => undefined` as a whole, as with
    /// Stryker, which takes its parameters and its promise away. Without any of those that is
    /// what `returned` does.
    pub(super) fn arrow(&mut self, node: &ArrowFunctionExpression<'_>) {
        let Some(value) = node.body.as_expression() else {
            return;
        };
        let has_more = node.r#async || node.params.has_parameter();
        if has_more && !is_undefined(value.without_parentheses()) {
            self.emit(Mutator::Return, node.span, EMPTY_ARROW.to_string());
        }
    }

    /// `a?.b`, `a?.[b]` and `a?.()` without the question mark. `before` is what stands in
    /// front of it. A chain in brackets there ends at them, so `(a?.b)?.c` becomes `(a?.b).c`,
    /// which fails without an `a`, and also `a?.b.c`, which does not.
    pub(super) fn chain(&mut self, range: Range, before: &Expression<'_>, instead: &str) {
        if self.too_long(Mutator::Chain, range) {
            return;
        }
        let around = before.span();
        let Some(at) = self.word_after(around.end, "?.") else {
            return;
        };
        let dot = (at, instead.to_string());
        let text = self.splice(range, std::slice::from_ref(&dot));
        self.emit(Mutator::Chain, range, text);
        if let Some((inner, marks)) = in_brackets(before) {
            let bare = self.splice(inner.span(), &[]) + &"!".repeat(marks);
            let bare = (around, bare);
            let text = self.splice(range, &[bare, dot]);
            self.emit(Mutator::Chain, range, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Call, Chain, Logic, Return};

    #[test]
    fn a_call_whose_result_is_unused_is_removed() {
        assert_eq!(made("a(b);", Call), ["1:1 a(b); -> ;"]);
        assert_eq!(
            made("a.b()\nc?.()\n", Call),
            ["1:1 a.b() -> ;", "2:1 c?.() -> ;"]
        );
        assert_eq!(made("(a());", Call), ["1:1 (a()); -> ;"]);
        assert_eq!(
            made("async () => { await a(); }", Call),
            ["1:15 await a(); -> ;"]
        );
        assert_eq!(made("if (a) b(); else c();", Call).len(), 2);
        assert_eq!(made("console.log(1);", Call), ["1:1 console.log(1); -> ;"]);
    }

    #[test]
    fn any_other_call_becomes_undefined() {
        assert_eq!(
            made("x = a(b());", Call),
            ["1:5 a(b()) -> undefined", "1:7 b() -> undefined"]
        );
        assert_eq!(
            made("a().b();", Call),
            ["1:1 a().b(); -> ;", "1:1 a() -> undefined"]
        );
        assert_eq!(made("x = a?.b();", Call), ["1:5 a?.b() -> undefined"]);
        assert_eq!(made("a && b();", Call), ["1:6 b() -> undefined"]);
        assert_eq!(made("x = super_(1);", Call).len(), 1);
    }

    #[test]
    fn super_and_import_stay() {
        let src = "class A extends B { constructor() { super(); } }";
        assert!(made(src, Call).is_empty());
        assert!(made("const a = await import('a'); import('b');", Call).is_empty());
        let src = "class A extends B { c() { super.c(); } }";
        assert_eq!(made(src, Call), ["1:27 super.c(); -> ;"]);
    }

    #[test]
    fn throwing_something_new_is_removed() {
        assert_eq!(made("throw new A(b);", Call), ["1:1 throw new A(b); -> ;"]);
        assert!(made("throw a;", Call).is_empty());
    }

    #[test]
    fn methods_that_only_choose_or_order_are_left_out() {
        for name in [
            "trim",
            "slice",
            "sort",
            "reverse",
            "filter",
            "charAt",
            "substr",
            "substring",
        ] {
            assert_eq!(
                made(&format!("x = a.b.{name}(c);"), Call),
                [
                    format!("1:5 a.b.{name}(c) -> undefined"),
                    format!("1:5 a.b.{name}(c) -> a.b"),
                ]
            );
        }
        has(
            "x = (a + b).trim();",
            Call,
            &["1:5 (a + b).trim() -> a + b"],
        );
        has("x = a?.b?.trim().c;", Call, &["1:5 a?.b?.trim() -> a?.b"]);
        assert_eq!(made("x = trim(); y = a['trim']();", Call).len(), 2);
        // There is no `super` by itself.
        assert!(made("class A extends B { c() { return super.trim(); } }", Call).is_empty());
    }

    #[test]
    fn methods_become_their_counterpart() {
        let both = [
            ("some", "every"),
            ("min", "max"),
            ("startsWith", "endsWith"),
            ("trimStart", "trimEnd"),
            ("toUpperCase", "toLowerCase"),
            ("toLocaleUpperCase", "toLocaleLowerCase"),
            ("setDate", "setTime"),
            ("setFullYear", "setMonth"),
            ("setHours", "setMinutes"),
            ("setSeconds", "setMilliseconds"),
            ("setUTCFullYear", "setUTCMonth"),
            ("setUTCHours", "setUTCMinutes"),
            ("setUTCSeconds", "setUTCMilliseconds"),
        ];
        let back = both.map(|(a, b)| (b, a));
        for (from, to) in both
            .into_iter()
            .chain(back)
            .chain([("setUTCDate", "setTime")])
        {
            assert_eq!(
                made(&format!("x = a.b.{from}(c, d);"), Logic),
                [format!("1:5 a.b.{from}(c, d) -> a.b.{to}(c, d)")]
            );
        }
        has(
            "x = a?.min?.(b);",
            Logic,
            &["1:5 a?.min?.(b) -> a?.max?.(b)"],
        );
        assert!(made("x = min(a); y = a.min; z = a['min']();", Logic).is_empty());
    }

    #[test]
    fn a_returned_value_becomes_undefined() {
        assert_eq!(
            made("function f() { return a; }", Return),
            ["1:23 a -> undefined"]
        );
        assert_eq!(
            made("function f() { return (a); }", Return),
            ["1:24 a -> undefined"]
        );
        assert!(made("function f() { return; }", Return).is_empty());
        assert!(made("function f() { return undefined; }", Return).is_empty());
        assert_eq!(made("x = () => a.b;", Return), ["1:11 a.b -> undefined"]);
        assert!(made("x = () => undefined; y = () => { a; };", Return).is_empty());
        // The same change as that of the call, so it is made once.
        assert_eq!(made("x = () => a();", Return), ["1:11 a() -> undefined"]);
        assert!(made("x = () => a();", Call).is_empty());
    }

    #[test]
    fn an_arrow_also_loses_its_parameters_and_its_promise() {
        for (arrow, value) in [
            ("a => b", "b"),
            ("([a], b = c()) => b", "b"),
            ("(...a) => void 0", "void 0"),
            ("<T,>(a: T): T => a", "a"),
            ("async () => b", "b"),
        ] {
            let value_at = 5 + arrow.rfind(value).unwrap();
            assert_eq!(
                made(&format!("x = {arrow};"), Return),
                [
                    format!("1:5 {arrow} -> () => undefined"),
                    format!("1:{value_at} {value} -> undefined"),
                ]
            );
        }
        for source in [
            "x = a => undefined;",
            "x = async () => (undefined);",
            "x = a => { b; };",
            "x = async function () { b; };",
        ] {
            assert!(made(source, Return).is_empty(), "{source}");
        }
    }

    #[test]
    fn a_chain_in_brackets_also_goes_on_with_what_comes_after_it() {
        for (source, kept, joined) in [
            ("(a?.b)?.c", "(a?.b).c", "a?.b.c"),
            ("((a?.b))?.[c]", "((a?.b))[c]", "a?.b[c]"),
            ("(a?.b(d))?.(c)", "(a?.b(d))(c)", "a?.b(d)(c)"),
            ("(a?.b)!?.c", "(a?.b)!.c", "a?.b!.c"),
        ] {
            let all = made(&format!("x = {source};"), Chain);
            assert_eq!(
                all[..2],
                [
                    format!("1:5 {source} -> {kept}"),
                    format!("1:5 {source} -> {joined}"),
                ]
            );
        }
        assert_eq!(made("x = (a.b)?.c;", Chain), ["1:5 (a.b)?.c -> (a.b).c"]);
    }

    #[test]
    fn optional_chains_lose_one_question_mark_at_a_time() {
        assert_eq!(
            made("x = a?.b?.[c]?.(d).e;", Chain),
            [
                "1:5 a?.b?.[c]?.(d) -> a?.b?.[c](d)",
                "1:5 a?.b?.[c] -> a?.b[c]",
                "1:5 a?.b -> a.b",
            ]
        );
        assert_eq!(
            made("x = a /* ?. */ ?. /* */ b;", Chain),
            ["1:5 a /* ?. */ ?. /* */ b -> a  .  b"]
        );
        assert_eq!(
            made("class A { #b; c(d) { return d?.#b; } }", Chain).len(),
            1
        );
        assert_eq!(
            made("x = a?.<string>(b);", Chain),
            ["1:5 a?.<string>(b) -> a<string>(b)"]
        );
        assert_eq!(made("delete a?.b;", Chain).len(), 1);
        assert!(made("x = a.b ? c.d : e;", Chain).is_empty());
    }

    #[test]
    fn a_method_is_seen_through_brackets_around_a_chain() {
        has("x = (a?.trim)();", Call, &["1:5 (a?.trim)() -> a"]);
        has("x = (a?.b.trim)();", Call, &["1:5 (a?.b.trim)() -> a?.b"]);
        has(
            "x = (a?.min)(b);",
            Logic,
            &["1:5 (a?.min)(b) -> (a?.max)(b)"],
        );
    }

    #[test]
    fn a_variable_between_brackets_counts_as_the_name_of_a_method() {
        has("x = a[trim]();", Call, &["1:5 a[trim]() -> a"]);
        has("x = a[(trim)]();", Call, &["1:5 a[(trim)]() -> a"]);
        has(
            "x = a[((some))]();",
            Logic,
            &["1:5 a[((some))]() -> a.every()"],
        );
        has("x = a[min](b);", Logic, &["1:5 a[min](b) -> a.max(b)"]);
        has("x = a?.[min](b);", Logic, &["1:5 a?.[min](b) -> a?.max(b)"]);
        has("x = 1[min](b);", Logic, &["1:5 1[min](b) -> 1 .max(b)"]);
        assert!(made("x = a['min'](b) + a[b.min](c) + a[(b, min)](c);", Logic).is_empty());
    }

    #[test]
    fn a_number_stays_apart_from_the_dot_after_it() {
        assert_eq!(
            made("x = 1?.toFixed();", Chain),
            ["1:5 1?.toFixed -> 1 .toFixed"]
        );
        assert_eq!(made("x = 1?.[a];", Chain), ["1:5 1?.[a] -> 1[a]"]);
    }
}
