//! Functions: what they give back, `return`, and what is left of their body, `block`.

use super::values::{DEFAULT, Values, is_same, is_unit, of_return};
use super::*;

/// Macros after which nothing is given back.
const NEVER: [&str; 5] = ["bail", "panic", "todo", "unimplemented", "unreachable"];

/// Where something can go first in a body: behind the `{` and what is said in it about the body.
fn first_place(source: &str, attributes: &[Attribute], body: &Block) -> usize {
    let brace = place_of(body.brace_token.span.open()).end;
    let inner = |attribute: &&Attribute| matches!(attribute.style, AttrStyle::Inner(_));
    let Some(last) = attributes.iter().rfind(inner) else {
        return brace;
    };
    // Also the end of a comment such as `//! a`, which goes on until the end of the line.
    let Span { start, end } = span_of(last);
    if source[start..].starts_with("//") {
        source[end..].find('\n').map_or(end, |at| end + at + 1)
    } else {
        end.max(brace)
    }
}

impl Finder<'_> {
    pub(super) fn function(
        &mut self,
        attributes: &[Attribute],
        visibility: Option<&Visibility>,
        signature: &Signature,
        body: &Block,
    ) {
        if is_test(attributes) {
            return;
        }
        if let Some(word) = visibility.filter(|it| !matches!(it, Visibility::Inherited)) {
            self.skip(Mutator::Call, span_of(word), DECLARATION);
        }
        self.visit_signature(signature);
        let is_unsafe = matches!(signature.safety, Safety::Unsafe(_));
        let blocked = std::mem::replace(&mut self.blocked, is_unsafe.then_some(UNSAFE));
        let operators = std::mem::take(&mut self.operators);
        let in_default = std::mem::take(&mut self.in_default);
        let in_function = std::mem::replace(&mut self.in_function, true);
        if in_function {
            self.repeated.push(span_of(body));
        }
        self.scope.push(signature.ident.to_string());

        // Without a value to begin with, `Default` often calls `new`, or it is this function.
        let calls_itself = in_default && signature.ident == "default"
            || signature.ident == "new" && signature.inputs.is_empty();
        let Values {
            texts: mut values,
            cut,
        } = of_return(&signature.output);
        let count = values.len();
        if calls_itself {
            values.retain(|value| !value.contains(DEFAULT));
        }
        self.emptied(attributes, signature, body, &values, count);
        if cut && !body.stmts.is_empty() {
            // One of the two that have these values.
            let kind = if self.wanted(Mutator::Block) {
                Mutator::Block
            } else {
                Mutator::Return
            };
            self.values_left_out(kind, &signature.output);
        }
        let is_unit = is_unit(&signature.output);
        if is_unit {
            self.unit_block(body);
            values.clear();
        }
        self.body_of_its_own(values, |this| {
            this.last_value(body);
            this.visit_block(body);
        });

        self.scope.pop();
        self.in_function = in_function;
        self.in_default = in_default;
        self.operators = operators;
        self.blocked = blocked;
    }

    /// The whole body becomes each of `values`, of which there were `count` at first.
    fn emptied(
        &mut self,
        attributes: &[Attribute],
        signature: &Signature,
        body: &Block,
        values: &[String],
        count: usize,
    ) {
        let Some(first) = body.stmts.first() else {
            return;
        };
        if let ReturnType::Type(_, ty) = &signature.output
            && values.len() < count.max(1)
        {
            let reason = if count == 0 { NO_VALUE } else { CALLS_ITSELF };
            self.skip(Mutator::Block, span_of(&**ty), reason);
        }
        let only = match body.stmts.as_slice() {
            [Stmt::Expr(value, None)] => Some(self.bare(value)),
            _ => None,
        };
        let range = place_of(body.brace_token.span.join());
        let more = if body.stmts.len() > 1 { " ..." } else { "" };
        let original = format!("{{ {}{more} }}", self.splice(span_of(first), &[]));
        let insert_at = first_place(self.source, attributes, body);
        for value in values {
            if only.as_ref().is_some_and(|only| is_same(only, value)) {
                continue;
            }
            let replacement = if value == "()" {
                "{}".to_string()
            } else {
                format!("{{ {value} }}")
            };
            let place = Place::FunctionBody { insert_at };
            self.emit_full(Mutator::Block, range, original.clone(), replacement, place);
        }
    }

    fn values_left_out(&mut self, kind: Mutator, output: &ReturnType) {
        if let ReturnType::Type(_, ty) = output {
            self.skip(kind, span_of(ty), MANY_VALUES);
        }
    }

    /// Goes through code with a `return` and loops of its own.
    pub(super) fn body_of_its_own(&mut self, instead: Vec<String>, walk: impl FnOnce(&mut Self)) {
        let instead = std::mem::replace(&mut self.instead, instead);
        let around = std::mem::take(&mut self.around);
        walk(self);
        self.around = around;
        self.instead = instead;
    }

    /// Only a closure that says what it gives back has values for that.
    pub(super) fn closure(&mut self, node: &ExprClosure) {
        self.repeated.push(span_of(node));
        for input in &node.inputs {
            self.visit_pat(input);
        }
        self.visit_return_type(&node.output);
        let is_unit = is_unit(&node.output);
        let instead = if is_unit {
            Vec::new()
        } else {
            let values = of_return(&node.output);
            if values.cut {
                self.values_left_out(Mutator::Return, &node.output);
            }
            values.texts
        };
        let blocked = self.blocked;
        let in_initializer = std::mem::take(&mut self.in_initializer);
        if in_initializer && blocked == Some(CONSTANT) {
            self.blocked = None;
        }
        self.body_of_its_own(instead, |this| {
            this.given_back(&node.body);
            this.visit_expr(&node.body);
        });
        self.in_initializer = in_initializer;
        self.blocked = blocked;
    }

    /// What a body gives back without a `return`. When that is all there is in it, it is the same
    /// as the whole body.
    fn last_value(&mut self, body: &Block) {
        if let Some(Stmt::Expr(value, None)) = body.stmts.last() {
            let is_all = body.stmts.len() == 1 && self.wanted(Mutator::Block);
            if !is_all || has_parts(value) {
                self.given_back(value);
            }
        }
    }

    /// Puts another value in the place of one that is given back, in each branch of it.
    pub(super) fn given_back(&mut self, value: &Expr) {
        if self.instead.is_empty() || is_test(attributes_of(value)) {
            return;
        }
        match value {
            Expr::Paren(node) => self.given_back(&node.expr),
            Expr::Block(node) if node.label.is_none() => self.last_of(&node.block),
            Expr::Unsafe(node) => self.last_of(&node.block),
            Expr::If(node) => {
                self.last_of(&node.then_branch);
                if let Some((_, other)) = &node.else_branch {
                    self.given_back(other);
                }
            }
            Expr::Match(node) => {
                for arm in node.arms.iter().filter(|arm| !is_test(&arm.attrs)) {
                    self.given_back(&arm.body);
                }
            }
            // These give nothing back, or have a value of their own.
            Expr::Return(_) | Expr::Break(_) | Expr::Continue(_) => {}
            Expr::Macro(node) if NEVER.contains(&name_of(&node.mac.path).as_str()) => {}
            _ => {
                let range = span_of(value);
                if self.too_long(Mutator::Return, range) {
                    return;
                }
                let text = self.bare(value);
                let other = (self.instead.iter()).find(|other| !is_same(other, &text));
                if let Some(other) = other.cloned() {
                    // The same change as that of a test in its place.
                    self.answer = match other.as_str() {
                        "true" => Some(Answer::Always(true)),
                        "false" => Some(Answer::Always(false)),
                        _ => None,
                    };
                    self.emit(Mutator::Return, range, other);
                    self.answer = None;
                }
            }
        }
    }

    fn last_of(&mut self, block: &Block) {
        if let Some(Stmt::Expr(value, None)) = block.stmts.last() {
            self.given_back(value);
        }
    }
}

/// Whether a value comes from one of several places.
fn has_parts(value: &Expr) -> bool {
    match value {
        Expr::Paren(node) => has_parts(&node.expr),
        Expr::Block(_) | Expr::Unsafe(_) | Expr::If(_) | Expr::Match(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Block, Call, Number, Return};

    /// What the last value of a function becomes, and the one of a `return`.
    fn given(ty: &str, value: &str) -> Vec<String> {
        let last = format!("fn f() -> {ty} {{ let a = b; {value} }}");
        let returned = format!("fn f() -> {ty} {{ return {value}; }}");
        let all = replacements_in(&last, Return);
        assert_eq!(all, replacements_in(&returned, Return), "{ty}");
        all
    }

    #[test]
    fn a_value_that_is_given_back_becomes_an_empty_or_opposite_one() {
        for (ty, value, expected) in [
            ("bool", "a", "false"),
            ("bool", "false", "true"),
            ("u8", "a", "0"),
            ("u8", "0", "1"),
            ("String", "a", "String::new()"),
            ("String", "\"\".into()", "\"xyzzy\".to_string()"),
            ("Option<u8>", "a", "None"),
            ("Option<u8>", "Some(1)", "None"),
            ("Option<u8>", "None", "Some(0)"),
            ("Result<u8, A>", "Err(a)", "Ok(0)"),
            ("Vec<A>", "(a)", "Vec::new()"),
            ("A", "a", "Default::default()"),
        ] {
            assert_eq!(given(ty, value), [expected], "{ty} {value}");
        }
        assert!(given("Result<(), A>", "Ok(())").is_empty());
        assert!(given("impl A", "a").is_empty());
        assert!(given("()", "a").is_empty());
    }

    #[test]
    fn each_branch_gives_its_own_value() {
        let file = "fn f() -> u8 { if a { b } else { match c { d => e, _ => return g } } }";
        assert_eq!(
            made_in(file, Return),
            ["1:23 b -> 0", "1:49 e -> 0", "1:64 g -> 0"]
        );
        let file = "fn f() -> u8 { if a { panic!() } else { unreachable!() } }";
        assert!(made_in(file, Return).is_empty());
        // The whole body does this.
        assert!(made_in("fn f() -> u8 { a }", Return).is_empty());
    }

    #[test]
    fn a_closure_has_its_own_type() {
        let file = "fn f() -> u8 { a(|| { return b; }, || -> bool { return c; }); d }";
        assert_eq!(made_in(file, Return), ["1:56 c -> false", "1:63 d -> 0"]);
        let file = "fn f() -> u8 { a(async { return b; }); return c; }";
        assert_eq!(made_in(file, Return), ["1:47 c -> 0"]);
    }

    #[test]
    fn a_body_becomes_each_value_of_its_type() {
        let file = "impl A { fn f(&self) -> bool { a(); b } }";
        assert_eq!(
            made_in(file, Block),
            [
                "1:30 { a(); ... } -> { false }",
                "1:30 { a(); ... } -> { true }"
            ]
        );
        assert_eq!(made_in("fn f() { a }", Block), ["1:8 { a } -> {}"]);
        assert_eq!(
            made_in("async fn f() -> A { a }", Block),
            ["1:19 { a } -> { Default::default() }"]
        );
        assert_eq!(
            made_in("trait A { fn a() -> u8 { 1 } fn b(); }", Block),
            ["1:24 { 1 } -> { 0 }"]
        );
        for file in [
            "fn f() {}",
            "fn f() { /* a */ }",
            "fn f() -> A { A::default() }",
        ] {
            assert!(made_in(file, Block).is_empty(), "{file}");
        }
    }

    #[test]
    fn a_value_that_only_ends_in_a_default_still_changes() {
        for value in [
            "x.y() + A::default()",
            "self.0.merge(b) | A::default()",
            "-A::default()",
            "a < B::default()",
        ] {
            let file = format!("fn f() -> A {{ {value} }}");
            assert_eq!(replacements_in(&file, Block), ["{ Default::default() }"]);
            assert_eq!(given("A", value), ["Default::default()"]);
        }
        for value in [
            "a::A::default()",
            "A::<u8>::default()",
            "<A as B>::default()",
        ] {
            let file = format!("fn f() -> A {{ {value} }}");
            assert!(made_in(&file, Block).is_empty(), "{value}");
            assert!(given("A", value).is_empty(), "{value}");
        }
    }

    #[test]
    fn values_that_are_too_many_are_noted() {
        for ty in ["A<A<A<A<B>>>>", "(u8, u8, u8, u8, u8, u8, u8)"] {
            let file = format!("fn f() -> {ty} {{ a }}");
            let noted = (1, ty.to_string(), Block, MANY_VALUES);
            assert_eq!(skipped_in(&file), [noted]);
        }
        assert!(skipped_in("fn f() -> A<A<A<B>>> { a }").is_empty());
        let ty = "A<A<A<A<B>>>>";
        let noted = |kind| [(1, ty.to_string(), kind, MANY_VALUES)];
        assert_eq!(skipped(&format!("x = |a| -> {ty} {{ a }};")), noted(Return));
        let options = FindOptions {
            off: vec![Block],
            ..FindOptions::default()
        };
        let found = found_in(&format!("fn f() -> {ty} {{ a }}"), &options);
        let kinds: Vec<_> = found
            .skipped
            .iter()
            .map(|s| (s.mutator, s.reason))
            .collect();
        assert_eq!(kinds, [(Return, MANY_VALUES)]);
    }

    #[test]
    fn what_has_no_value_is_noted() {
        assert_eq!(
            skipped_in("fn f() -> impl Fn() { a }"),
            [(1, "impl Fn()".to_string(), Block, NO_VALUE)]
        );
        assert_eq!(
            skipped_in("fn f() -> ! { a() }"),
            [(1, "!".to_string(), Block, NO_VALUE)]
        );
    }

    #[test]
    fn a_default_does_not_call_itself() {
        let file = "impl Default for A { fn default() -> Self { a(b) } }
            impl A { fn new() -> Self { a(b) } fn default() -> B { a(b) } }";
        assert_eq!(made_in(file, Block).len(), 1);
        let reasons: Vec<_> = skipped_in(file).iter().map(|s| (s.0, s.3)).collect();
        assert_eq!(reasons, [(1, CALLS_ITSELF), (2, CALLS_ITSELF)]);
    }

    fn insert_at(file: &str) -> usize {
        let found = found_in(file, &FindOptions::default());
        (found.mutants.iter())
            .find_map(|m| match m.place {
                Place::FunctionBody { insert_at } => Some(insert_at),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn an_inner_attribute_stays_first() {
        let file = "fn f() -> bool { #![allow(x)] true }";
        assert_eq!(insert_at(file), file.find(" true").unwrap());
        let file = "#[a] fn f() -> bool { true }";
        assert_eq!(insert_at(file), file.find(" true").unwrap());
        let file = "fn f() -> bool {\n //! é\n true\n}";
        assert_eq!(insert_at(file), file.find(" true").unwrap());
    }

    #[test]
    fn an_unsafe_function_is_noted() {
        let file = "unsafe fn f(a: u8) -> u8 { a + 1 }";
        assert_eq!(found_in(file, &FindOptions::default()).mutants, []);
        let skipped = skipped_in(file);
        assert!(skipped.iter().all(|s| s.3 == UNSAFE));
        assert_eq!(skipped.len(), 3);
        // A block in a function is another matter.
        assert_eq!(made("a(unsafe { b(1) });", Number).len(), 2);
    }

    #[test]
    fn who_can_call_it_is_noted() {
        let file = "pub fn f() {}\nimpl A { pub(crate) fn f() {} fn g() {} }";
        let noted = |line, word: &str| (line, word.to_string(), Call, DECLARATION);
        assert_eq!(skipped_in(file), [noted(1, "pub"), noted(2, "pub(crate)")]);
    }
}
