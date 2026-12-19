//! Changes to regular expressions: the first level of weapon-regex. An anchor or a quantifier
//! goes away, and a class, an escape or a look around turns into its opposite.

use oxc_allocator::Allocator;
use oxc_regular_expression::ast::{
    BoundaryAssertion, BoundaryAssertionKind, Character, CharacterClass, CharacterClassEscape,
    CharacterKind, Disjunction, LookAroundAssertion, Pattern, Quantifier, Term,
    UnicodePropertyEscape,
};
use oxc_regular_expression::visit::{Visit, walk};
use oxc_regular_expression::{ConstructorParser, LiteralParser, Options};
use oxc_span::{GetSpan, Span};

/// How the pattern stands in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// Between the slashes of a literal.
    Literal,
    /// As a string, with its quotes and the escapes of one.
    Text,
}

/// The pattern with one change at a time, in the order of the source.
/// `pattern`, `flags` and what comes back are text as in the source. Nothing comes back for a pattern
/// that is not valid, and no change that is not valid.
pub fn changes(pattern: &str, flags: Option<&str>, written: Written) -> Vec<String> {
    if pattern.is_empty() {
        return Vec::new();
    }
    let allocator = Allocator::default();
    let Some(parsed) = parse(&allocator, pattern, flags, written) else {
        return Vec::new();
    };
    let mut finder = Finder {
        pattern,
        edits: Vec::new(),
    };
    finder.visit_pattern(&parsed);
    let mut edits = finder.edits;
    edits.sort_by_key(|(range, _)| range.start);
    let mut seen = std::collections::HashSet::new();
    (edits.into_iter())
        .map(|(range, text)| {
            let (before, after) = (
                &pattern[..range.start as usize],
                &pattern[range.end as usize..],
            );
            // `\1+2` without its `+` is not `\12`, which is another back reference.
            let joins = text.is_empty() && ends_in_reference(before) && starts_with_digit(after);
            let text = if joins { "(?:)" } else { text };
            match format!("{before}{text}{after}") {
                // Two slashes would start a comment.
                empty if empty.is_empty() => "(?:)".to_string(),
                changed => changed,
            }
        })
        .filter(|changed| parse(&Allocator::default(), changed, flags, written).is_some())
        // Taking an alternative away can give what emptying another one gives.
        .filter(|changed| seen.insert(changed.clone()))
        .collect()
}

fn starts_with_digit(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether `text` ends in a backslash with digits.
fn ends_in_reference(text: &str) -> bool {
    let before = text.trim_end_matches(|c: char| c.is_ascii_digit());
    before.len() < text.len() && before.ends_with('\\')
}

fn parse<'a>(
    allocator: &'a Allocator,
    pattern: &'a str,
    flags: Option<&'a str>,
    written: Written,
) -> Option<Pattern<'a>> {
    let options = Options::default();
    match written {
        Written::Literal => LiteralParser::new(allocator, pattern, flags, options).parse(),
        Written::Text => ConstructorParser::new(allocator, pattern, flags, options).parse(),
    }
    .ok()
}

struct Finder<'s> {
    pattern: &'s str,
    edits: Vec<(Span, &'static str)>,
}

impl Finder<'_> {
    fn text(&self, range: Span) -> &str {
        &self.pattern[range.start as usize..range.end as usize]
    }

    /// Turns the letter around that `range` ends with. In a string it can be written as
    /// something else, and is then left alone.
    fn turn_last(&mut self, range: Span) {
        self.turn(Span::new(range.end - 1, range.end));
    }

    fn turn(&mut self, letter: Span) {
        let other = match self.text(letter) {
            "d" => "D",
            "D" => "d",
            "w" => "W",
            "W" => "w",
            "s" => "S",
            "S" => "s",
            "b" => "B",
            "B" => "b",
            "p" => "P",
            "P" => "p",
            "=" => "!",
            "!" => "=",
            _ => return,
        };
        self.edits.push((letter, other));
    }
}

/// Whether the alternative is one `^` or `$` and nothing else.
fn is_anchor_alone(alternative: &oxc_regular_expression::ast::Alternative) -> bool {
    matches!(
        alternative.body.as_slice(),
        [Term::BoundaryAssertion(it)]
            if matches!(it.kind, BoundaryAssertionKind::Start | BoundaryAssertionKind::End)
    )
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_disjunction(&mut self, it: &Disjunction<'a>) {
        walk::walk_disjunction(self, it);
        // An anchor that is an alternative by itself goes with its alternative and one bar.
        let alternatives = &it.body;
        for (index, alternative) in alternatives.iter().enumerate() {
            if alternatives.len() < 2 || !is_anchor_alone(alternative) {
                continue;
            }
            let range = match alternatives.get(index + 1) {
                Some(next) => Span::new(alternative.span.start, next.span.start),
                None => Span::new(alternatives[index - 1].span.end, alternative.span.end),
            };
            self.edits.push((range, ""));
        }
    }

    fn visit_character(&mut self, it: &Character) {
        let text = self.text(it.span);
        if it.kind == CharacterKind::SingleEscape && it.value == 0x0B && text.ends_with('v') {
            self.edits
                .push((Span::new(it.span.end - 1, it.span.end), "V"));
        }
    }

    fn visit_boundary_assertion(&mut self, it: &BoundaryAssertion) {
        match it.kind {
            BoundaryAssertionKind::Start | BoundaryAssertionKind::End => {
                self.edits.push((it.span, ""));
            }
            BoundaryAssertionKind::Boundary | BoundaryAssertionKind::NegativeBoundary => {
                self.turn_last(it.span);
            }
            _ => {}
        }
    }

    fn visit_character_class(&mut self, it: &CharacterClass<'a>) {
        let open = it.span.start + 1;
        if self.text(it.span).starts_with("[^") {
            self.edits.push((Span::sized(open, 1), ""));
        } else if self.text(it.span).starts_with('[') {
            self.edits.push((Span::empty(open), "^"));
        }
        walk::walk_character_class(self, it);
    }

    fn visit_character_class_escape(&mut self, it: &CharacterClassEscape) {
        self.turn_last(it.span);
    }

    fn visit_unicode_property_escape(&mut self, it: &UnicodePropertyEscape<'a>) {
        let slashes = self
            .text(it.span)
            .bytes()
            .take_while(|b| *b == b'\\')
            .count();
        self.turn(Span::sized(it.span.start + slashes as u32, 1));
    }

    fn visit_quantifier(&mut self, it: &Quantifier<'a>) {
        self.edits
            .push((Span::new(it.body.span().end, it.span.end), ""));
        walk::walk_quantifier(self, it);
    }

    fn visit_lookaround_assertion(&mut self, it: &LookAroundAssertion<'a>) {
        let text = self.text(it.span);
        let opens = ["(?<=", "(?<!", "(?=", "(?!"];
        if let Some(open) = opens.iter().find(|open| text.starts_with(**open)) {
            let after = it.span.start + open.len() as u32;
            self.turn(Span::new(after - 1, after));
        }
        walk::walk_lookaround_assertion(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(pattern: &str, flags: &str) -> Vec<String> {
        changes(pattern, Some(flags), Written::Literal)
    }

    fn check(pattern: &str, flags: &str, expected: &[&str]) {
        assert_eq!(literal(pattern, flags), expected, "/{pattern}/{flags}");
    }

    #[test]
    fn anchors_go_away() {
        check("^a$", "", &["a$", "^a"]);
        check("a|^b", "", &["a|b"]);
        check("\\^\\$[$a]", "", &["\\^\\$[^$a]"]);
        // An empty pattern would start a comment.
        check("^", "", &["(?:)"]);
        assert!(literal("", "").is_empty());
    }

    #[test]
    fn classes_are_negated_and_back() {
        check("[abc]", "", &["[^abc]"]);
        check("[^a-c]", "", &["[a-c]"]);
        check("[]", "", &["[^]"]);
        check(
            "[[a-z]--[b]]",
            "v",
            &["[^[a-z]--[b]]", "[[^a-z]--[b]]", "[[a-z]--[^b]]"],
        );
        // What a negated class may not hold.
        check("[\\q{ab}]", "v", &[]);
    }

    #[test]
    fn escapes_become_their_negation_and_back() {
        for (a, b) in [
            ("\\d", "\\D"),
            ("\\w", "\\W"),
            ("\\s", "\\S"),
            ("\\b", "\\B"),
        ] {
            check(a, "", &[b]);
            check(b, "", &[a]);
        }
        check("[\\d-]", "", &["[^\\d-]", "[\\D-]"]);
        // In a class this is a backspace.
        check("[\\b]", "", &["[^\\b]"]);
        check(
            "\\p{L}\\P{Script=Greek}",
            "u",
            &["\\P{L}\\P{Script=Greek}", "\\p{L}\\p{Script=Greek}"],
        );
        assert!(literal("\\p", "").is_empty());
    }

    #[test]
    fn quantifiers_go_away() {
        check(
            "a+b*?c?d{2}e{1,}f{1,2}?",
            "",
            &[
                "ab*?c?d{2}e{1,}f{1,2}?",
                "a+bc?d{2}e{1,}f{1,2}?",
                "a+b*?cd{2}e{1,}f{1,2}?",
                "a+b*?c?de{1,}f{1,2}?",
                "a+b*?c?d{2}ef{1,2}?",
                "a+b*?c?d{2}e{1,}f",
            ],
        );
        check("(?:a+)*", "", &["(?:a)*", "(?:a+)"]);
        check("(?<b>a)\\k<b>+", "", &["(?<b>a)\\k<b>"]);
    }

    #[test]
    fn looking_around_becomes_its_opposite() {
        check(
            "(?=a)(?!b)(?<=c)(?<!d)",
            "",
            &[
                "(?!a)(?!b)(?<=c)(?<!d)",
                "(?=a)(?=b)(?<=c)(?<!d)",
                "(?=a)(?!b)(?<!c)(?<!d)",
                "(?=a)(?!b)(?<=c)(?<=d)",
            ],
        );
        check("(?=a+)", "", &["(?!a+)", "(?=a)"]);
    }

    #[test]
    fn a_text_keeps_its_quotes_and_escapes() {
        let text = |text: &str, flags| changes(text, flags, Written::Text);
        assert_eq!(
            text("'^\\\\d+'", None),
            ["'\\\\d+'", "'^\\\\D+'", "'^\\\\d'"]
        );
        assert_eq!(text("\"^\"", None), ["\"\""]);
        assert_eq!(
            text("\"\\u{1F600}+[é]\"", Some("'u'")),
            ["\"\\u{1F600}[é]\"", "\"\\u{1F600}+[^é]\""]
        );
        // The letter is written as something else, so there is nothing to turn around.
        assert!(text("'\\x5c\\x64'", None).is_empty());
        assert!(text("'\\p{L}'", None).is_empty());
        assert!(text("'('", None).is_empty());
    }

    #[test]
    fn a_back_reference_stays_apart_from_the_digit_after_it() {
        assert!(changes("(a)\\1+2", None, Written::Literal).contains(&"(a)\\1(?:)2".to_string()));
        assert!(changes("(a)\\1$2", None, Written::Literal).contains(&"(a)\\1(?:)2".to_string()));
        let text = changes("'(a)\\\\1+2'", None, Written::Text);
        assert!(text.contains(&"'(a)\\\\1(?:)2'".to_string()), "{text:?}");
        assert!(changes("(a)\\1+b", None, Written::Literal).contains(&"(a)\\1b".to_string()));
    }

    #[test]
    fn an_anchor_alone_in_its_alternative_goes_with_the_alternative() {
        check("(?:^|,)x", "", &["(?:|,)x", "(?:,)x"]);
        check("^|,x|$", "", &["|,x|$", ",x|$", "^|,x", "^|,x|"]);
        check("a|^$|b", "", &["a|$|b", "a|^|b"]);
        check("^", "", &["(?:)"]);
        check("(^)", "", &["()"]);
        check("(?<n>a|$)", "", &["(?<n>a)", "(?<n>a|)"]);
        check("(?=a|$)", "", &["(?!a|$)", "(?=a)", "(?=a|)"]);
        check("(?<=^|b)", "", &["(?<!^|b)", "(?<=|b)", "(?<=b)"]);
        check("^|$", "", &["|$", "$", "^", "^|"]);
        check("^|^", "", &["|^", "^", "^|"]);
        let text = changes("'(?:^|,)x'", None, Written::Text);
        assert_eq!(text, ["'(?:|,)x'", "'(?:,)x'"]);
    }

    #[test]
    fn a_vertical_tab_becomes_its_negation() {
        check("\\v", "", &["\\V"]);
        check("a\\v", "", &["a\\V"]);
        check("[\\v\\h]", "", &["[^\\v\\h]", "[\\V\\h]"]);
        // Not valid with these flags.
        check("\\v", "u", &[]);
        check("\\v", "v", &[]);
        let text = changes("'\\\\v'", None, Written::Text);
        assert_eq!(text, ["'\\\\V'"]);
        assert!(changes("'\\u000b'", None, Written::Text).is_empty());
    }
}
