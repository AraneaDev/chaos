//! The one place where Chaos parses Rust. No parser and no walk over a tree can go down without
//! end, and a stack that overflows cannot be caught, so source is checked for depth first, and
//! work on a tree runs on a thread with a large stack.

use crate::find::{FindError, SyntaxFailure};
use crate::mutant::Span;
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::borrow::Cow;
use syn::spanned::Spanned;

/// Room for the deepest tree that `tokens_of` lets through, with room to spare: see
/// `the_deepest_rust_that_is_let_through_does_not_overflow` in `tests/deep_nesting.rs`.
pub const STACK_BYTES: usize = 1024 * 1024 * 1024;

/// How deep source can be nested. A bracket counts for more than what stands between two, since
/// the parser goes through many calls for it.
const MAX_DEPTH: usize = 20_000;
const BRACKET: usize = 10;

const TOO_DEEP: &str = "the code is nested too deep";

const BOM: &str = "\u{feff}";

/// Keywords that hold what stands behind them.
const HOLDS: [&str; 20] = [
    "as", "async", "break", "const", "dyn", "else", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "move", "mut", "return", "unsafe", "where", "while",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
    /// A text, a character or a number.
    Literal,
    Other,
}

/// Brackets are tokens too, and `&&` is two of them. Comments are none, also not the ones that
/// document something.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Token {
    pub span: Span,
    pub kind: TokenKind,
}

pub(crate) struct Parsed {
    pub file: syn::File,
    /// In the order of the source.
    pub tokens: Vec<Token>,
}

/// Parses `source`, refusing what is nested too deep and every file with a syntax error. Call
/// it on a thread made with `STACK_BYTES`.
pub fn parse(source: &str) -> Result<syn::File, FindError> {
    read(source).map(|parsed| parsed.file)
}

pub(crate) fn read(source: &str) -> Result<Parsed, FindError> {
    let failure = |start: usize, message: String| {
        FindError::Syntax(SyntaxFailure {
            line: line_of(source, start),
            message,
        })
    };
    let code = without_first_line(source);
    let stream: TokenStream = code.parse().map_err(|error: proc_macro2::LexError| {
        // Such as a million opening brackets and nothing else.
        let message = if opened(&code) * BRACKET > MAX_DEPTH {
            TOO_DEEP.to_string()
        } else {
            error.to_string()
        };
        failure(error.span().byte_range().start, message)
    })?;
    let tokens =
        tokens_of(stream.clone(), source).map_err(|at| failure(at, TOO_DEEP.to_string()))?;
    let file = syn::parse2(stream).map_err(|error| {
        // Without a place it is the end of the file.
        let range = error.span().byte_range();
        let at = if range.is_empty() {
            source.trim_end().len()
        } else {
            range.start
        };
        failure(at, error.to_string())
    })?;
    Ok(Parsed { file, tokens })
}

/// Where a part of the tree stands in the source. This goes over all tokens of that part.
pub(crate) fn span_of(node: &impl Spanned) -> Span {
    place_of(node.span())
}

pub(crate) fn place_of(span: proc_macro2::Span) -> Span {
    let range = span.byte_range();
    Span {
        start: range.start,
        end: range.end,
    }
}

/// Blanks in the place of a byte order mark and of a `#!` line, so that all else stays where it is.
fn without_first_line(source: &str) -> Cow<'_, str> {
    let bom = if source.starts_with(BOM) {
        BOM.len()
    } else {
        0
    };
    let code = &source[bom..];
    let line = match code.strip_prefix("#!") {
        Some(rest) if !starts_with_bracket(rest) => code.find('\n').unwrap_or(code.len()),
        _ => 0,
    };
    match bom + line {
        0 => Cow::Borrowed(source),
        end => Cow::Owned(" ".repeat(end) + &source[end..]),
    }
}

/// `#!` and then a `[` is an attribute, also with a comment between them.
fn starts_with_bracket(mut code: &str) -> bool {
    loop {
        code = code.trim_start();
        let comment = if code.starts_with("//") {
            code.find('\n')
        } else if code.starts_with("/*") {
            code.find("*/").map(|at| at + 2)
        } else {
            return code.starts_with('[');
        };
        let Some(end) = comment else {
            return false;
        };
        code = &code[end..];
    }
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = &source.as_bytes()[..offset.min(source.len())];
    let newlines = before.iter().filter(|b| **b == b'\n').count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

/// How many brackets are open at once at most, without regard for texts and comments.
fn opened(code: &str) -> usize {
    let (mut open, mut most) = (0usize, 0);
    for byte in code.bytes() {
        match byte {
            b'(' | b'[' | b'{' => open += 1,
            b')' | b']' | b'}' => open = open.saturating_sub(1),
            _ => {}
        }
        most = most.max(open);
    }
    most
}

/// The tokens between two brackets, or of the whole file.
struct Level {
    rest: proc_macro2::token_stream::IntoIter,
    close: Option<Span>,
    /// How many tokens can each hold the next one, in the statement or item at hand.
    links: usize,
    last: Last,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    /// `=>`, behind which a block is the end of an arm.
    Arrow,
    /// A block, which can be the end of a statement.
    Block,
    /// A block that is the end of an arm.
    Arm,
    Equals,
    Other,
}

/// All tokens in one list, or where the source is nested too deep. Goes down without calling
/// itself.
pub(super) fn tokens_of(stream: TokenStream, source: &str) -> Result<Vec<Token>, usize> {
    let level = |stream: TokenStream, close| Level {
        rest: stream.into_iter(),
        close,
        links: 0,
        last: Last::Other,
    };
    let mut tokens = Vec::new();
    let mut push = |span: Span, kind: TokenKind| tokens.push(Token { span, kind });
    let mut depth = 0;
    let mut levels = vec![level(stream, None)];
    while let Some(current) = levels.last_mut() {
        let Some(token) = current.rest.next() else {
            depth -= current.links;
            if let Some(close) = current.close {
                push(close, TokenKind::Other);
                depth -= BRACKET;
            }
            levels.pop();
            continue;
        };
        let goes_on = match &token {
            TokenTree::Punct(sign) => !matches!(sign.as_char(), ',' | ';' | '#'),
            TokenTree::Ident(word) => *word == "else" || *word == "as",
            TokenTree::Group(group) => group.delimiter() != Delimiter::Brace,
            TokenTree::Literal(_) => false,
        };
        let is_separator =
            matches!(&token, TokenTree::Punct(sign) if matches!(sign.as_char(), ',' | ';'));
        let is_end = match current.last {
            Last::Arm => true,
            Last::Block => !goes_on,
            _ => false,
        };
        if is_separator || is_end {
            depth -= current.links;
            current.links = 0;
        }
        let before = std::mem::replace(&mut current.last, Last::Other);
        let place = place_of(token.span());
        // `/// a` is read as `#[doc = " a"]`, with each token where the comment is.
        if ["//", "/*"]
            .iter()
            .any(|c| source[place.start..].starts_with(c))
        {
            continue;
        }
        let links = match token {
            TokenTree::Group(group) => {
                if group.delimiter() == Delimiter::Brace {
                    current.last = if before == Last::Arrow {
                        Last::Arm
                    } else {
                        Last::Block
                    };
                }
                current.links += 1;
                push(place_of(group.span_open()), TokenKind::Other);
                let close = place_of(group.span_close());
                levels.push(level(group.stream(), Some(close)));
                1 + BRACKET
            }
            TokenTree::Punct(sign) => {
                push(place, TokenKind::Other);
                current.last = match sign.as_char() {
                    '=' => Last::Equals,
                    '>' if before == Last::Equals => Last::Arrow,
                    _ => Last::Other,
                };
                current.links += usize::from(!is_separator);
                usize::from(!is_separator)
            }
            TokenTree::Ident(word) => {
                push(place, TokenKind::Other);
                let holds = usize::from(HOLDS.iter().any(|keyword| word == keyword));
                current.links += holds;
                holds
            }
            TokenTree::Literal(_) => {
                push(place, TokenKind::Literal);
                0
            }
        };
        depth += links;
        if depth > MAX_DEPTH {
            return Err(place.start);
        }
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::on_stack;

    fn refused(source: &str) -> SyntaxFailure {
        match on_stack(STACK_BYTES, || parse(source).map(drop)).unwrap() {
            Err(FindError::Syntax(failure)) => failure,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_syntax_error_is_told_with_its_line() {
        for (source, line) in [
            ("fn a() {\n\n  let x = ;\n}\n", 3),
            ("\u{feff}fn a() {\r\n  1 +\r\n}\r\n", 3),
            ("#!/usr/bin/env x\nfn a() { \"é\n", 2),
            ("fn a() {}\nfn b()\n\n", 2),
            ("fn a() {\n", 1),
        ] {
            assert_eq!(refused(source).line, line, "{source}");
        }
    }

    #[test]
    fn everything_stays_where_it_is_in_the_file() {
        for before in [
            "",
            "\u{feff}",
            "#!/usr/bin/env é\n",
            "\u{feff}#! x\r\n",
            "#![allow(x)]\n",
            "#! /* a */ // b\n [allow(x)]\n",
            "/* ─ é */\r\n",
        ] {
            let source = format!("{before}const É: &str = \"é\"; /// ─\nfn a() {{}}");
            let parsed = read(&source).unwrap_or_else(|error| panic!("{error} in {source}"));
            let texts: Vec<_> = (parsed.tokens.iter())
                .map(|token| &source[token.span.start..token.span.end])
                .collect();
            let own = "const É : & str = \"é\" ; fn a ( ) { }";
            assert!(texts.join(" ").ends_with(own), "{texts:?}");
            let function = parsed.file.items.last().unwrap();
            assert!(source[span_of(function).start..].starts_with("/// ─"));
        }
    }

    #[test]
    fn source_that_is_long_but_not_deep_is_read() {
        for source in [
            "fn a() { if b { c(-1) } else { d } }\n".repeat(20_000),
            "/// A.\n#[b]\npub fn a() {}\n".repeat(20_000),
            format!(
                "static A: [(i32, u8); 1] = [{}];",
                "(-1, 2),".repeat(30_000)
            ),
            format!("fn a() {{ {} }}", "if a == b { c() }\n".repeat(20_000)),
            format!("fn a() {{ {} }}", "a.b(c)?;\n".repeat(20_000)),
            format!(
                "fn a() {{ match a {{ {} }} }}",
                "(A, B) => { c }\n".repeat(20_000)
            ),
        ] {
            assert!(read(&source).is_ok(), "{}", &source[..40]);
        }
    }

    /// Without a thread of its own this would end the tests.
    #[test]
    fn source_that_is_too_deep_is_refused() {
        for (before, link, after) in [
            ("(", "(", ""),
            ("1", "+ 1", ""),
            ("a", ".b()", ""),
            ("", "!", "a"),
            ("", "|| ", "a"),
            ("", "return ", "a"),
            ("a", " as b", ""),
            ("if a {}", " else if a {}", ""),
            ("a", "()", ""),
        ] {
            let source = format!(
                "fn a() {{\n{before}{}{after}\n}}",
                link.repeat(1_000_000 / link.len())
            );
            let failure = refused(&source);
            assert_eq!(failure.message, TOO_DEEP, "{link}");
        }
    }
}
