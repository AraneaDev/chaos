//! What can take the place of a value of some type. The same as what cargo-mutants documents, so
//! that a test that notices its changes notices these.

use super::*;

/// For a type that nothing is known about. It does not compile where there is none.
pub(super) const DEFAULT: &str = "Default::default()";

/// Above this many combinations only one part differs at a time.
const MAX_COMBINATIONS: usize = 64;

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

/// Whether two values are the same as far as their text shows.
pub(super) fn is_same(one: &str, other: &str) -> bool {
    let without_blanks = |text: &str| text.replace(' ', "");
    let (one, other) = (without_blanks(one), without_blanks(other));
    let is_default = |text: &str| text == DEFAULT || text.ends_with("::default()");
    one == other
        || is_default(&one) && is_default(&other)
        || (SAME.iter()).any(|same| same.contains(&&*one) && same.contains(&&*other))
}

/// The values for what a function gives back, an empty one first. None when nothing can be made
/// up.
pub(super) fn of_return(output: &ReturnType) -> Vec<String> {
    match output {
        ReturnType::Default => vec!["()".to_string()],
        ReturnType::Type(_, ty) => of(ty),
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

fn of(ty: &Type) -> Vec<String> {
    match ty {
        Type::Paren(node) => of(&node.elem),
        Type::Group(node) => of(&node.elem),
        Type::Tuple(node) if node.elems.is_empty() => texts(&["()"]),
        Type::Tuple(node) => {
            let parts: Vec<_> = node.elems.iter().map(of).collect();
            let comma = if parts.len() == 1 { "," } else { "" };
            (combinations(&parts).iter())
                .map(|parts| format!("({}{comma})", parts.join(", ")))
                .collect()
        }
        Type::Array(node) => each(&of(&node.elem), |value| {
            let length = tokens_of(&node.len);
            if is_plain(value) {
                format!("[{value}; {length}]")
            } else {
                // The other form copies the value, which not every type can.
                format!("::std::array::from_fn(|_| {value})")
            }
        }),
        Type::Reference(node) => of_reference(node),
        Type::ImplTrait(node) => match item_of_iterator(&node.bounds) {
            Some(item) => {
                let mut values = texts(&["::std::iter::empty()"]);
                values.extend(each(&of(item), |value| {
                    format!("::std::iter::once({value})")
                }));
                values
            }
            None => Vec::new(),
        },
        Type::Path(node) => of_path(node),
        // Without a size, or never there at all.
        Type::Never(_) | Type::TraitObject(_) | Type::Slice(_) => Vec::new(),
        _ => texts(&[DEFAULT]),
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

fn of_reference(node: &TypeReference) -> Vec<String> {
    match &*node.elem {
        ty if is_named(ty, "str") => {
            if node.mutability.is_some() {
                texts(&["String::new().leak()", "\"xyzzy\".to_string().leak()"])
            } else {
                texts(&["\"\"", "\"xyzzy\""])
            }
        }
        Type::Slice(slice) => each(&of_list(&slice.elem), |value| format!("Vec::leak({value})")),
        other => each(&of(other), |value| format!("Box::leak(Box::new({value}))")),
    }
}

/// A `Vec`: an empty one and one with a single item.
fn of_list(item: &Type) -> Vec<String> {
    let mut values = texts(&["Vec::new()"]);
    values.extend(each(&of(item), |value| format!("vec![{value}]")));
    values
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
    let mut path = path.clone();
    if let Some(last) = path.segments.last_mut() {
        last.arguments = PathArguments::None;
    }
    // Types in the middle need a `::` in an expression.
    let text = tokens_of(&path).replace(' ', "");
    text.replace("::<", "<").replace('<', "::<")
}

fn of_path(node: &TypePath) -> Vec<String> {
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
            values.extend(each(&of(ty), |value| format!("Some({value})")));
            values
        }
        ("Result", [ty, ..]) => each(&of(ty), |value| format!("Ok({value})")),
        // Such as `fmt::Result`.
        ("Result", []) => texts(&["Ok(Default::default())"]),
        ("Box" | "Rc" | "Arc", [ty]) if is_named(ty, "str") => {
            texts(&["\"\".into()", "\"xyzzy\".into()"])
        }
        ("Box" | "Rc" | "Arc", [Type::Slice(slice)]) => {
            each(&of_list(&slice.elem), |value| format!("{value}.into()"))
        }
        ("Box" | "Rc" | "Arc" | "Cell" | "RefCell" | "Mutex" | "RwLock", [ty]) => {
            each(&of(ty), |value| format!("{}::new({value})", path()))
        }
        ("Cow", [ty]) => of_cow(ty, &path()),
        ("Vec", [ty]) => of_list(ty),
        ("VecDeque" | "BinaryHeap" | "BTreeSet" | "HashSet" | "LinkedList", [ty]) => {
            of_collection(&path(), &of(ty))
        }
        ("HashMap" | "BTreeMap", [key, value]) => {
            let pairs = combinations(&[of(key), of(value)]);
            let pairs: Vec<_> = (pairs.iter())
                .map(|pair| format!("({})", pair.join(", ")))
                .collect();
            of_collection(&path(), &pairs)
        }
        // With a way to hash of its own.
        ("HashSet", [ty, _]) => {
            let mut values = texts(&[DEFAULT]);
            values.extend(each(&of(ty), collected));
            values
        }
        ("HashMap", [key, value, _]) => {
            let mut values = texts(&[DEFAULT]);
            values.extend(
                (combinations(&[of(key), of(value)]).iter())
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
            for value in of(ty) {
                values.push(collected(&value));
                values.push(format!("{}::new({value})", path()));
                values.push(format!("{}::from({value})", path()));
            }
            values
        }
        _ => texts(&[DEFAULT]),
    }
}

fn collected(value: &str) -> String {
    format!("::std::iter::once({value}).collect()")
}

fn of_collection(path: &str, items: &[String]) -> Vec<String> {
    let mut values = vec![format!("{path}::new()")];
    values.extend(each(items, |value| format!("{path}::from([{value}])")));
    values
}

fn of_cow(ty: &Type, path: &str) -> Vec<String> {
    let borrowed = match ty {
        ty if is_named(ty, "str") => texts(&["\"\"", "\"xyzzy\""]),
        Type::Slice(slice) => each(&of_list(&slice.elem), |value| format!("Vec::leak({value})")),
        other => each(&of(other), |value| format!("Box::leak(Box::new({value}))")),
    };
    (borrowed.iter())
        .flat_map(|value| {
            [
                format!("{path}::Borrowed({value})"),
                format!("{path}::Owned({value}.to_owned())"),
            ]
        })
        .collect()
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

/// Every value of each part with every one of the others, or when that is too much one part at a
/// time, next to the first value of the others.
fn combinations(parts: &[Vec<String>]) -> Vec<Vec<String>> {
    let count = (parts.iter()).try_fold(1usize, |count, part| count.checked_mul(part.len()));
    if count == Some(0) {
        return Vec::new();
    }
    if count.is_some_and(|count| count <= MAX_COMBINATIONS) {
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
    let first: Vec<String> = parts.iter().map(|part| part[0].clone()).collect();
    let mut rows = vec![first.clone()];
    for (index, part) in parts.iter().enumerate() {
        for value in &part[1..] {
            let mut row = first.clone();
            row[index] = value.clone();
            rows.push(row);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(ty: &str) -> Vec<String> {
        of(&parse_str(ty).unwrap())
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
                    "::std::iter::once(Default::default()).collect()",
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
                    "::std::iter::empty()",
                    "::std::iter::once(0)",
                    "::std::iter::once(1)",
                ],
            ),
            ("[u8; 2]", vec!["[0; 2]", "[1; 2]"]),
            (
                "[A; N]",
                vec!["::std::array::from_fn(|_| Default::default())"],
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
                "SmallVec<B>",
                vec![
                    DEFAULT,
                    "SmallVec::new()",
                    "::std::iter::once(Default::default()).collect()",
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
    fn the_same_value_in_another_way_is_the_same() {
        assert!(is_same("vec![]", "Vec::new()"));
        assert!(is_same("\"\" . to_string()", "String::new()"));
        assert!(is_same("Foo::default()", DEFAULT));
        assert!(!is_same("vec![1]", "Vec::new()"));
    }
}
