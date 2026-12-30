//! Values as they are written: `boolean`, `number`, `string` and `collection`.

use super::*;
use crate::mutant::Answer::{self, OneLess, OneMore};

/// What fills an empty text, the same as in `values`.
const TEXT: &str = "xyzzy";

/// A text over more than one line as the same text on one, so that it can stand in a switch
/// without moving the lines behind it.
pub(super) fn on_one_line(text: &str) -> Cow<'_, str> {
    let quote = text.find('"').filter(|_| text.contains('\n'));
    let Some(quote) = quote else {
        return Cow::Borrowed(text);
    };
    let (prefix, rest) = text.split_at(quote);
    let mut out = String::new();
    if prefix.contains('r') {
        let hashes = prefix.matches('#').count();
        out.push_str(prefix.trim_end_matches('#').trim_end_matches('r'));
        out.push('"');
        for c in rest[1..rest.len() - 1 - hashes].chars() {
            match c {
                '\n' => out.push_str("\\n"),
                // A line end is the same with and without it, and elsewhere it is not allowed.
                '\r' => {}
                '\\' | '"' => out.extend(['\\', c]),
                _ => out.push(c),
            }
        }
        out.push('"');
        return Cow::Owned(out);
    }
    out.push_str(prefix);
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => {}
            // At the end of a line it takes away all blanks up to the next text.
            '\\' if chars.peek().is_some_and(|next| matches!(next, '\r' | '\n')) => {
                while chars.next_if(|next| " \t\r\n".contains(*next)).is_some() {}
            }
            '\\' => {
                out.push(c);
                out.extend(chars.next());
            }
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

pub(super) fn is_whole_zero(number: &Lit) -> bool {
    // `0f64` is read as a whole number with that type behind it.
    matches!(number, Lit::Int(number) if !number.suffix().starts_with('f')
        && number.base10_digits().trim_start_matches('-') == "0")
}

/// The largest number of a type.
fn largest(suffix: &str) -> u128 {
    let bits = match suffix.trim_start_matches(['i', 'u']) {
        "8" => 8,
        "16" => 16,
        "32" => 32,
        "64" | "size" => 64,
        _ => 128,
    };
    u128::MAX >> (128 - bits + u32::from(suffix.starts_with('i')))
}

/// One more and one less than a whole number, as they are written: with the same base, width and
/// type. Below 0 only from a number that has a sign, since nothing here says what the type is.
fn around_int(number: &LitInt, negative: bool) -> Vec<(Answer, String)> {
    let Ok(value) = number
        .base10_digits()
        .trim_start_matches('-')
        .parse::<u128>()
    else {
        return Vec::new();
    };
    let text = number.to_string();
    let suffix = number.suffix();
    let digits = text.trim_start_matches('-');
    let digits = digits.strip_suffix(suffix).unwrap_or(digits);
    let written = |value: u128| {
        let (base, digits) = digits.split_at_checked(2).unwrap_or(("", digits));
        let width = digits.chars().filter(|c| *c != '_').count();
        let number = match base {
            "0x" if digits.contains(|c: char| c.is_ascii_uppercase()) => {
                format!("0x{value:0width$X}")
            }
            "0x" => format!("0x{value:0width$x}"),
            "0o" => format!("0o{value:0width$o}"),
            "0b" => format!("0b{value:0width$b}"),
            _ => value.to_string(),
        };
        format!("{number}{suffix}")
    };
    let largest = largest(suffix);
    let less = value.checked_sub(1).map(written);
    if !negative {
        let more = value.checked_add(1).filter(|more| *more <= largest);
        let more = more.map(|more| (OneMore, written(more)));
        let less = less.map(|less| (OneLess, less));
        return more.into_iter().chain(less).collect();
    }
    let more = match less {
        None => written(1),
        Some(less) if value == 1 => less,
        Some(less) => format!("-{less}"),
    };
    let less = (value.checked_add(1))
        .filter(|less| suffix.is_empty() || *less <= largest.saturating_add(1));
    let less = less.map(|less| (OneLess, format!("-{}", written(less))));
    std::iter::once((OneMore, more)).chain(less).collect()
}

/// The same for a number with a point. One so large that one more is rounded away stays the same,
/// so that is not a change.
fn around_float(number: &LitFloat, negative: bool) -> Vec<(Answer, String)> {
    let digits = number.base10_digits().trim_start_matches('-');
    let Ok(value) = digits.parse::<f64>() else {
        return Vec::new();
    };
    let value = if negative { -value } else { value };
    let suffix = number.suffix();
    let decimals = digits.split_once('.').map(|(_, behind)| behind.len());
    let written = |new: f64| {
        let is_same = if suffix == "f32" {
            new as f32 == value as f32
        } else {
            new == value
        };
        let text = if digits.contains(['e', 'E']) {
            format!("{new:?}")
        } else {
            // As many as there are, so that `2.2` becomes `1.2` and not `1.2000000000000002`.
            let least = usize::from(suffix.is_empty());
            format!("{new:.*}", decimals.unwrap_or(0).max(least))
        };
        (!is_same).then(|| format!("{text}{suffix}"))
    };
    let less = (value != 0.0 || negative).then_some((OneLess, value - 1.0));
    [Some((OneMore, value + 1.0)), less]
        .into_iter()
        .flatten()
        .filter_map(|(answer, new)| Some((answer, written(new)?)))
        .collect()
}

impl Finder<'_> {
    pub(super) fn literal(&mut self, literal: &Lit) {
        let range = span_of(literal);
        match literal {
            Lit::Bool(value) => {
                self.emit(Mutator::Boolean, range, (!value.value).to_string());
            }
            Lit::Int(_) | Lit::Float(_) => {
                if !self.too_long(Mutator::Number, range) {
                    // Only in a pattern is the sign a part of it.
                    self.number(range, literal, self.text(range).starts_with('-'));
                }
            }
            Lit::Str(text) => self.string(range, "", text.value().is_empty()),
            Lit::CStr(text) => self.string(range, "c", text.value().is_empty()),
            Lit::ByteStr(_) => self.skip(Mutator::String, range, BYTES),
            _ => {}
        }
    }

    fn string(&mut self, range: Span, prefix: &str, is_empty: bool) {
        let text = if is_empty { TEXT } else { "" };
        self.emit(Mutator::String, range, format!("{prefix}\"{text}\""));
    }

    /// `range` has the minus sign too when there is one.
    pub(super) fn number(&mut self, range: Span, number: &Lit, negative: bool) {
        let around = match number {
            Lit::Int(number) => around_int(number, negative),
            Lit::Float(number) => around_float(number, negative),
            _ => Vec::new(),
        };
        for (answer, text) in around {
            self.emit_as(answer, Mutator::Number, range, text);
        }
    }

    /// `vec![a]` becomes an empty one.
    pub(super) fn filled_vec(&mut self, node: &ExprMacro) {
        if name_of(&node.mac.path) == "vec" && !node.mac.tokens.is_empty() {
            let range = span_of(node);
            if !self.too_long(Mutator::Collection, range) {
                self.emit(Mutator::Collection, range, "Vec::new()".to_string());
            }
        }
    }

    /// Each field of `S { a, ..base }`, which then has the value of `base`.
    pub(super) fn fields_left_out(&mut self, node: &ExprStruct) {
        let Some(base) = &node.rest else {
            return;
        };
        let range = span_of(node);
        if self.too_long(Mutator::Collection, range) {
            return;
        }
        let name = self.splice(
            Span {
                start: range.start,
                end: place_of(node.brace_token.span.open()).start,
            },
            &[],
        );
        let base = self.bare(base);
        let texts: Vec<String> = (node.fields.iter())
            .map(|field| self.splice(span_of(field), &[]))
            .collect();
        for (left_out, field) in node.fields.iter().enumerate() {
            if is_test(&field.attrs) {
                continue;
            }
            let mut fields = texts.clone();
            fields.remove(left_out);
            fields.push(format!("..{base}"));
            let text = format!("{name} {{ {} }}", fields.join(", "));
            self.emit(Mutator::Collection, range, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use Mutator::{Boolean, Collection, Number, String};

    #[test]
    fn true_and_false() {
        assert_eq!(made("x = true;", Boolean), ["1:5 true -> false"]);
        assert_eq!(made("x = false;", Boolean), ["1:5 false -> true"]);
    }

    /// What a number becomes.
    fn around(number: &str) -> Vec<std::string::String> {
        let prefix = format!("1:5 {number} -> ");
        (made(&format!("x = {number};"), Number).iter())
            .map(|m| m.strip_prefix(&prefix).unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_number_becomes_one_more_and_one_less() {
        for (number, expected) in [
            ("5", ["6", "4"]),
            ("1", ["2", "0"]),
            ("1_000", ["1001", "999"]),
            ("5u8", ["6u8", "4u8"]),
            ("5_i64", ["6i64", "4i64"]),
            ("0xff", ["0x100", "0xfe"]),
            ("0x0Fu8", ["0x10u8", "0x0Eu8"]),
            ("0b10", ["0b11", "0b01"]),
            ("0o17", ["0o20", "0o16"]),
            ("-1", ["0", "-2"]),
            ("-5i8", ["-4i8", "-6i8"]),
            ("-0", ["1", "-1"]),
            ("1.5", ["2.5", "0.5"]),
            ("2.2", ["3.2", "1.2"]),
            ("0.25", ["1.25", "-0.75"]),
            ("1.", ["2.0", "0.0"]),
            ("1f32", ["2f32", "0f32"]),
            ("-1.5", ["-0.5", "-2.5"]),
            ("1e2", ["101.0", "99.0"]),
        ] {
            assert_eq!(around(number), expected, "{number}");
        }
    }

    #[test]
    fn a_number_that_has_no_neighbour_gets_none() {
        for (number, expected) in [
            ("0", "1"),
            ("0usize", "1usize"),
            ("0.0", "1.0"),
            ("255u8", "254u8"),
            ("127i8", "126i8"),
            ("-128i8", "-127i8"),
        ] {
            assert_eq!(around(number), [expected], "{number}");
        }
        assert!(around("1e30").is_empty());
        assert!(around("16777216.0f32").len() == 1);
        assert!(made("x.0 = b'a'; y = 'b';", Number).is_empty());
    }

    #[test]
    fn a_text_becomes_empty_and_an_empty_one_filled() {
        let on = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        assert_eq!(
            made_with("x = \"a\"; y = \"\"; z = c\"a\"; r#\"b\"#;", &on, String),
            [
                "1:5 \"a\" -> \"\"",
                "1:14 \"\" -> \"xyzzy\"",
                "1:22 c\"a\" -> c\"\"",
                "1:28 r#\"b\"# -> \"\""
            ]
        );
        assert!(made("x = \"a\";", String).is_empty());
        let file = "fn f() { x = b\"a\"; }";
        assert_eq!(found_in(file, &on).skipped[0].reason, BYTES);
        assert!(skipped_in(file).is_empty());
    }

    #[test]
    fn a_filled_vec_becomes_empty() {
        for src in ["vec![a, b]", "vec![0; n]", "vec!(a)", "std::vec![a]"] {
            assert_eq!(
                made(&format!("x = {src};"), Collection),
                [format!("1:5 {src} -> Vec::new()")]
            );
        }
        assert!(made("x = vec![]; x = [a];", Collection).is_empty());
    }

    #[test]
    fn a_field_with_a_base_is_left_out() {
        assert_eq!(
            made("x = a::S::<u8> { b, c: d + 1, // e\n ..f() };", Collection),
            [
                "1:5 a::S::<u8> { b, c: d + 1, // e ..f() } -> a::S::<u8> { c: d + 1, ..f() }",
                "1:5 a::S::<u8> { b, c: d + 1, // e ..f() } -> a::S::<u8> { b, ..f() }",
            ]
        );
        assert!(made("x = S { a, b: 1 };", Collection).is_empty());
    }

    #[test]
    fn a_text_over_more_lines_stays_the_same_text() {
        for (text, expected) in [
            ("\"a\n b\"", "\"a\\n b\""),
            ("\"a\r\nb\"", "\"a\\nb\""),
            ("\"a \\\n   b\\\"\\\\\"", "\"a b\\\"\\\\\""),
            ("r#\"a\n\"\\b\"#", "\"a\\n\\\"\\\\b\""),
            ("br\"a\n\"", "b\"a\\n\""),
            ("r\"a\\\"", "r\"a\\\""),
        ] {
            assert_eq!(on_one_line(text), expected);
        }
    }
}
