//! Calls, and what is known of the functions of PHP: `call`, `chain`, `unwrap`, and what
//! `arithmetic`, `logic` and `regex` do with a function.

use super::*;

/// Functions that only free what PHP frees by itself, or that do nothing in most settings.
/// Infection leaves them alone as well.
const NO_TRACE: [&str; 9] = [
    "assert",
    "closedir",
    "curl_close",
    "curl_multi_close",
    "fclose",
    "mysqli_close",
    "mysqli_free_result",
    "openssl_free_key",
    "socket_close",
];

const ROUNDING: [&str; 3] = ["round", "floor", "ceil"];

/// Functions that become each other.
const PARTNERS: [(&str, &str); 2] = [("array_any", "array_all"), ("min", "max")];

fn partner(name: &str) -> Option<&'static str> {
    PARTNERS.iter().find_map(|(a, b)| match name {
        _ if name == *a => Some(*b),
        _ if name == *b => Some(*a),
        _ => None,
    })
}

/// Which arguments a function can be left out for.
enum WorksOn {
    One(usize),
    /// From the first number, without as many at the end as the second one.
    From(usize, usize),
}

fn works_on(name: &str) -> Option<WorksOn> {
    Some(match name {
        "array_change_key_case"
        | "array_chunk"
        | "array_column"
        | "array_diff"
        | "array_diff_assoc"
        | "array_diff_key"
        | "array_diff_uassoc"
        | "array_diff_ukey"
        | "array_filter"
        | "array_flip"
        | "array_keys"
        | "array_pad"
        | "array_reverse"
        | "array_slice"
        | "array_splice"
        | "array_udiff"
        | "array_udiff_assoc"
        | "array_udiff_uassoc"
        | "array_unique"
        | "array_values"
        | "lcfirst"
        | "ltrim"
        | "rtrim"
        | "str_repeat"
        | "strrev"
        | "str_shuffle"
        | "strtolower"
        | "strtoupper"
        | "substr"
        | "trim"
        | "ucfirst"
        | "ucwords" => WorksOn::One(0),
        "array_reduce" | "str_replace" | "str_ireplace" => WorksOn::One(2),
        "array_map" => WorksOn::From(1, 0),
        "array_combine"
        | "array_intersect"
        | "array_intersect_assoc"
        | "array_intersect_key"
        | "array_merge"
        | "array_merge_recursive"
        | "array_replace"
        | "array_replace_recursive" => WorksOn::From(0, 0),
        "array_intersect_uassoc"
        | "array_intersect_ukey"
        | "array_uintersect"
        | "array_uintersect_assoc" => WorksOn::From(0, 1),
        "array_uintersect_uassoc" => WorksOn::From(0, 2),
        _ => return None,
    })
}

/// The function that counts bytes in the place of one that counts characters, and how many
/// arguments it takes.
fn in_bytes(name: &str) -> Option<(&'static str, usize)> {
    Some(match name {
        "mb_chr" => ("chr", 1),
        "mb_ord" => ("ord", 1),
        "mb_parse_str" => ("parse_str", 2),
        "mb_send_mail" => ("mail", 5),
        "mb_str_split" => ("str_split", 2),
        "mb_strcut" | "mb_substr" => ("substr", 3),
        "mb_stripos" => ("stripos", 3),
        "mb_stristr" => ("stristr", 3),
        "mb_strlen" => ("strlen", 1),
        "mb_strpos" => ("strpos", 3),
        "mb_strrchr" => ("strrchr", 2),
        "mb_strripos" => ("strripos", 3),
        "mb_strrpos" => ("strrpos", 3),
        "mb_strstr" => ("strstr", 3),
        "mb_strtolower" => ("strtolower", 1),
        "mb_strtoupper" => ("strtoupper", 1),
        "mb_substr_count" => ("substr_count", 2),
        _ => return None,
    })
}

/// The same for `mb_convert_case`, by the name or the number of what it converts to.
fn case_in_bytes(mode: &str) -> Option<&'static str> {
    Some(match mode.trim_start_matches('\\') {
        "MB_CASE_UPPER" | "MB_CASE_UPPER_SIMPLE" | "0" | "4" => "strtoupper",
        "MB_CASE_LOWER"
        | "MB_CASE_LOWER_SIMPLE"
        | "MB_CASE_FOLD"
        | "MB_CASE_FOLD_SIMPLE"
        | "1"
        | "3"
        | "5"
        | "7" => "strtolower",
        "MB_CASE_TITLE" | "MB_CASE_TITLE_SIMPLE" | "2" | "6" => "ucwords",
        _ => return None,
    })
}

/// The operator that does with numbers what a function of BCMath does with texts.
fn on_numbers(name: &str) -> Option<&'static str> {
    Some(match name {
        "bcadd" => "+",
        "bcsub" => "-",
        "bcmul" => "*",
        "bcdiv" => "/",
        "bcmod" => "%",
        "bcpow" => "**",
        "bccomp" => "<=>",
        _ => return None,
    })
}

/// The arguments up to the first one with a name or with dots.
pub(super) fn in_order<'b, 'a>(list: &'b ArgumentList<'a>) -> Vec<&'b Expression<'a>> {
    (list.arguments.iter())
        .map_while(|argument| match argument {
            Argument::Positional(argument) if argument.ellipsis.is_none() => Some(argument.value),
            _ => None,
        })
        .collect()
}

impl<'t> Finder<'t> {
    /// The name in lower case when this is a function of PHP itself.
    pub(super) fn global_name(&self, function: &Expression<'_>) -> Option<String> {
        let Expression::Identifier(name) = function else {
            return None;
        };
        let text = String::from_utf8_lossy(name.value()).to_ascii_lowercase();
        match name {
            Identifier::Local(_) => (!self.own_functions.contains(&text)).then_some(text),
            Identifier::Qualified(_) => None,
            Identifier::FullyQualified(_) => {
                let bare = text.trim_start_matches('\\');
                (!bare.contains('\\')).then(|| bare.to_string())
            }
        }
    }

    /// How to write the name of another function of PHP in the place of this one.
    fn named_as(&self, function: &Expression<'_>, other: &str) -> String {
        let marked = self.text(span_of(function)).starts_with('\\');
        if marked || self.own_functions.contains(other) {
            format!("\\{other}")
        } else {
            other.to_string()
        }
    }

    /// A statement that is only a call or a `throw` goes away, also with `@` or `(void)`.
    pub(super) fn removed(&mut self, node: &ExpressionStatement<'_>) {
        let mut inner = node.expression.unparenthesized();
        while let Expression::UnaryPrefix(prefix) = inner
            && matches!(
                prefix.operator,
                UnaryPrefixOperator::ErrorControl(_) | UnaryPrefixOperator::VoidCast(..)
            )
        {
            inner = prefix.operand.unparenthesized();
        }
        let goes = match inner {
            Expression::Call(Call::Function(call)) => (self.global_name(call.function))
                .is_none_or(|name| !NO_TRACE.contains(&name.as_str())),
            Expression::Call(_) | Expression::Throw(_) => true,
            _ => false,
        };
        if goes {
            let statement = self.without_tag(span_of(node));
            let place = Place::Statement { statement };
            self.emit_at(Mutator::Call, statement, ";".to_string(), place);
        }
    }

    /// `a?->b` and `a?->b()` without the question mark.
    pub(super) fn null_safe(&mut self, arrow: Span, is_call: bool) {
        if let Some(Chain { whole, ends }) = self.chain
            && !self.too_long(Mutator::Chain, arrow)
        {
            let text = self.splice(whole, &[(arrow, "->".to_string())]);
            // A property that ends a chain is never a reference, and PHP goes on without it.
            let place = match ends {
                ChainEnd::Call => Place::NullSafe { arrow: arrow.start },
                ChainEnd::Value if is_call => Place::NullSafe { arrow: arrow.start },
                ChainEnd::Value | ChainEnd::Text => Place::Expression,
            };
            self.emit_at(Mutator::Chain, whole, text, place);
        }
    }

    /// `array_any` and `array_all` answer yes or no, so they become both, as a comparison does.
    pub(super) fn asks(&mut self, range: Span, node: &FunctionCall<'_>, role: Role) {
        let name = self.global_name(node.function);
        // Where nothing uses the answer, leaving the call out is a change already.
        if role != Role::Unused && matches!(name.as_deref(), Some("array_any" | "array_all")) {
            self.constants(range, role, || true);
        }
    }

    pub(super) fn function_call(&mut self, node: &FunctionCall<'_>) {
        let Some(name) = self.global_name(node.function) else {
            return;
        };
        let range = span_of(node);
        let name = name.as_str();
        let arguments = in_order(&node.argument_list);
        if let Some(other) = partner(name) {
            let other = (span_of(node.function), self.named_as(node.function, other));
            let text = self.splice(range, &[other]);
            self.emit(Mutator::Logic, range, text);
        }
        if ROUNDING.contains(&name)
            && let Some(number) = arguments.first()
        {
            for other in ROUNDING.into_iter().filter(|other| *other != name) {
                let other = self.named_as(node.function, other);
                let text = format!("{other}({})", self.bare(number));
                self.emit(Mutator::Arithmetic, range, text);
            }
        }
        self.unwrapped(range, node, name, &arguments);
        self.on_numbers(range, name, &arguments);
        if matches!(
            name,
            "array_find" | "array_find_key" | "array_first" | "array_last"
        ) {
            self.emit(Mutator::Unwrap, range, "null".to_string());
        }
        if name.starts_with("preg_") {
            self.pattern_function(range, name, &arguments);
        }
    }

    /// A function goes away around what it works on, or counts bytes instead of characters.
    fn unwrapped(
        &mut self,
        range: Span,
        node: &FunctionCall<'_>,
        name: &str,
        arguments: &[&Expression<'_>],
    ) {
        let complete = arguments.len() == node.argument_list.arguments.len();
        let indexes = match works_on(name) {
            Some(WorksOn::One(index)) => index..index + 1,
            // The last ones are functions, so all have to be known.
            Some(WorksOn::From(first, at_end)) if complete || at_end == 0 => {
                first..arguments.len().saturating_sub(at_end)
            }
            _ => 0..0,
        };
        for argument in arguments.get(indexes).unwrap_or_default() {
            let text = self.bare(argument);
            self.emit(Mutator::Unwrap, range, text);
        }
        if !complete {
            return;
        }
        let other = match (name, arguments) {
            ("mb_convert_case", [_, mode, ..]) => {
                case_in_bytes(&self.bare(mode)).map(|other| (other, 1))
            }
            _ => in_bytes(name),
        };
        if let Some((other, most)) = other {
            let kept: Vec<String> = (arguments.iter().take(most))
                .map(|argument| self.splice(span_of(*argument), &[]))
                .collect();
            let other = self.named_as(node.function, other);
            let text = format!("{other}({})", kept.join(", "));
            self.emit(Mutator::Unwrap, range, text);
        }
    }

    /// BCMath works with texts of any length. What does the same with numbers loses precision.
    fn on_numbers(&mut self, range: Span, name: &str, arguments: &[&Expression<'_>]) {
        let bare = |index: usize| arguments.get(index).map(|argument| self.bare(argument));
        let text = match (name, bare(0), bare(1), bare(2)) {
            ("bcsqrt", Some(a), _, _) => format!("(string) \\sqrt({a})"),
            ("bcpowmod", Some(a), Some(b), Some(m)) => {
                format!("(string) (\\pow({a}, {b}) % ({m}))")
            }
            (_, Some(a), Some(b), _) => match on_numbers(name) {
                Some("<=>") => format!("({a}) <=> ({b})"),
                Some(op) => format!("(string) (({a}) {op} ({b}))"),
                None => return,
            },
            _ => return,
        };
        self.emit(Mutator::Arithmetic, range, text);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Arithmetic, Call, Chain, Condition, Logic, Unwrap};

    #[test]
    fn a_call_whose_result_is_unused_is_removed() {
        assert_eq!(
            made("a($b);\n$a->b();\n$a?->b();\nA::b();\n(a());\n$f();", Call),
            [
                "1:1 a($b); -> ;",
                "2:1 $a->b(); -> ;",
                "3:1 $a?->b(); -> ;",
                "4:1 A::b(); -> ;",
                "5:1 (a()); -> ;",
                "6:1 $f(); -> ;",
            ]
        );
        assert_eq!(
            made("@a();\n(void) $a->b();\n(@A::b());\n@$a;\n@a() + 1;", Call),
            [
                "1:1 @a(); -> ;",
                "2:1 (void) $a->b(); -> ;",
                "3:1 (@A::b()); -> ;",
            ]
        );
        assert_eq!(made("if ($a) b(); else c();", Call).len(), 2);
        assert!(made("$x = a(); return a(b()); echo a();", Call).is_empty());
        let statement = Span { start: 6, end: 12 };
        assert_eq!(
            one("a($b);", "1:1 a($b); -> ;").place,
            Place::Statement { statement }
        );
    }

    #[test]
    fn a_call_that_leaves_no_trace_stays() {
        assert!(made("fclose($a); \\assert($b); CLOSEDIR($c);", Call).is_empty());
        assert_eq!(
            made("namespace N; use function N\\fclose; fclose($a);", Call).len(),
            1
        );
    }

    #[test]
    fn a_closing_tag_is_no_part_of_a_statement() {
        for src in [
            "a() ?><p><?php b() ?>",
            "a() // c ?><p><?php b() /* d */ ?>",
            "a() ?><?php b() ?><?= $c ?>",
            "a() ?><?PHP b() ?><?Php $c ?>",
        ] {
            assert_eq!(made(src, Call)[0], "1:1 a() -> ;", "{src}");
            assert!(made(src, Call)[1].ends_with(" b() -> ;"), "{src}");
        }
    }

    #[test]
    fn a_throw_goes_away() {
        assert_eq!(made("throw new A();", Call), ["1:1 throw new A(); -> ;"]);
        assert_eq!(made("$x = $a ?? throw $b;", Call), ["1:12 throw $b -> $b"]);
    }

    #[test]
    fn a_clone_goes_away() {
        assert_eq!(
            made("$x = clone $a->b;", Call),
            ["1:6 clone $a->b -> $a->b"]
        );
    }

    #[test]
    fn a_null_safe_chain_loses_a_question_mark() {
        assert_eq!(made("$x = $a?->b;", Chain), ["1:6 $a?->b -> $a->b"]);
        // The whole chain is skipped without an `$a`, so all of it is in the change.
        assert_eq!(
            made("$x = $a?->b(1)?->c['d']->e();", Chain),
            [
                "1:6 $a?->b(1)?->c['d']->e() -> $a?->b(1)->c['d']->e()",
                "1:6 $a?->b(1)?->c['d']->e() -> $a->b(1)?->c['d']->e()",
            ]
        );
        assert_eq!(
            made("$x = ($a?->b)->c($d?->e);", Chain),
            ["1:7 $a?->b -> $a->b", "1:18 $d?->e -> $d->e"]
        );
        assert_eq!(
            made("$x = \"b {$a?->b} $a?->c\";", Chain),
            [
                "1:6 \"b {$a?->b} $a?->c\" -> \"b {$a->b} $a?->c\"",
                "1:6 \"b {$a?->b} $a?->c\" -> \"b {$a?->b} $a->c\"",
            ]
        );
        assert!(made("$x = $a?->b ?? 1; $x = isset($a?->b);", Chain).is_empty());
    }

    #[test]
    fn functions_that_ask_and_compare_become_each_other() {
        assert_eq!(
            made("$x = min($a, max($b, 1));", Logic),
            [
                "1:6 min($a, max($b, 1)) -> max($a, max($b, 1))",
                "1:14 max($b, 1) -> min($b, 1)",
            ]
        );
        assert_eq!(
            made("$x = \\Array_Any($a, $b);", Logic),
            ["1:6 \\Array_Any($a, $b) -> \\array_all($a, $b)"]
        );
        assert_eq!(
            made("namespace N; function max() {} $x = min(1);", Logic),
            ["1:37 min(1) -> \\max(1)"]
        );
    }

    #[test]
    fn rounding_becomes_another_kind() {
        assert_eq!(
            made("$x = round($a, 2);", Arithmetic),
            [
                "1:6 round($a, 2) -> floor($a)",
                "1:6 round($a, 2) -> ceil($a)",
            ]
        );
        assert_eq!(
            made("$x = \\ceil($a);", Arithmetic),
            [
                "1:6 \\ceil($a) -> \\round($a)",
                "1:6 \\ceil($a) -> \\floor($a)"
            ]
        );
    }

    #[test]
    fn a_function_goes_away_around_what_it_works_on() {
        for (call, left) in [
            ("trim($a, 'b')", &["$a"][..]),
            ("strtolower(($a . 'b'))", &["$a . 'b'"]),
            ("array_filter($a, fn ($b) => $b)", &["$a"]),
            ("str_replace('a', 'b', $c)", &["$c"]),
            ("array_reduce($a, $b, 0)", &["0"]),
            ("array_reduce($a, $b)", &[]),
            ("array_map($a, $b)", &["$b"]),
            ("array_map($a, $b, $c)", &["$b", "$c"]),
            ("array_merge($a, $b, ...$c)", &["$a", "$b"]),
            ("array_combine($a, $b)", &["$a", "$b"]),
            ("array_uintersect($a, $b, $c)", &["$a", "$b"]),
            ("array_uintersect_uassoc($a, $b, $c, $d)", &["$a", "$b"]),
            ("array_uintersect($a, ...$b)", &[]),
            ("trim(string: $a)", &[]),
            ("trim(...$a)", &[]),
            ("trim(...)", &[]),
            ("array_first($a)", &["null"]),
            ("array_last($a)", &["null"]),
            ("array_find($a, $b)", &["null"]),
            ("array_find_key($a, $b)", &["null"]),
            ("strlen($a)", &[]),
        ] {
            let shown: Vec<String> = (left.iter())
                .map(|left| format!("1:6 {call} -> {left}"))
                .collect();
            assert_eq!(made(&format!("$x = {call};"), Unwrap), shown);
        }
    }

    #[test]
    fn characters_become_bytes() {
        for (call, bytes) in [
            ("mb_strlen($a, 'UTF-8')", "strlen($a)"),
            ("\\mb_substr($a, 1, 2, 'UTF-8')", "\\substr($a, 1, 2)"),
            ("mb_convert_case($a, MB_CASE_TITLE)", "ucwords($a)"),
            ("mb_convert_case($a, 0, $b)", "strtoupper($a)"),
        ] {
            assert_eq!(
                made(&format!("$x = {call};"), Unwrap),
                [format!("1:6 {call} -> {bytes}")]
            );
        }
        for call in ["mb_convert_case($a, $b)", "mb_strlen(string: $a)"] {
            assert!(made(&format!("$x = {call};"), Unwrap).is_empty());
        }
    }

    #[test]
    fn numbers_as_a_text_become_plain_numbers() {
        for (call, plain) in [
            ("bcadd($a, '1', 2)", "(string) (($a) + ('1'))"),
            ("bcpow($a, $b)", "(string) (($a) ** ($b))"),
            ("bccomp($a, $b)", "($a) <=> ($b)"),
            ("bcsqrt($a)", "(string) \\sqrt($a)"),
            ("bcpowmod($a, $b, $c)", "(string) (\\pow($a, $b) % ($c))"),
        ] {
            assert_eq!(
                made(&format!("$x = {call};"), Arithmetic),
                [format!("1:6 {call} -> {plain}")]
            );
        }
        assert!(made("$x = bcadd($a);", Arithmetic).is_empty());
    }

    #[test]
    fn only_a_function_of_php_counts_by_its_name() {
        let one_of = |src: &str| made(src, Unwrap).len();
        for src in [
            "$a = trim($b);",
            "$a = \\trim($b);",
            "$a = TRIM($b);",
            "namespace N; $a = trim($b);",
            "use function trim; $a = trim($b);",
            "namespace N; function trim($a) {} $a = \\trim($b);",
            "use function N\\other; $a = trim($b);",
        ] {
            assert_eq!(one_of(src), 1, "{src}");
        }
        for src in [
            "namespace N; function trim($a) {} $a = trim($b);",
            "if (!function_exists('trim')) { function trim($a) {} } $a = trim($b);",
            "use function N\\trim; $a = trim($b);",
            "use function N\\other as trim; $a = trim($b);",
            "use function N\\{other, trim}; $a = trim($b);",
            "use N\\{A, function trim}; $a = trim($b);",
            "$a = N\\trim($b);",
            "$a = $b->trim($b);",
            "$a = B::trim($b);",
        ] {
            assert_eq!(one_of(src), 0, "{src}");
        }
    }

    #[test]
    fn a_call_that_asks_something_is_a_test_by_itself() {
        assert_eq!(
            made("while (array_any($a, $b)) c();", Condition),
            [
                "1:8 array_any($a, $b) -> false",
                "1:8 array_any($a, $b) -> !array_any($a, $b)"
            ]
        );
        // Leaving the statement out is the same as `false`.
        assert!(made("array_any($a, $b);", Condition).is_empty());
        assert_eq!(
            made("array_any($a, $b);", Call),
            ["1:1 array_any($a, $b); -> ;"]
        );
        assert_eq!(made("$c && array_any($a, $b);", Condition).len(), 2);
        assert_eq!(made("$x = \\array_all($a, $b);", Condition).len(), 2);
        let call = one("$x = array_all($a, $b);", "1:6 array_all($a, $b) -> true");
        assert_eq!(call.code(), "[array_all($a, $b), true][1]");
        assert_eq!(made("if (array_all($a, $b)) c();", Condition).len(), 3);
    }
}
