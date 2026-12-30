//! What does more than give a value: `covered` asks whether leaving a test out leaves out one of
//! these.

use super::conditions::is_act;
use super::*;

/// Functions of PHP that only give an answer. Not those that can load a class, which runs its file.
const HARMLESS: [&str; 75] = [
    "abs",
    "array_is_list",
    "array_key_exists",
    "array_key_first",
    "array_key_last",
    "array_keys",
    "array_slice",
    "array_values",
    "basename",
    "count",
    "ctype_alnum",
    "ctype_alpha",
    "ctype_digit",
    "ctype_lower",
    "ctype_space",
    "ctype_upper",
    "ctype_xdigit",
    "dirname",
    "explode",
    "file_exists",
    "function_exists",
    "get_debug_type",
    "gettype",
    "implode",
    "in_array",
    "intdiv",
    "is_a",
    "is_array",
    "is_bool",
    "is_dir",
    "is_file",
    "is_float",
    "is_int",
    "is_iterable",
    "is_link",
    "is_null",
    "is_numeric",
    "is_object",
    "is_readable",
    "is_resource",
    "is_scalar",
    "is_string",
    "is_writable",
    "lcfirst",
    "ltrim",
    "max",
    "mb_strlen",
    "mb_strpos",
    "mb_strtolower",
    "mb_strtoupper",
    "mb_substr",
    "min",
    "ord",
    "preg_match",
    "round",
    "rtrim",
    "sizeof",
    "sprintf",
    "str_contains",
    "str_ends_with",
    "str_starts_with",
    "strcasecmp",
    "strcmp",
    "stripos",
    "strlen",
    "strncmp",
    "strpos",
    "strrpos",
    "strstr",
    "strtolower",
    "strtoupper",
    "substr",
    "substr_count",
    "trim",
    "ucfirst",
];

/// These call what they are given, so that has to be written out.
const CALLS_BACK: [(&str, usize); 4] = [
    ("array_all", 1),
    ("array_any", 1),
    ("array_filter", 1),
    ("array_map", 0),
];

/// The code in a file that does more than give a value, in the order of the text. Reading a property
/// or a key is not in it, though that can run `__get` or `offsetGet`.
#[derive(Default)]
pub(super) struct Harmful(Vec<Span>);

impl Harmful {
    pub(super) fn is_in(&self, range: Span) -> bool {
        let first = self.0.partition_point(|it| it.start < range.start);
        (self.0[first..].iter())
            .take_while(|it| it.start < range.end)
            .any(|it| it.end <= range.end)
    }
}

impl Finder<'_> {
    pub(super) fn harmful_in(&self, program: &Program<'_>) -> Harmful {
        let mut found = Vec::new();
        self.collect_harmful(Node::Program(program), &mut found);
        found.sort_unstable_by_key(|range| range.start);
        Harmful(found)
    }

    /// Goes into functions as well: what they are given to can call them.
    fn collect_harmful(&self, node: Node<'_, '_>, found: &mut Vec<Span>) {
        // The one inside says which call it is.
        let is_harmful = match node {
            Node::Call(Call::Function(call)) => !self.is_harmless(call),
            Node::Clone(_) => true,
            _ => is_act(node),
        };
        if is_harmful {
            found.push(span_of(&node));
        }
        for child in node.children() {
            self.collect_harmful(child, found);
        }
    }

    /// With a variable for a match in it, it gives that a value.
    fn is_harmless(&self, call: &FunctionCall<'_>) -> bool {
        let Some(name) = self.global_name(call.function) else {
            return false;
        };
        let arguments = calls::in_order(&call.argument_list);
        if name == "preg_match" {
            return arguments.len() == 2 && call.argument_list.arguments.len() == 2;
        }
        let is_written_out = |at: usize| {
            matches!(
                arguments.get(at),
                Some(Expression::Closure(_) | Expression::ArrowFunction(_))
            )
        };
        HARMLESS.contains(&name.as_str())
            || (CALLS_BACK.iter()).any(|(known, at)| *known == name && is_written_out(*at))
    }
}
