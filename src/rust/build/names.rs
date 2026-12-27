//! Which function of the file a constant needs. The compiler tells that at the place that calls the
//! function, also in another file, and gives its name.

use super::errors::Fault;
use crate::rust::instrument::Instrumented;
use crate::rust::parse::{STACK_BYTES, place_of, read};
use crate::stack::on_stack;
use std::collections::BTreeMap;
use syn::visit::{self, Visit};
use syn::{ImplItemFn, ItemFn, ItemImpl, Signature, Type};

/// A constant calls something that is not a `const fn`.
const NOT_CONST: &str = "E0015";

/// The `const` functions, by where that word is in the original source.
#[derive(Debug, Default)]
pub(super) struct ConstNames(BTreeMap<usize, Name>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Name {
    /// The type of the `impl` around it.
    owner: Option<String>,
    name: String,
}

/// By their place in `Instrumented::functions`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Needed {
    This(usize),
    /// Any of these can be meant.
    OneOf(Vec<usize>),
}

impl ConstNames {
    pub fn of(source: &str) -> ConstNames {
        let names = on_stack(STACK_BYTES, || {
            let mut reader = Reader::default();
            if let Ok(parsed) = read(source) {
                reader.visit_file(&parsed.file);
            }
            reader.names
        });
        ConstNames(names.unwrap_or_default())
    }

    /// `None` for another error, and when no function of the file lost its `const` to a switch and
    /// has this name.
    pub fn needed(&self, fault: &Fault, written: &Instrumented) -> Option<Needed> {
        if fault.code != NOT_CONST {
            return None;
        }
        let (owner, name) = called(&fault.message)?;
        let functions = written.functions.iter().enumerate();
        let same_name = functions.filter_map(|(index, function)| {
            let own = self.0.get(&function.const_at?)?;
            (own.name == name && !function.mutants.is_empty()).then_some((index, own))
        });
        let same_name: Vec<(usize, &Name)> = same_name.collect();
        let exact = same_name.iter().filter(|(_, own)| match &own.owner {
            Some(own) => owner.as_ref() == Some(own),
            // Then it is the module, when there is one.
            None => !owner
                .as_ref()
                .is_some_and(|o| o.starts_with(char::is_uppercase)),
        });
        let exact: Vec<usize> = exact.map(|(index, _)| *index).collect();
        match exact[..] {
            [index] => Some(Needed::This(index)),
            [] if same_name.is_empty() => None,
            [] => Some(Needed::OneOf(same_name.iter().map(|(at, _)| *at).collect())),
            _ => Some(Needed::OneOf(exact)),
        }
    }
}

/// `S` and `f` in "cannot call non-const method `S::<T>::f` in constants".
fn called(message: &str) -> Option<(Option<String>, String)> {
    let path = message.split('`').nth(1)?;
    let mut depth = 0;
    let mut plain = String::new();
    for sign in path.chars() {
        match sign {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => plain.push(sign),
            _ => {}
        }
    }
    let mut parts = plain.rsplit("::").filter(|part| !part.is_empty());
    let mut next = || Some(parts.next()?.trim_start_matches("r#").to_string());
    let name = next()?;
    Some((next(), name))
}

#[derive(Default)]
struct Reader {
    owner: Option<String>,
    names: BTreeMap<usize, Name>,
}

impl Reader {
    fn note(&mut self, signature: &Signature, owner: Option<String>) {
        if let Some(word) = &signature.constness {
            let name = signature.ident.to_string();
            let name = name.trim_start_matches("r#").to_string();
            self.names
                .insert(place_of(word.span).start, Name { owner, name });
        }
    }
}

impl<'ast> Visit<'ast> for Reader {
    fn visit_item_impl(&mut self, it: &'ast ItemImpl) {
        let mut own = &*it.self_ty;
        while let Type::Paren(syn::TypeParen { elem, .. })
        | Type::Group(syn::TypeGroup { elem, .. }) = own
        {
            own = elem;
        }
        let owner = match own {
            Type::Path(path) => path.path.segments.last(),
            _ => None,
        };
        let owner = owner.map(|part| part.ident.to_string());
        let around = std::mem::replace(&mut self.owner, owner);
        visit::visit_item_impl(self, it);
        self.owner = around;
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.note(&it.sig, self.owner.clone());
        visit::visit_impl_item_fn(self, it);
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.note(&it.sig, None);
        visit::visit_item_fn(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust::instrument::Function;

    #[test]
    fn the_name_of_a_called_function_is_found_in_every_form() {
        for (message, owner, name) in [
            ("cannot call non-const function `f` in constants", "", "f"),
            ("non-const function `a::b::f::<i32>` in statics", "b", "f"),
            ("non-const method `S::<a::T>::len` in constants", "S", "len"),
            (
                "associated function `<S as T>::new` in constants",
                "",
                "new",
            ),
            ("non-const function `r#in` in constants", "", "in"),
        ] {
            let owner = (!owner.is_empty()).then(|| owner.to_string());
            assert_eq!(called(message), Some((owner, name.to_string())));
        }
        assert_eq!(called("something else"), None);
    }

    #[test]
    fn the_type_tells_functions_of_the_same_name_apart() {
        let source = "impl A { const fn new() {} }\nimpl<T> x::B<T> { pub const fn new() {} }\n\
             const fn f() {}\nmod m { const fn f() {} impl C { fn new() {} const fn f() {} } }";
        let names = ConstNames::of(source);
        let places: Vec<usize> = source.match_indices("const").map(|(at, _)| at).collect();
        assert_eq!(names.0.keys().copied().collect::<Vec<_>>(), places);
        let functions = places.iter().map(|&at| Function {
            at: 0..1,
            const_at: Some(at),
            mutants: vec![1],
        });
        let mut written = Instrumented {
            source: String::new(),
            switched: vec![1],
            left_out: vec![],
            pieces: vec![],
            functions: functions.collect(),
            has_statics: false,
        };
        let needed = |written: &Instrumented, code: &str, path: &str| {
            let message = format!("cannot call non-const function `{path}` in constants");
            let fault = Fault {
                code: code.to_string(),
                message,
                ..Fault::default()
            };
            names.needed(&fault, written)
        };
        let call = |path| needed(&written, "E0015", path);
        assert_eq!(call("A::new"), Some(Needed::This(0)));
        assert_eq!(call("x::B::<i32>::new"), Some(Needed::This(1)));
        assert_eq!(call("Z::new"), Some(Needed::OneOf(vec![0, 1])));
        assert_eq!(call("m::f"), Some(Needed::OneOf(vec![2, 3])));
        assert_eq!(call("C::f"), Some(Needed::This(4)));
        assert_eq!(call("g"), None);
        assert_eq!(needed(&written, "E0308", "A::new"), None);
        // One that still is `const`.
        written.functions[0].mutants.clear();
        assert_eq!(
            needed(&written, "E0015", "A::new"),
            Some(Needed::OneOf(vec![1]))
        );
    }
}
