//! The statements of a Rust file and what stands in it besides usual code, for the keys of
//! mutants.

use super::parse::{TokenKind, place_of, read as parsed, span_of};
use crate::identity::{Code, Kind, Piece, Statement, pieces_in, tokens};
use crate::mutant::Span;
use syn::visit::{self, Visit};
use syn::*;

/// `None` when `source` is not valid. Call it where the stack is large enough, as `parse`.
pub(crate) fn read(source: &str) -> Option<Code> {
    let parsed = parsed(source).ok()?;
    let mut walk = Walk {
        code: Code::default(),
        closed: Vec::new(),
    };
    let mut end = 0;
    for token in &parsed.tokens {
        // Comments, and the `#!` line.
        let between = Span {
            start: end,
            end: token.span.start,
        };
        if !source[between.start..between.end].trim().is_empty() {
            walk.closed.push(between);
        }
        if token.kind == TokenKind::Literal {
            walk.closed(token.span, Kind::Literal);
        }
        end = token.span.end;
    }
    let rest = Span {
        start: end,
        end: source.len(),
    };
    walk.closed.push(rest);
    walk.visit_file(&parsed.file);
    let Walk { mut code, closed } = walk;
    tokens(source, closed, &mut code.pieces);
    Some(code)
}

/// What can stand around a replacement: an expression, or a statement.
const AROUND: [(&str, &str); 2] = [("fn a(){a(", "\n)}"), ("fn a(){", "\n}")];

/// The pieces of some code that does not have to be valid on its own.
pub(crate) fn pieces_of(code: &str) -> Vec<Piece> {
    // The others have only tokens, and looking at the tree takes a while.
    let is_plain = !code.contains(['"', '\'', '/', ',', '{', '.', '>']);
    let around = if is_plain { &[][..] } else { &AROUND };
    pieces_in(code, around, &read)
}

struct Walk {
    code: Code,
    /// Where no tokens are to be looked for: comments, and what has a piece of its own.
    closed: Vec<Span>,
}

impl Walk {
    fn piece(&mut self, span: Span, kind: Kind) {
        self.code.pieces.push(Piece { span, kind });
    }

    fn closed(&mut self, span: Span, kind: Kind) {
        self.closed.push(span);
        self.piece(span, kind);
    }

    fn add(&mut self, inside: Span, text: Span) {
        self.code.statements.push(Statement { inside, text });
    }

    fn braces(&mut self, brace: &token::Brace) {
        self.piece(place_of(brace.span.join()), Kind::Body);
    }

    /// The text of a function is its name with what goes in and what comes out.
    fn function(&mut self, signature: &Signature, body: &Block) {
        let text = span_of(signature);
        let end = place_of(body.brace_token.span.join()).end;
        let start = text.start;
        self.add(Span { start, end }, text);
    }

    /// Without its comma `(a,)` would be another thing.
    fn comma_of_one<T>(&mut self, items: &punctuated::Punctuated<T, Token![,]>) {
        if items.len() == 1
            && let Some(comma) = items.pairs().next().and_then(|pair| pair.punct().copied())
        {
            self.closed(place_of(comma.span), Kind::Comma);
        }
    }

    /// Each `if` of a ladder has its own test as its text.
    fn ladder(&mut self, mut node: &ExprIf, end: usize) {
        loop {
            let start = place_of(node.if_token.span).start;
            let body = place_of(node.then_branch.brace_token.span.join()).start;
            self.add(Span { start, end }, Span { start, end: body });
            match &node.else_branch {
                Some((_, other)) if let Expr::If(next) = &**other => node = next,
                _ => return,
            }
        }
    }
}

impl<'ast> Visit<'ast> for Walk {
    fn visit_stmt(&mut self, it: &'ast Stmt) {
        match it {
            // Items that hold code are statements below.
            Stmt::Item(_) => {}
            Stmt::Expr(Expr::If(node), _) => {
                let end = span_of(it).end;
                self.ladder(node, end);
            }
            _ => {
                let all = span_of(it);
                self.add(all, all);
            }
        }
        visit::visit_stmt(self, it);
    }

    fn visit_arm(&mut self, it: &'ast Arm) {
        let mut all = span_of(it);
        if let Some(comma) = &it.comma {
            all.end = place_of(comma.span).start;
        }
        self.add(all, all);
        visit::visit_arm(self, it);
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.function(&it.sig, &it.block);
        visit::visit_item_fn(self, it);
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.function(&it.sig, &it.block);
        visit::visit_impl_item_fn(self, it);
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        if let Some(body) = &it.default {
            self.function(&it.sig, body);
        }
        visit::visit_trait_item_fn(self, it);
    }

    // Bodies.

    fn visit_block(&mut self, it: &'ast Block) {
        self.braces(&it.brace_token);
        visit::visit_block(self, it);
    }

    fn visit_expr_match(&mut self, it: &'ast ExprMatch) {
        self.braces(&it.brace_token);
        visit::visit_expr_match(self, it);
    }

    fn visit_item_impl(&mut self, it: &'ast ItemImpl) {
        self.braces(&it.brace_token);
        visit::visit_item_impl(self, it);
    }

    fn visit_item_trait(&mut self, it: &'ast ItemTrait) {
        self.braces(&it.brace_token);
        visit::visit_item_trait(self, it);
    }

    // What is not as it looks.

    fn visit_expr_tuple(&mut self, it: &'ast ExprTuple) {
        self.comma_of_one(&it.elems);
        visit::visit_expr_tuple(self, it);
    }

    fn visit_pat_tuple(&mut self, it: &'ast PatTuple) {
        self.comma_of_one(&it.elems);
        visit::visit_pat_tuple(self, it);
    }

    fn visit_type_tuple(&mut self, it: &'ast TypeTuple) {
        self.comma_of_one(&it.elems);
        visit::visit_type_tuple(self, it);
    }

    fn visit_generics(&mut self, it: &'ast Generics) {
        if let Some(close) = &it.gt_token {
            self.closed(place_of(close.spans[0]), Kind::CloseTypes);
        }
        visit::visit_generics(self, it);
    }

    fn visit_angle_bracketed_generic_arguments(
        &mut self,
        it: &'ast AngleBracketedGenericArguments,
    ) {
        self.closed(place_of(it.gt_token.spans[0]), Kind::CloseTypes);
        visit::visit_angle_bracketed_generic_arguments(self, it);
    }
}

#[cfg(test)]
mod tests {
    use crate::find::FindOptions;
    use crate::identity::{self, MutantKey};
    use crate::mutant::Mutator::{self, Arithmetic, Block, Condition, Loop};
    use crate::project::Language;
    use crate::rust::find::find_mutants;
    use std::collections::HashSet;
    use std::path::Path;

    fn keys(source: &str) -> Vec<MutantKey> {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        let found = find_mutants(source, &options).unwrap_or_else(|e| panic!("{e} in {source}"));
        assert!(!found.mutants.is_empty(), "nothing to change in {source}");
        let path = Path::new("a.rs");
        let keys = identity::keys(source, path, Language::Rust, &found.mutants).unwrap();
        assert_eq!(keys.len(), found.mutants.len());
        assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len());
        keys
    }

    fn statements(source: &str, mutator: Mutator) -> Vec<String> {
        let of = (keys(source).into_iter()).filter(|key| key.mutator == mutator);
        let mut statements: Vec<_> = of.map(|key| key.statement).collect();
        statements.dedup();
        statements
    }

    const TOTAL: &str = "impl Cart {
        pub fn total(&self, rate: u8) -> u8 {
            if self.price > 1 { return self.price * rate; }
            0
        }
    }\n";

    #[test]
    fn moving_a_function_keeps_its_keys() {
        let moved = format!(
            "#![allow(x)]\n// é\n\n\nfn other(a: u8) -> u8 {{ a + 1 }}\n\nmod b {{}}\n{TOTAL}"
        );
        let mut after = keys(&moved);
        after.retain(|key| key.function == "Cart::total");
        assert_eq!(keys(TOTAL), after);
    }

    #[test]
    fn another_layout_keeps_the_keys() {
        for (before, after) in [
            (
                "fn f() { total=price*( 1+rate ); // net\n }",
                "fn f() {\n  total = price * ( // net\n    /* of one */\n    1 + rate\n  );\n}",
            ),
            (
                "fn f() { a(b,c+1).d( e ) }",
                "fn f() {\n    a(\n        b, // one\n        c + 1,\n    )\n    .d(e)\n}",
            ),
            (
                "fn f(a: B<C, D>) { let S { e, f } = S { e: 1, f: 2 }; }",
                "fn f(\n  a: B<\n    C,\n    D,\n  >,\n) {\n  let S {\n    e,\n    f,\n  } = S {\n    e: 1,\n    f: 2,\n  };\n}",
            ),
            (
                "fn f() { match a { 1 => b + 1, _ => {} } }",
                "fn f() {\n  match a {\n    // one\n    1 => b + 1,\n    _ => {}\n  }\n}\n",
            ),
            (
                "fn f() { if a&&b { c(-1) } }",
                "/// What it does.\nfn f() {\r\n  if a\r\n    && b\r\n  {\r\n    c(-1)\r\n  }\r\n}\r\n",
            ),
        ] {
            assert_eq!(keys(before), keys(after), "{before}");
        }
    }

    #[test]
    fn another_meaning_is_another_key() {
        for (one, other) in [
            ("fn f() { a = b + 1; }", "fn f() { a = c + 1; }"),
            ("fn f() { a((b + 1,)) }", "fn f() { a((b + 1)) }"),
            ("fn f() { a = \"b c\"; }", "fn f() { a = \"b  c\"; }"),
            ("fn f() { a = b - 1; }", "fn f() { a = b - -1; }"),
        ] {
            let (one, other) = (keys(one), keys(other));
            let of = |keys: &[MutantKey]| -> HashSet<MutantKey> {
                let not_all = keys.iter().filter(|key| key.mutator != Block);
                not_all.cloned().collect()
            };
            assert!(of(&one).is_disjoint(&of(&other)), "{one:#?}");
        }
    }

    #[test]
    fn the_innermost_statement_counts() {
        let source = "fn f(a: u8) -> u8 {
            if a > 1 { b(c + 2); } else if d { e += 3; }
            for g in h { let i = |j| { k + 4 }; }
            match l { m if n > 5 => o + 6, _ => { p - 7 } }
        }";
        assert_eq!(
            statements(source, Arithmetic),
            ["b(c+2);", "k+4", "m if n>5=>o+6", "p-7"]
        );
        assert_eq!(statements(source, Condition)[..2], ["if a>1", "if d"]);
        assert_eq!(statements(source, Loop), ["for g in h"]);
        assert_eq!(statements(source, Block), ["fn f(a:u8)->u8"]);
    }

    #[test]
    fn changing_a_body_keeps_the_keys_of_the_header() {
        let tests = |source: &str| {
            let mut keys = keys(source);
            keys.retain(|key| key.mutator == Condition);
            keys
        };
        assert_eq!(
            tests("fn f() { if a { b() } else { c() } }"),
            tests("fn f() { if a { b(); d() } }")
        );
    }

    #[test]
    fn the_same_change_twice_is_counted() {
        let number_of = |source: &str| -> Vec<_> {
            let keys = keys(source).into_iter();
            let changes = keys.filter(|key| key.replacement == "2");
            changes.map(|key| (key.occurrence, key.of)).collect()
        };
        assert_eq!(number_of("fn f() { a(1, 1); }"), [(1, 2), (2, 2)]);
        assert_eq!(number_of("fn f() { a(1); a(1); }"), [(1, 2), (2, 2)]);
        // Both are `Cart::total`, as with `From<A>` and `From<B>`.
        let twice =
            "impl A for Cart { fn total() { a(1) } } impl B for Cart { fn total() { a(1) } }";
        assert_eq!(number_of(twice), [(1, 2), (2, 2)]);
        let apart = "impl A { fn b() { a(1) } } impl C { fn b() { a(1) } }";
        assert_eq!(number_of(apart), [(1, 1), (1, 1)]);
    }

    #[test]
    fn every_mutant_has_a_statement() {
        let source = "trait A { fn a() -> u8 { 1 } }
            fn f() -> bool { let _ = a(); let Some(b) = c(1) else { d(2) }; static E: u8 = 1;
            println!(\"{}\", 1 + 2); x.y(|| z + 1)?; unsafe { g[1] = !h }; a < b }";
        for key in keys(source) {
            assert!(!key.statement.is_empty(), "{key:?}");
        }
    }

    #[test]
    fn keys_are_unique_in_real_files() {
        for source in [
            include_str!("find.rs"),
            include_str!("find/values.rs"),
            include_str!("../process.rs"),
        ] {
            // `keys` checks that they are.
            keys(source);
        }
    }
}
