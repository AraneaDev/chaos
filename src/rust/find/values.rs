//! What can take the place of a value of some type. The same as what cargo-mutants documents, so
//! that a test that notices its changes notices these.

use super::*;

/// For a type that nothing is known about. It does not compile where there is none.
pub(super) const DEFAULT: &str = "Default::default()";

/// A `&Path`, which has no default.
const EMPTY_PATH: &str = "\"\".as_ref()";

/// How many values a type gets at most, and how many combinations of its parts are made. Above it
/// only one part differs at a time.
const MAX_VALUES: usize = 64;

/// How many types inside each other get values of their own.
const MAX_NESTED: usize = 16;

/// The values for a type, an empty one first.
pub(super) struct Values {
    /// None when nothing can be made up.
    pub texts: Vec<String>,
    /// Whether there are more of them.
    pub cut: bool,
}

/// Ways to write the same empty value, so that none of them takes the place of another.
const SAME: [&[&str]; 2] = [
    &[
        "String::new()",
        "String::default()",
        "\"\".to_string()",
        "\"\".to_owned()",
        "\"\".into()",
        "String::from(\"\")",
    ],
    &["Vec::new()", "Vec::default()", "vec![]"],
];

/// `Default::default()`, `A::default()` and nothing around it.
fn is_default(text: &str) -> bool {
    let path = text
        .strip_suffix("()")
        .filter(|path| path.ends_with("default"));
    let path = path.and_then(|path| parse_str::<ExprPath>(path).ok());
    path.is_some_and(|node| node.path.segments.len() > 1 && name_of(&node.path) == "default")
}

/// Whether two values are the same as far as their text shows.
pub(super) fn is_same(one: &str, other: &str) -> bool {
    let without_blanks = |text: &str| text.replace(' ', "");
    let (short, short_other) = (without_blanks(one), without_blanks(other));
    short == short_other
        || is_default(one) && is_default(other)
        || (SAME.iter()).any(|same| same.contains(&&*short) && same.contains(&&*short_other))
}

pub(super) fn of_return(output: &ReturnType) -> Values {
    let mut maker = Maker {
        nested: 0,
        cut: false,
    };
    let texts = match output {
        ReturnType::Default => texts(&["()"]),
        ReturnType::Type(_, ty) => maker.of(ty),
    };
    Values {
        texts,
        cut: maker.cut,
    }
}

pub(super) fn is_unit(output: &ReturnType) -> bool {
    match output {
        ReturnType::Default => true,
        ReturnType::Type(_, ty) => matches!(&**ty, Type::Tuple(tuple) if tuple.elems.is_empty()),
    }
}

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// `values` with something around each of them.
fn each(values: &[String], around: impl Fn(&str) -> String) -> Vec<String> {
    values.iter().map(|value| around(value)).collect()
}

/// Goes down into a type.
struct Maker {
    nested: usize,
    cut: bool,
}

impl Maker {
    fn of(&mut self, ty: &Type) -> Vec<String> {
        if self.nested == MAX_NESTED {
            self.cut = true;
            return texts(&[DEFAULT]);
        }
        self.nested += 1;
        let mut values = self.made_up(ty);
        self.nested -= 1;
        // What is left has the first values of what is inside.
        self.cut |= values.len() > MAX_VALUES;
        values.truncate(MAX_VALUES);
        values
    }

    fn made_up(&mut self, ty: &Type) -> Vec<String> {
        match ty {
            Type::Paren(node) => self.of(&node.elem),
            Type::Group(node) => self.of(&node.elem),
            Type::Tuple(node) if node.elems.is_empty() => texts(&["()"]),
            Type::Tuple(node) => {
                let parts: Vec<_> = node.elems.iter().map(|part| self.of(part)).collect();
                let comma = if parts.len() == 1 { "," } else { "" };
                (self.combinations(&parts).iter())
                    .map(|parts| format!("({}{comma})", parts.join(", ")))
                    .collect()
            }
            Type::Array(node) => each(&self.of(&node.elem), |value| {
                let length = tokens_of(&node.len);
                if is_plain(value) {
                    format!("[{value}; {length}]")
                } else {
                    // The other form copies the value, which not every type can.
                    format!("::core::array::from_fn(|_| {value})")
                }
            }),
            Type::Reference(node) => self.of_reference(node),
            Type::ImplTrait(node) => match item_of_iterator(&node.bounds) {
                Some(item) => {
                    let mut values = texts(&["::core::iter::empty()"]);
                    values.extend(each(&self.of(item), |value| {
                        format!("::core::iter::once({value})")
                    }));
                    values
                }
                None => Vec::new(),
            },
            Type::Path(node) => self.of_path(node),
            // Without a size, or never there at all.
            Type::Never(_) | Type::TraitObject(_) | Type::Slice(_) => Vec::new(),
            _ => texts(&[DEFAULT]),
        }
    }

    fn of_reference(&mut self, node: &TypeReference) -> Vec<String> {
        match &*node.elem {
            ty if node.mutability.is_some() && is_named(ty, "str") => {
                texts(&["String::new().leak()", "\"xyzzy\".to_string().leak()"])
            }
            ty => self.borrowed(ty),
        }
    }

    /// References to a value of this type.
    fn borrowed(&mut self, ty: &Type) -> Vec<String> {
        if let Some(values) = self.of_unsized(ty) {
            return values;
        }
        let mut values = each(&self.of(ty), |value| {
            format!("Box::leak(Box::new({value}))")
        });
        // The one of `std` has no size and no default, one of the project can have both.
        if last_name(ty).is_some_and(|name| name == "Path") {
            values.push(EMPTY_PATH.to_string());
        }
        values
    }

    /// References to a text or a list, which have no size of their own.
    fn of_unsized(&mut self, ty: &Type) -> Option<Vec<String>> {
        match ty {
            Type::Slice(slice) => Some(each(&self.of_list(&slice.elem), |value| {
                format!("Vec::leak({value})")
            })),
            ty if is_named(ty, "str") => Some(texts(&["\"\"", "\"xyzzy\""])),
            ty if last_name(ty).is_some_and(|name| name == "OsStr" || name == "CStr") => {
                Some(texts(&[DEFAULT]))
            }
            _ => None,
        }
    }

    /// A `Vec`: an empty one and one with a single item.
    fn of_list(&mut self, item: &Type) -> Vec<String> {
        let mut values = texts(&["Vec::new()"]);
        values.extend(each(&self.of(item), |value| format!("vec![{value}]")));
        values
    }

    fn of_path(&mut self, node: &TypePath) -> Vec<String> {
        if node.qself.is_some() {
            return texts(&[DEFAULT]);
        }
        let types = types_in(&node.path);
        let name = name_of(&node.path);
        let path = || path_before_types(&node.path);
        match (name.as_str(), types.as_slice()) {
            ("bool", []) => texts(&["false", "true"]),
            ("i8" | "i16" | "i32" | "i64" | "i128" | "isize", []) => texts(&["0", "1", "-1"]),
            ("u8" | "u16" | "u32" | "u64" | "u128" | "usize", []) => texts(&["0", "1"]),
            ("f32" | "f64", []) => texts(&["0.0", "1.0", "-1.0"]),
            ("String", []) => texts(&["String::new()", "\"xyzzy\".to_string()"]),
            // On its own it has no size.
            ("str", []) => Vec::new(),
            ("Option", [ty]) => {
                let mut values = texts(&["None"]);
                values.extend(each(&self.of(ty), |value| format!("Some({value})")));
                values
            }
            ("Result", [ty, ..]) => each(&self.of(ty), |value| format!("Ok({value})")),
            // Such as `fmt::Result`.
            ("Result", []) => texts(&["Ok(Default::default())"]),
            ("Box" | "Rc" | "Arc", [ty]) if is_named(ty, "str") => {
                texts(&["\"\".into()", "\"xyzzy\".into()"])
            }
            ("Box" | "Rc" | "Arc", [Type::Slice(slice)]) => {
                each(&self.of_list(&slice.elem), |value| {
                    format!("{value}.into()")
                })
            }
            ("Box" | "Rc" | "Arc" | "Cell" | "RefCell" | "Mutex" | "RwLock", [ty]) => {
                each(&self.of(ty), |value| format!("{}::new({value})", path()))
            }
            ("Cow", [ty]) => self.of_cow(ty, &path()),
            ("Vec", [ty]) => self.of_list(ty),
            ("VecDeque" | "BinaryHeap" | "BTreeSet" | "HashSet" | "LinkedList", [ty]) => {
                of_collection(&path(), &self.of(ty))
            }
            ("HashMap" | "BTreeMap", [key, value]) => {
                let parts = [self.of(key), self.of(value)];
                let pairs = self.combinations(&parts);
                let pairs: Vec<_> = (pairs.iter())
                    .map(|pair| format!("({})", pair.join(", ")))
                    .collect();
                of_collection(&path(), &pairs)
            }
            // With a way to hash of its own.
            ("HashSet", [ty, _]) => {
                let mut values = texts(&[DEFAULT]);
                values.extend(each(&self.of(ty), collected));
                values
            }
            ("HashMap", [key, value, _]) => {
                let parts = [self.of(key), self.of(value)];
                let mut values = texts(&[DEFAULT]);
                values.extend(
                    (self.combinations(&parts).iter())
                        .map(|pair| collected(&format!("({})", pair.join(", ")))),
                );
                values
            }
            ("NonZero", [Type::Path(number)]) => non_zero(&name_of(&number.path), &path()),
            (name, []) if name.starts_with("NonZero") => {
                non_zero(&name["NonZero".len()..].to_lowercase(), &path())
            }
            // It can hold a value or many, and has one of these when it does.
            (_, [ty]) => {
                let mut values = texts(&[DEFAULT]);
                values.push(format!("{}::new()", path()));
                // With a text or a list in it, it is mostly made from a reference to one.
                for value in self.of_unsized(ty).unwrap_or_else(|| self.of(ty)) {
                    values.push(collected(&value));
                    values.push(format!("{}::new({value})", path()));
                    values.push(format!("{}::from({value})", path()));
                }
                values
            }
            _ => texts(&[DEFAULT]),
        }
    }

    fn of_cow(&mut self, ty: &Type, path: &str) -> Vec<String> {
        let boxed_default = format!("Box::leak(Box::new({DEFAULT}))");
        let mut values = Vec::new();
        for value in self.borrowed(ty) {
            values.push(format!("{path}::Borrowed({value})"));
            // What `to_owned` is on needs a type of its own, which these do not have.
            if value == DEFAULT || value == boxed_default {
                values.push(format!("{path}::Owned({DEFAULT})"));
            } else if value != EMPTY_PATH {
                values.push(format!("{path}::Owned({value}.to_owned())"));
            }
        }
        values
    }

    /// Every value of each part with every one of the others, or when that is too much one part at a
    /// time, next to the first value of the others.
    fn combinations(&mut self, parts: &[Vec<String>]) -> Vec<Vec<String>> {
        let count = (parts.iter()).try_fold(1usize, |count, part| count.checked_mul(part.len()));
        if count == Some(0) {
            return Vec::new();
        }
        if count.is_some_and(|count| count <= MAX_VALUES) {
            return parts.iter().fold(vec![Vec::new()], |rows, part| {
                rows.iter()
                    .flat_map(|row| {
                        part.iter().map(|value| {
                            let mut row = row.clone();
                            row.push(value.clone());
                            row
                        })
                    })
                    .collect()
            });
        }
        self.cut = true;
        let first: Vec<String> = parts.iter().map(|part| part[0].clone()).collect();
        let mut rows = vec![first.clone()];
        for (index, part) in parts.iter().enumerate() {
            for value in &part[1..] {
                if rows.len() == MAX_VALUES {
                    return rows;
                }
                let mut row = first.clone();
                row[index] = value.clone();
                rows.push(row);
            }
        }
        rows
    }
}

/// Whether a value can be copied: a number, a text or `true`.
fn is_plain(value: &str) -> bool {
    !value.contains(['(', '[', ':', '.']) || value.parse::<f64>().is_ok()
}

fn tokens_of(it: &impl quote::ToTokens) -> String {
    it.to_token_stream().to_string()
}

fn is_named(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Path(node) if node.path.is_ident(name))
}

fn last_name(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(node) => Some(name_of(&node.path)),
        _ => None,
    }
}

fn item_of_iterator<'a>(bounds: impl IntoIterator<Item = &'a TypeParamBound>) -> Option<&'a Type> {
    bounds.into_iter().find_map(|bound| {
        let TypeParamBound::Trait(bound) = bound else {
            return None;
        };
        let last = bound.path.segments.last()?;
        let PathArguments::AngleBracketed(arguments) = &last.arguments else {
            return None;
        };
        if last.ident != "Iterator" {
            return None;
        }
        arguments.args.iter().find_map(|argument| match argument {
            GenericArgument::AssocType(item) if item.ident == "Item" => Some(&item.ty),
            _ => None,
        })
    })
}

/// The types between the `<` and the `>` at the end of a path.
fn types_in(path: &Path) -> Vec<&Type> {
    let Some(PathArguments::AngleBracketed(list)) =
        path.segments.last().map(|last| &last.arguments)
    else {
        return Vec::new();
    };
    (list.args.iter())
        .filter_map(|argument| match argument {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect()
}

/// A path as it is written, without the types at its end.
fn path_before_types(path: &Path) -> String {
    let mut text = String::new();
    if path.leading_colon.is_some() {
        text.push_str("::");
    }
    let last = path.segments.len().saturating_sub(1);
    for segment in path.segments.iter().take(last) {
        text.push_str(&tokens_of(segment).replace(' ', ""));
        text.push_str("::");
    }
    // Types in the middle need a `::` in an expression.
    text.replace("::<", "<").replace('<', "::<") + &name_of(path)
}

fn collected(value: &str) -> String {
    format!("::core::iter::once({value}).collect()")
}

fn of_collection(path: &str, items: &[String]) -> Vec<String> {
    let mut values = vec![format!("{path}::new()")];
    values.extend(each(items, |value| format!("{path}::from([{value}])")));
    values
}

/// Not with `try_into`, which edition 2018 does not have at hand.
fn non_zero(number: &str, path: &str) -> Vec<String> {
    let one = |value: &str| format!("{path}::new({value}).unwrap()");
    match number.chars().next() {
        Some('i') => vec![one("1"), one("-1")],
        Some('u') => vec![one("1")],
        _ => texts(&[DEFAULT]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(ty: &str) -> Vec<String> {
        of_return(&parse_str(&format!("-> {ty}")).unwrap()).texts
    }

    #[test]
    fn each_type_has_its_values() {
        for (ty, expected) in [
            ("()", vec!["()"]),
            ("bool", vec!["false", "true"]),
            ("i8", vec!["0", "1", "-1"]),
            ("(usize)", vec!["0", "1"]),
            ("f32", vec!["0.0", "1.0", "-1.0"]),
            ("String", vec!["String::new()", "\"xyzzy\".to_string()"]),
            ("&'static str", vec!["\"\"", "\"xyzzy\""]),
            (
                "&mut str",
                vec!["String::new().leak()", "\"xyzzy\".to_string().leak()"],
            ),
            ("Option<A>", vec!["None", "Some(Default::default())"]),
            (
                "io::Result<Option<bool>>",
                vec!["Ok(None)", "Ok(Some(false))", "Ok(Some(true))"],
            ),
            ("Result<(), A>", vec!["Ok(())"]),
            ("fmt::Result", vec!["Ok(Default::default())"]),
            ("Box<u8>", vec!["Box::new(0)", "Box::new(1)"]),
            (
                "std::rc::Rc<A>",
                vec!["std::rc::Rc::new(Default::default())"],
            ),
            ("Arc<str>", vec!["\"\".into()", "\"xyzzy\".into()"]),
            (
                "Box<[u8]>",
                vec!["Vec::new().into()", "vec![0].into()", "vec![1].into()"],
            ),
            (
                "Cow<'_, str>",
                vec![
                    "Cow::Borrowed(\"\")",
                    "Cow::Owned(\"\".to_owned())",
                    "Cow::Borrowed(\"xyzzy\")",
                    "Cow::Owned(\"xyzzy\".to_owned())",
                ],
            ),
            ("Vec<bool>", vec!["Vec::new()", "vec![false]", "vec![true]"]),
            (
                "c::HashSet<u8>",
                vec![
                    "c::HashSet::new()",
                    "c::HashSet::from([0])",
                    "c::HashSet::from([1])",
                ],
            ),
            (
                "BTreeMap<u8, ()>",
                vec![
                    "BTreeMap::new()",
                    "BTreeMap::from([(0, ())])",
                    "BTreeMap::from([(1, ())])",
                ],
            ),
            (
                "HashSet<A, B>",
                vec![
                    "Default::default()",
                    "::core::iter::once(Default::default()).collect()",
                ],
            ),
            (
                "&[A]",
                vec![
                    "Vec::leak(Vec::new())",
                    "Vec::leak(vec![Default::default()])",
                ],
            ),
            (
                "impl Iterator<Item = u8> + 'a",
                vec![
                    "::core::iter::empty()",
                    "::core::iter::once(0)",
                    "::core::iter::once(1)",
                ],
            ),
            ("[u8; 2]", vec!["[0; 2]", "[1; 2]"]),
            (
                "[A; N]",
                vec!["::core::array::from_fn(|_| Default::default())"],
            ),
            ("(u8,)", vec!["(0,)", "(1,)"]),
            ("(bool, A, u8)", {
                vec![
                    "(false, Default::default(), 0)",
                    "(false, Default::default(), 1)",
                    "(true, Default::default(), 0)",
                    "(true, Default::default(), 1)",
                ]
            }),
            ("NonZeroU8", vec!["NonZeroU8::new(1).unwrap()"]),
            (
                "num::NonZero<i8>",
                vec![
                    "num::NonZero::new(1).unwrap()",
                    "num::NonZero::new(-1).unwrap()",
                ],
            ),
            (
                "&u8",
                vec!["Box::leak(Box::new(0))", "Box::leak(Box::new(1))"],
            ),
            ("&mut A", vec!["Box::leak(Box::new(Default::default()))"]),
            ("A", vec![DEFAULT]),
            ("A<B, C>", vec![DEFAULT]),
            ("<A as B>::C", vec![DEFAULT]),
            (
                "b::Shared<'a, str>",
                vec![
                    DEFAULT,
                    "b::Shared::new()",
                    "::core::iter::once(\"\").collect()",
                    "b::Shared::new(\"\")",
                    "b::Shared::from(\"\")",
                    "::core::iter::once(\"xyzzy\").collect()",
                    "b::Shared::new(\"xyzzy\")",
                    "b::Shared::from(\"xyzzy\")",
                ],
            ),
            (
                "Shared<[A]>",
                vec![
                    DEFAULT,
                    "Shared::new()",
                    "::core::iter::once(Vec::leak(Vec::new())).collect()",
                    "Shared::new(Vec::leak(Vec::new()))",
                    "Shared::from(Vec::leak(Vec::new()))",
                    "::core::iter::once(Vec::leak(vec![Default::default()])).collect()",
                    "Shared::new(Vec::leak(vec![Default::default()]))",
                    "Shared::from(Vec::leak(vec![Default::default()]))",
                ],
            ),
            ("Shared<dyn A>", vec![DEFAULT, "Shared::new()"]),
            // `&OsStr` has a default, and it cannot be in a `Box` that is made here.
            ("&'a OsStr", vec![DEFAULT]),
            (
                "Cow<'a, OsStr>",
                vec![
                    "Cow::Borrowed(Default::default())",
                    "Cow::Owned(Default::default())",
                ],
            ),
            (
                "Cow<'a, ffi::CStr>",
                vec![
                    "Cow::Borrowed(Default::default())",
                    "Cow::Owned(Default::default())",
                ],
            ),
            // `&Path` has none, and a type of the project can have the same name.
            (
                "&Path",
                vec!["Box::leak(Box::new(Default::default()))", "\"\".as_ref()"],
            ),
            (
                "Cow<'a, std::path::Path>",
                vec![
                    "Cow::Borrowed(Box::leak(Box::new(Default::default())))",
                    "Cow::Owned(Default::default())",
                    "Cow::Borrowed(\"\".as_ref())",
                ],
            ),
            (
                "Cow<'a, A>",
                vec![
                    "Cow::Borrowed(Box::leak(Box::new(Default::default())))",
                    "Cow::Owned(Default::default())",
                ],
            ),
            (
                "Cow<'a, [A]>",
                vec![
                    "Cow::Borrowed(Vec::leak(Vec::new()))",
                    "Cow::Owned(Vec::leak(Vec::new()).to_owned())",
                    "Cow::Borrowed(Vec::leak(vec![Default::default()]))",
                    "Cow::Owned(Vec::leak(vec![Default::default()]).to_owned())",
                ],
            ),
            (
                "SmallVec<B>",
                vec![
                    DEFAULT,
                    "SmallVec::new()",
                    "::core::iter::once(Default::default()).collect()",
                    "SmallVec::new(Default::default())",
                    "SmallVec::from(Default::default())",
                ],
            ),
        ] {
            assert_eq!(values(ty), expected, "{ty}");
        }
    }

    #[test]
    fn some_types_have_no_value() {
        for ty in ["!", "impl Fn()", "Box<dyn Fn()>", "(u8, impl A)", "&dyn A"] {
            assert!(values(ty).is_empty(), "{ty}");
        }
        assert_eq!(values("Option<impl A>"), ["None"]);
    }

    #[test]
    fn too_many_combinations_change_one_part_at_a_time() {
        assert_eq!(values("(u8, u8, u8, u8, u8, u8)").len(), 64);
        let many = values("(u8, u8, u8, u8, u8, u8, i8)");
        assert_eq!(many.len(), 1 + 6 + 2);
        assert_eq!(many[0], "(0, 0, 0, 0, 0, 0, 0)");
        assert_eq!(many[1], "(1, 0, 0, 0, 0, 0, 0)");
        assert_eq!(many[8], "(0, 0, 0, 0, 0, 0, -1)");
    }

    #[test]
    fn a_type_in_a_type_in_a_type_has_a_limit() {
        for depth in [4, 9, 11, 40, 5_000] {
            let ty = format!("{}B{}", "A<".repeat(depth), ">".repeat(depth));
            let all = on_stack(STACK_BYTES, || values(&ty)).unwrap();
            assert_eq!(all.len(), MAX_VALUES, "{depth}");
            assert_eq!(all[0], DEFAULT);
            assert_eq!(all[2], format!("::core::iter::once({DEFAULT}).collect()"));
        }
        let wide = format!("({})", "u8, ".repeat(3_000));
        assert_eq!(values(&wide).len(), MAX_VALUES);
        assert_eq!(values("Option<(u8, u8, u8, u8, u8, u8)>").len(), MAX_VALUES);
    }

    #[test]
    fn the_same_value_in_another_way_is_the_same() {
        assert!(is_same("vec![]", "Vec::new()"));
        assert!(is_same("\"\" . to_string()", "String::new()"));
        assert!(is_same("Foo::default()", DEFAULT));
        assert!(!is_same("vec![1]", "Vec::new()"));
        assert!(!is_same("a + Foo::default()", DEFAULT));
    }
}
