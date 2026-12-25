//! Writes code on one line, so that a copy of it moves nothing that comes after it.

use crate::mutant::Span;
use crate::php::parse::{Arena, parse, span_of};
use mago_syntax::cst::*;
use mago_syntax::walker::MutWalker;
use std::collections::BTreeMap;

/// What can stand around a change, which is an expression or a statement.
const AROUND: [(&str, &str); 2] = [("<?php (", "\n);"), ("<?php ", "\n;")];

const LINE_ENDS: [char; 2] = ['\n', '\r'];

/// `code` without line ends and comments. Nothing when that cannot be done without changing
/// what it does, or when it cannot be read.
pub(super) fn one_line(code: &str) -> Option<String> {
    if !code.contains(LINE_ENDS) && !code.contains("//") && !code.contains('#') {
        return Some(code.to_string());
    }
    AROUND.iter().find_map(|(before, after)| {
        let text = format!("{before}{code}{after}");
        let arena = Arena::new();
        let parsed = parse(&arena, &text).ok()?;
        let mut joiner = Joiner {
            text: &text,
            edits: BTreeMap::new(),
            leaves_php: false,
        };
        joiner.walk_program(parsed.program, &mut ());
        for comment in parsed.comments {
            joiner.replace(comment, " ".to_string());
        }
        let all = before.len()..before.len() + code.len();
        (!joiner.leaves_php).then(|| joiner.join(all))
    })
}

struct Joiner<'s> {
    text: &'s str,
    /// The end and the new text of what goes, by where it starts.
    edits: BTreeMap<usize, (usize, String)>,
    /// Whether there is text outside of the code, which has its own lines.
    leaves_php: bool,
}

impl Joiner<'_> {
    fn replace(&mut self, span: Span, text: String) {
        self.edits.insert(span.start, (span.end, text));
    }

    fn join(&self, all: std::ops::Range<usize>) -> String {
        let mut out = String::new();
        let mut at = all.start;
        // What is left is between the parts of the code.
        let plain = |from: usize, to: usize| self.text[from..to].replace(LINE_ENDS, " ");
        for (&start, (end, text)) in self.edits.range(all.clone()) {
            out.push_str(&plain(at, start));
            out.push_str(text);
            at = *end;
        }
        out.push_str(&plain(at, all.end));
        out
    }

    /// Rewrites the text between the code that is in `within`, a part of a string.
    fn literals(&mut self, within: Span, parts: &[StringPart<'_>], how: Quotes, indent: usize) {
        let code = parts
            .iter()
            .filter(|part| !matches!(part, StringPart::Literal(_)))
            .map(span_of);
        let end = Span {
            start: within.end,
            end: within.end,
        };
        let mut at = within.start;
        for next in code.chain([end]) {
            let is_first = at == within.start;
            let text = how.written(&self.text[at..next.start], indent, is_first);
            let span = Span {
                start: at,
                end: next.start,
            };
            if !text.is_empty() || span.start < span.end {
                self.replace(span, text);
            }
            at = next.end;
        }
    }

    /// A text over several lines that has its label on a line of its own.
    fn document(&mut self, node: &DocumentString<'_>) {
        let (open, close) = (span_of(&node.open), span_of(&node.close));
        let line_end = |from: usize| self.text[from..].find('\n').map(|found| from + found);
        // The label and its line end can be a part of what opens it.
        let label = open.start + self.text[open.start..open.end].trim_end().len();
        let (Some(first), Some(before)) = (line_end(label), self.text[..close.end].rfind('\n'))
        else {
            self.leaves_php = true;
            return;
        };
        let last = &self.text[before + 1..close.end];
        let indent = last.len() - last.trim_start_matches([' ', '\t']).len();
        let end = if self.text[..before].ends_with('\r') {
            before - 1
        } else {
            before
        };
        let quotes = match node.kind {
            DocumentKind::Heredoc => Quotes::Heredoc,
            DocumentKind::Nowdoc => Quotes::None,
        };
        let within = Span {
            start: first + 1,
            end: end.max(first + 1),
        };
        self.literals(within, node.parts.nodes, quotes, indent);
        // The quotes go to what stands before the text and behind it.
        self.replace(
            Span {
                start: open.start,
                end: within.start,
            },
            "\"".to_string(),
        );
        let close = Span {
            start: within.end,
            end: close.end,
        };
        self.replace(close, "\"".to_string());
    }
}

impl<'ast, 'arena> MutWalker<'ast, 'arena, ()> for Joiner<'_> {
    fn walk_in_literal_string(&mut self, node: &'ast LiteralString<'arena>, _: &mut ()) {
        let span = span_of(node);
        let text = &self.text[span.start..span.end];
        if !text.contains(LINE_ENDS) {
            return;
        }
        let quote = text.find(['\'', '"']).unwrap_or_default();
        let (prefix, inside) = (&text[..quote], &text[quote + 1..text.len() - 1]);
        let written = if text[quote..].starts_with('"') {
            Quotes::Double.written(inside, 0, true)
        } else {
            let mut plain = String::new();
            let mut chars = inside.chars().peekable();
            while let Some(c) = chars.next() {
                let escaped = (c == '\\')
                    .then(|| chars.next_if(|next| matches!(next, '\\' | '\'')))
                    .flatten();
                plain.push(escaped.unwrap_or(c));
            }
            Quotes::None.written(&plain, 0, true)
        };
        self.replace(span, format!("{prefix}\"{written}\""));
    }

    fn walk_in_composite_string(&mut self, node: &'ast CompositeString<'arena>, _: &mut ()) {
        let (left, right) = match node {
            CompositeString::Document(node) => return self.document(node),
            CompositeString::ShellExecute(node) => (&node.left_backtick, &node.right_backtick),
            CompositeString::Interpolated(node) => {
                (&node.left_double_quote, &node.right_double_quote)
            }
        };
        let within = Span {
            start: span_of(left).end,
            end: span_of(right).start,
        };
        self.literals(within, node.parts().nodes, Quotes::Double, 0);
    }

    fn walk_in_closing_tag(&mut self, _: &'ast ClosingTag, _: &mut ()) {
        self.leaves_php = true;
    }
}

/// What stands around a text now, which decides what a backslash in it means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quotes {
    /// Double quotes, or the backticks of a command.
    Double,
    Heredoc,
    /// Nothing in it has a meaning.
    None,
}

impl Quotes {
    /// The same text for between double quotes, on one line. Each line loses `indent` characters
    /// at its start.
    fn written(self, text: &str, indent: usize, starts_a_line: bool) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        let mut gone = if starts_a_line { indent } else { 0 };
        while let Some(c) = chars.next() {
            if gone > 0 && matches!(c, ' ' | '\t') {
                gone -= 1;
                continue;
            }
            gone = 0;
            match c {
                '\n' => {
                    out.push_str("\\n");
                    gone = indent;
                }
                '\r' => out.push_str("\\r"),
                '\\' if self == Quotes::None => out.push_str("\\\\"),
                '$' if self == Quotes::None => out.push_str("\\$"),
                '\\' => match chars.next_if(|next| !LINE_ENDS.contains(next)) {
                    // A heredoc keeps the backslash before a quote.
                    Some('"') if self == Quotes::Heredoc => out.push_str("\\\\\\\""),
                    Some(next) => out.extend(['\\', next]),
                    None => out.push_str("\\\\"),
                },
                '"' if self != Quotes::Double => out.push_str("\\\""),
                c => out.push(c),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_goes_on_one_line() {
        for (code, expected) in [
            ("$a", "$a"),
            ("$a\n  + $b", "$a   + $b"),
            ("$a\r\n+ $b", "$a  + $b"),
            ("$a // b\n+ 1 # c\n", "$a   + 1   "),
            ("'http://a'", "'http://a'"),
            ("'a\n$b \\\\ \\' \\n \"'", r#""a\n\$b \\ ' \\n \"""#),
            ("b'a\nb'", r#"b"a\nb""#),
            (
                "\"a\n\\\"$b[0]\n{$c['\n']}\\\\\"",
                r#""a\n\"$b[0]\n{$c["\n"]}\\""#,
            ),
            ("\"a\\\nb\r\n\"", r#""a\\\nb\r\n""#),
            ("`a\n$b`", r"`a\n$b`"),
            ("return $a\n;", "return $a ;"),
            ("break 2 // a\n", "break 2   "),
        ] {
            assert_eq!(one_line(code).as_deref(), Some(expected), "{code}");
        }
    }

    #[test]
    fn a_heredoc_goes_between_quotes() {
        for (code, expected) in [
            ("<<<A\nA", r#""""#),
            ("<<<A\n\nA", r#""""#),
            ("<<<A\nb\nA . 'c'", r#""b" . 'c'"#),
            (
                "<<<\"A\"\n  b \"c\" \\\"\n    d\\\\\n\n  A",
                r#""b \"c\" \\\"\n  d\\\n""#,
            ),
            ("<<<A\r\n\tb\r\n\tA", r#""b""#),
            (
                "f(<<<A\n  {$b['c']} d\n  $e[1]\n   $f->g\n  A)",
                r#"f("{$b['c']} d\n$e[1]\n $f->g")"#,
            ),
            ("<<<A\n$b\nA", r#""$b""#),
            ("<<<'A'\n $b \\n \"{$c}\"\n A", r#""\$b \\n \"{\$c}\"""#),
            ("<<<A\n a {$b[<<<B\n  c\n  B]}\n A", r#""a {$b["c"]}""#),
        ] {
            assert_eq!(one_line(code).as_deref(), Some(expected), "{code}");
        }
    }

    #[test]
    fn text_outside_of_the_code_keeps_its_lines() {
        assert_eq!(one_line("function () { ?>\na<?php }"), None);
        let code = "function () { ?>a<?php }";
        assert_eq!(one_line(code).as_deref(), Some(code));
    }
}
