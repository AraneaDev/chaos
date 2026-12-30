//! Errors that prove by themselves that a change does not compile, whatever else is in the file.
//!
//! Such a change returns a value at the start of a function, and the value is made of nothing that
//! the function has: no parameter, no closure, and nothing that can leave or wait there. All types in
//! it follow from its own code and from the type that the function returns, since a returned value is
//! always made to fit the type in the signature, however many others are returned. Another change
//! never touches a signature. So a type error in that code is there without the other changes too.
//!
//! - In a generic function the type has parameters, which the signature also sets.
//! - A closure returns a type that follows from all that it returns. The body of one is no function
//!   here, so a change of it never counts.
//! - With `impl Trait` the real type follows from all values that are returned, and an `async fn` is
//!   checked by way of such a type. Those never count.
//! - An attribute macro can write the function anew, such as with its body in a closure, and so can
//!   one of an `impl`, a `trait` or a `mod` around it. So all their attributes have to be of the
//!   language. A function in the call of a macro never counts.
//! - Whether a type can go to another thread can follow from the body of another function, so only
//!   the bounds that this kind of code asks for count.

use super::errors::Fault;
use crate::mutant::{Mutant, Place};
use crate::rust::instrument::Piece;
use crate::rust::parse::{STACK_BYTES, place_of, read};
use crate::stack::on_stack;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, FnArg, ImplItem, ImplItemFn, Item, ItemFn, Pat, Signature, TraitItem,
    TraitItemFn,
};

/// Attributes that leave the code as it is. The compiler refuses another one with such a name.
/// `cfg_attr` can give any attribute, so it is not here.
const OF_LANGUAGE: [&str; 16] = [
    "allow",
    "cfg",
    "cold",
    "deny",
    "deprecated",
    "doc",
    "expect",
    "export_name",
    "forbid",
    "inline",
    "link_section",
    "must_use",
    "no_mangle",
    "target_feature",
    "track_caller",
    "warn",
];

/// A wrong type, a wrong number of arguments, and names that are not there.
const OF_TYPES: [&str; 7] = [
    "E0061", "E0308", "E0423", "E0425", "E0432", "E0433", "E0599",
];
const BOUND: &str = "E0277";
/// Parts of the message for a bound that new code asks for: of `Default`, `From` and `collect`.
const BOUNDS: [&str; 3] = [": Default`", ": From<", "cannot be built from"];

/// The changes whose own type error is a proof.
pub(super) fn closed(source: &str, mutants: &[Mutant]) -> BTreeSet<u32> {
    let bodies = reader_of(source).bodies;
    let closed = mutants.iter().filter(|m| {
        let names = bodies.get(&(m.span.start, m.span.end));
        let code = m.code().parse::<TokenStream>();
        matches!(m.place, Place::FunctionBody { .. })
            && names.is_some_and(|names| code.is_ok_and(|code| needs_nothing(code, names)))
    });
    closed.map(|m| m.id).collect()
}

/// The change that the error proves wrong.
pub(super) fn proven(fault: &Fault, pieces: &[Piece], closed: &BTreeSet<u32>) -> Option<u32> {
    let is_bound = || BOUNDS.iter().any(|part| fault.message.contains(part));
    let is_of_types = OF_TYPES.contains(&fault.code.as_str());
    if !is_of_types && !(fault.code == BOUND && is_bound()) {
        return None;
    }
    let named: Vec<u32> = fault.in_new_code(pieces).into_iter().collect();
    match named[..] {
        [id] if closed.contains(&id) && fault.is_only_in(id, pieces) => Some(id),
        _ => None,
    }
}

fn needs_nothing(code: TokenStream, names: &BTreeSet<String>) -> bool {
    code.into_iter().all(|token| match token {
        TokenTree::Group(group) => needs_nothing(group.stream(), names),
        TokenTree::Ident(word) => {
            let word = word.to_string();
            !names.contains(&word) && !["self", "return", "await", "async"].contains(&&*word)
        }
        TokenTree::Punct(sign) => !['|', '?'].contains(&sign.as_char()),
        TokenTree::Literal(_) => true,
    })
}

/// The changes whose types can be seen in another function: behind an `impl` in the output, in what
/// an `async fn` waits with, or in a constant. An unknown attribute can make any of these. Not those of
/// a pattern: the edit changes no type. Their guard can, when it holds a value while an `async fn`
/// waits, but that is found as an error of the guard, for all changes of the pattern at once.
pub(super) fn leaking(source: &str, mutants: &[Mutant]) -> BTreeSet<u32> {
    let reader = reader_of(source);
    let has_type = |m: &&Mutant| !matches!(m.place, Place::Pattern { .. });
    let leaking = mutants.iter().filter(has_type).filter(|m| {
        let around = (reader.leaks.iter())
            .filter(|((start, end), _)| *start <= m.span.start && m.span.end <= *end);
        let body = around.min_by_key(|((start, end), _)| end - start);
        body.is_none_or(|(_, leaks)| *leaks)
    });
    leaking.map(|m| m.id).collect()
}

fn reader_of(source: &str) -> Reader {
    let reader = on_stack(STACK_BYTES, || {
        let mut reader = Reader::default();
        if let Ok(parsed) = read(source) {
            reader.visit_file(&parsed.file);
        }
        reader
    });
    reader.unwrap_or_default()
}

/// By the place of the body, with its brackets.
#[derive(Default)]
struct Reader {
    /// The names of the parameters, of those that `closed` can say something of.
    bodies: BTreeMap<(usize, usize), BTreeSet<String>>,
    /// Of every function, as `leaking` means it.
    leaks: BTreeMap<(usize, usize), bool>,
    /// In something that an attribute can write anew.
    is_unknown: bool,
}

impl Reader {
    /// Reads what has these attributes, `None` when they are not looked at.
    fn inside(&mut self, attributes: Option<&[Attribute]>, read: impl FnOnce(&mut Self)) {
        let is_plain = attributes.is_some_and(|all| all.iter().all(is_of_language));
        let around = self.is_unknown;
        self.is_unknown |= !is_plain;
        read(self);
        self.is_unknown = around;
    }

    fn note(&mut self, signature: &Signature, body: &Block) {
        let output = signature.output.to_token_stream();
        let place = place_of(body.brace_token.span.join());
        let place = (place.start, place.end);
        let is_hidden = self.is_unknown || signature.asyncness.is_some() || !is_plain_type(output);
        let leaks = is_hidden || signature.constness.is_some();
        self.leaks.insert(place, leaks);
        if is_hidden {
            return;
        }
        let mut names = Names::default();
        for input in &signature.inputs {
            if let FnArg::Typed(input) = input {
                names.visit_pat(&input.pat);
            }
        }
        self.bodies.insert(place, names.0);
    }
}

fn is_of_language(attribute: &Attribute) -> bool {
    let name = attribute.path().get_ident();
    name.is_some_and(|name| OF_LANGUAGE.iter().any(|known| name == known))
}

/// Without `impl`, and without a macro that could have one.
fn is_plain_type(ty: TokenStream) -> bool {
    ty.into_iter().all(|token| match token {
        TokenTree::Group(group) => is_plain_type(group.stream()),
        TokenTree::Ident(word) => word != "impl",
        TokenTree::Punct(sign) => sign.as_char() != '!',
        TokenTree::Literal(_) => true,
    })
}

impl<'ast> Visit<'ast> for Reader {
    fn visit_item(&mut self, it: &'ast Item) {
        let attributes = match it {
            Item::Const(it) => Some(&it.attrs),
            Item::Fn(it) => Some(&it.attrs),
            Item::Impl(it) => Some(&it.attrs),
            Item::Mod(it) => Some(&it.attrs),
            Item::Static(it) => Some(&it.attrs),
            Item::Trait(it) => Some(&it.attrs),
            _ => None,
        };
        self.inside(attributes.map(Vec::as_slice), |this| {
            visit::visit_item(this, it)
        });
    }

    fn visit_impl_item(&mut self, it: &'ast ImplItem) {
        let attributes = match it {
            ImplItem::Const(it) => Some(&it.attrs),
            ImplItem::Fn(it) => Some(&it.attrs),
            _ => None,
        };
        self.inside(attributes.map(Vec::as_slice), |this| {
            visit::visit_impl_item(this, it)
        });
    }

    fn visit_trait_item(&mut self, it: &'ast TraitItem) {
        let attributes = match it {
            TraitItem::Const(it) => Some(&it.attrs),
            TraitItem::Fn(it) => Some(&it.attrs),
            _ => None,
        };
        self.inside(attributes.map(Vec::as_slice), |this| {
            visit::visit_trait_item(this, it)
        });
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.note(&it.sig, &it.block);
        visit::visit_item_fn(self, it);
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.note(&it.sig, &it.block);
        visit::visit_impl_item_fn(self, it);
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        if let Some(body) = &it.default {
            self.note(&it.sig, body);
        }
        visit::visit_trait_item_fn(self, it);
    }
}

#[derive(Default)]
struct Names(BTreeSet<String>);

impl<'ast> Visit<'ast> for Names {
    fn visit_pat(&mut self, it: &'ast Pat) {
        if let Pat::Ident(name) = it {
            self.0.insert(name.ident.to_string());
        }
        visit::visit_pat(self, it);
    }

    /// In `S { a }`.
    fn visit_field_pat(&mut self, it: &'ast syn::FieldPat) {
        self.visit_pat(&it.pat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::FindOptions;
    use crate::rust::find::find_mutants;

    fn counts(source: &str) -> Vec<String> {
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        let closed = closed(source, &found.mutants);
        let closed = found.mutants.iter().filter(|m| closed.contains(&m.id));
        closed.map(|m| m.code().to_string()).collect()
    }

    #[test]
    fn only_a_value_that_is_returned_from_a_plain_function_counts() {
        assert!(!counts("fn f() -> N { N::of(1) }").is_empty());
        assert!(!counts("impl<T> S<T> { fn f(&self) -> Option<T> { self.g(1) } }").is_empty());
        assert!(!counts("trait T { fn f(&self) -> N { N::of(1) } }").is_empty());
        for source in [
            "async fn f() -> N { N::of(1) }",
            "fn f() -> impl Iterator<Item = N> { g(1) }",
            "fn f() -> Box<impl Copy> { g(1) }",
            "fn f() -> ty!() { g(1) }",
            "fn f() { let g = || -> N { N::of(1) }; h(g); }",
        ] {
            let all = counts(source);
            // An empty body has nothing that can be wrong.
            assert!(all.iter().all(|code| code == "{}"), "{source}: {all:?}");
        }
    }

    #[test]
    fn an_attribute_that_is_not_of_the_language_can_write_the_function_anew() {
        let function = "fn f(a: u8) -> N { N::of(1) }";
        let around = [
            ("", ""),
            ("impl S {", "}"),
            ("trait T {", "}"),
            ("mod m {", "}"),
            ("mod m { impl S {", "} }"),
            ("fn g() {", "}"),
            ("const _: () = {", "};"),
        ];
        for (open, close) in around {
            for known in ["#[inline]", "/// Text.\n#[must_use = \"it\"] #[cfg(unix)]"] {
                let source = format!("{known} {open} {known} {function} {close}");
                assert!(!counts(&source).is_empty(), "{source}");
            }
            for unknown in [
                "#[context]",
                "#[m::inline]",
                "#[inline] #[cfg_attr(unix, inline)]",
            ] {
                for source in [
                    format!("{unknown} {open} {function} {close}"),
                    format!("{open} {unknown} {function} {close}"),
                ] {
                    let all = counts(&source);
                    assert!(all.iter().all(|code| code == "{}"), "{source}: {all:?}");
                }
            }
        }
        // It holds for what is behind it no more.
        let source = format!("#[context] mod m {{}} {function}");
        assert!(!counts(&source).is_empty());
        assert!(counts(&format!("wrap! {{ {function} }}")).is_empty());
    }

    #[test]
    fn code_with_something_of_the_function_does_not_count() {
        let names: BTreeSet<String> = ["a".to_string()].into();
        let is_closed = |code: &str| needs_nothing(code.parse().unwrap(), &names);
        for code in [
            "{ Ok(1) }",
            "{ vec![Default::default()] }",
            "{ A::new(b, \"a\") }",
        ] {
            assert!(is_closed(code), "{code}");
        }
        for code in [
            "{ a }",
            "{ vec![(a, 1)] }",
            "{ self }",
            "{ f(|_| 1) }",
            "{ g()? }",
        ] {
            assert!(!is_closed(code), "{code}");
        }
        let mut found = Names::default();
        let input: Pat = syn::parse_quote!((a, S { b, c: [d, ..] }));
        found.visit_pat(&input);
        assert_eq!(Vec::from_iter(found.0), ["a", "b", "d"]);
    }

    #[test]
    fn the_error_has_to_be_in_the_change_and_of_its_types() {
        let piece = |at, id| Piece {
            at,
            id,
            is_new_code: true,
        };
        let pieces = [piece(10..20, 1), piece(30..40, 2)];
        let proven = |code: &str, message: &str, main: (usize, usize), other: (usize, usize)| {
            let fault = Fault {
                code: code.to_string(),
                message: message.to_string(),
                main: vec![main],
                others: vec![other],
                ..Fault::default()
            };
            super::proven(&fault, &pieces, &[1].into())
        };
        assert_eq!(proven("E0308", "", (12, 14), (0, 5)), Some(1));
        let default = "the trait bound `N: Default` is not satisfied";
        assert_eq!(proven("E0277", default, (12, 14), (0, 5)), Some(1));
        let send = "`N` cannot be sent between threads safely";
        assert_eq!(proven("E0277", send, (12, 14), (0, 5)), None);
        assert_eq!(proven("E0382", "", (12, 14), (0, 5)), None);
        assert_eq!(proven("E0308", "", (0, 5), (12, 14)), None);
        assert_eq!(proven("E0308", "", (12, 14), (32, 34)), None);
        assert_eq!(proven("E0308", "", (32, 34), (0, 5)), None);
    }
}
