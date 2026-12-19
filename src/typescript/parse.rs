//! The one place where Chaos parses TypeScript and JavaScript. The parser and every walk over
//! its tree recurse, and a stack that overflows cannot be caught. So source is checked for
//! depth first, and work on a tree runs on a thread with a large stack.

use crate::find::SyntaxFailure;
use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_parser::Parser;
use oxc_span::SourceType;
use std::path::Path;

/// Room for the deepest tree that `check_depth` lets through, with room to spare: see
/// `the_deepest_source_that_is_let_through_fits_the_stack`.
pub const STACK_BYTES: usize = 512 * 1024 * 1024;

/// How deep source can be nested. Brackets count for more than operators, since the parser
/// goes through every level of precedence for each.
const MAX_DEPTH: usize = 10_000;
const BRACKET: usize = 5;

/// Words that nest what follows them without a bracket.
const NESTING_WORDS: [&str; 16] = [
    "as",
    "await",
    "delete",
    "do",
    "else",
    "for",
    "if",
    "in",
    "instanceof",
    "new",
    "satisfies",
    "typeof",
    "void",
    "while",
    "with",
    "yield",
];

/// Words after which a `/` starts a regular expression.
const BEFORE_REGEX: [&str; 12] = [
    "await",
    "case",
    "delete",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "return",
    "typeof",
    "void",
    "yield",
];

/// Parses `source`, refusing what is nested too deep and every file with a syntax error. Call
/// it on a thread made with `STACK_BYTES`.
pub fn parse<'a>(
    allocator: &'a Allocator,
    source: &'a str,
    path: &Path,
) -> Result<Program<'a>, SyntaxFailure> {
    let mut kind = SourceType::from_path(path).map_err(|error| SyntaxFailure {
        line: 1,
        message: error.to_string(),
    })?;
    // Plenty of projects have JSX in their `.js` files.
    if !kind.is_typescript() {
        kind = kind.with_jsx(true);
    }
    check_depth(source, kind.is_jsx())?;
    let failure = match parse_as(allocator, source, kind) {
        Ok(program) => return Ok(program),
        Err(failure) => failure,
    };
    // Some code is only allowed outside a module, such as a `return` at the top.
    parse_as(allocator, source, kind.with_commonjs(true)).map_err(|_| failure)
}

fn parse_as<'a>(
    allocator: &'a Allocator,
    source: &'a str,
    kind: SourceType,
) -> Result<Program<'a>, SyntaxFailure> {
    let parsed = Parser::new(allocator, source, kind).parse();
    match parsed.diagnostics.errors().next() {
        Some(error) => Err(SyntaxFailure {
            line: (error.labels.first())
                .map_or(1, |label| line_of(source, label.offset() as usize)),
            message: error.message.to_string(),
        }),
        None if parsed.fatal_error => Err(SyntaxFailure {
            line: 1,
            message: "the file cannot be read as code".to_string(),
        }),
        None => Ok(parsed.program),
    }
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = &source.as_bytes()[..offset.min(source.len())];
    let newlines = before.iter().filter(|b| **b == b'\n').count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

/// Words that go on with what stands on the line before them, whatever that is.
const CONTINUING: [&str; 5] = ["as", "else", "in", "instanceof", "satisfies"];

/// What the scan has just passed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Passed {
    /// A `/` here starts a regular expression.
    Operator,
    Value,
    ClosingBrace,
}

/// What the scan is inside of, with the links before it.
enum Around {
    /// A JSX element, or what looks like one.
    Element(usize),
    Bracket(usize),
    Template(usize),
}

/// A rough scan that only has to catch what could overflow the stack. A wrong guess on odd
/// source costs a false refusal at worst, and only when it is extreme.
fn check_depth(source: &str, jsx: bool) -> Result<(), SyntaxFailure> {
    let bytes = source.as_bytes();
    let mut around: Vec<Around> = Vec::new();
    // Operators and the like since the last separator here, and all that is around.
    let (mut links, mut outer) = (0usize, 0usize);
    let mut passed = Passed::Operator;
    let mut fresh_line = false;
    // The links before the last semicolon: an `else` goes on with what stands before it.
    let mut ended = 0usize;
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if let Some(Around::Template(before)) = around.last() {
            match b {
                b'\\' => i += 1,
                b'`' => {
                    links = *before;
                    outer -= links;
                    around.pop();
                    passed = Passed::Value;
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    i += 1;
                    around.push(Around::Bracket(0));
                    outer += BRACKET;
                    passed = Passed::Operator;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        match b {
            // `</a>` or `/>`.
            b'<' | b'/'
                if in_element(&around)
                    && bytes.get(i + 1) == Some(if b == b'<' { &b'/' } else { &b'>' }) =>
            {
                if let Some(Around::Element(before)) = around.pop() {
                    links = before;
                    outer -= links + BRACKET;
                }
                i = (bytes[i..].iter())
                    .position(|b| *b == b'>')
                    .map_or(bytes.len(), |n| i + n);
                passed = Passed::Value;
            }
            // A shift, whose second half looks like the start of an element.
            b'<' if passed == Passed::Value && bytes.get(i + 1) == Some(&b'<') => {
                i += 1;
                links += 1;
                passed = Passed::Operator;
            }
            b'<' if jsx
                && (passed == Passed::Operator || in_element(&around))
                && (bytes.get(i + 1))
                    .is_some_and(|b| *b == b'>' || is_name(*b) && !b.is_ascii_digit()) =>
            {
                around.push(Around::Element(links));
                outer += links + BRACKET;
                links = 0;
            }
            b'\'' | b'"' if in_element(&around) && bytes[i - 1] != b'=' => {}
            b'/' | b'`' | b'(' | b')' | b'[' | b']' if in_element(&around) => {}
            b'(' | b'[' | b'{' => {
                around.push(Around::Bracket(links));
                outer += links + BRACKET;
                links = 0;
                passed = Passed::Operator;
            }
            b')' | b']' | b'}' => {
                // A cast looks like an element that is never closed.
                while let Some(Around::Element(before) | Around::Bracket(before)) = around.last() {
                    links = *before;
                    outer -= links + BRACKET;
                    if let Some(Around::Bracket(_)) = around.pop() {
                        break;
                    }
                }
                passed = match b {
                    b'}' => Passed::ClosingBrace,
                    _ => Passed::Value,
                };
            }
            b'`' => {
                around.push(Around::Template(links));
                outer += links;
                links = 0;
            }
            b'\'' | b'"' => {
                i = end_of_text(bytes, i + 1, b);
                passed = Passed::Value;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = end_of_line(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = source[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |n| i + n + 4);
                continue;
            }
            b'/' if passed != Passed::Value => {
                i = end_of_regex(bytes, i + 1);
                passed = Passed::Value;
            }
            b';' | b',' => {
                ended = links;
                links = 0;
                passed = Passed::Operator;
            }
            _ if is_name(b) => {
                let end = (bytes[i..].iter())
                    .position(|b| !is_name(*b))
                    .map_or(bytes.len(), |n| i + n);
                let word = &source[i..end];
                let nests = NESTING_WORDS.contains(&word);
                // A new statement, also without a semicolon before it. After a brace it needs no
                // line of its own: minified code has everything on one.
                if match passed {
                    Passed::Operator => false,
                    Passed::Value => fresh_line && !nests,
                    Passed::ClosingBrace => !CONTINUING.contains(&word),
                } {
                    links = 0;
                }
                if word == "else" {
                    links = links.max(ended);
                }
                links += usize::from(nests);
                passed = if BEFORE_REGEX.contains(&word) {
                    Passed::Operator
                } else {
                    Passed::Value
                };
                i = end - 1;
            }
            b'\n' => {
                fresh_line = true;
                i += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            b'#' | b'@' | b'\\' => {}
            _ => {
                links += 1;
                passed = Passed::Operator;
            }
        }
        if outer + links > MAX_DEPTH {
            return Err(SyntaxFailure {
                line: line_of(source, i),
                message: "the code is nested too deep".to_string(),
            });
        }
        fresh_line = false;
        i += 1;
    }
    Ok(())
}

/// Whether what stands right here is the tag of a JSX element or the text in it.
fn in_element(around: &[Around]) -> bool {
    matches!(around.last(), Some(Around::Element(_)))
}

/// Anything outside ASCII can only be part of a name here.
fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80
}

fn end_of_line(bytes: &[u8], from: usize) -> usize {
    (bytes[from..].iter())
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |n| from + n)
}

/// The offset of the closing quote, or of the last byte of the line when there is none.
fn end_of_text(bytes: &[u8], mut at: usize, quote: u8) -> usize {
    while let Some(&b) = bytes.get(at) {
        match b {
            b'\\' => at += 1,
            b'\n' => return at - 1,
            b if b == quote => return at,
            _ => {}
        }
        at += 1;
    }
    at
}

/// The same for the closing slash. A slash between `[` and `]` does not close.
fn end_of_regex(bytes: &[u8], mut at: usize) -> usize {
    let mut in_class = false;
    while let Some(&b) = bytes.get(at) {
        match b {
            b'\\' => at += 1,
            b'\n' => return at - 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return at,
            _ => {}
        }
        at += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::on_stack;

    fn fails(source: &str, path: &str) -> Option<SyntaxFailure> {
        let allocator = Allocator::default();
        parse(&allocator, source, Path::new(path)).err()
    }

    #[test]
    fn every_extension_is_read_as_what_it_is() {
        let typed = "const a = b as string;\n";
        for path in ["a.ts", "a.tsx", "a.mts", "a.cts"] {
            assert_eq!(fails(typed, path), None, "{path}");
        }
        let element = "export const a = <b c=\"d\">e</b>;\n";
        for path in ["a.tsx", "a.jsx", "a.js", "a.mjs"] {
            assert_eq!(fails(element, path), None, "{path}");
        }
        // Only without JSX is this a cast.
        assert_eq!(fails("const a = <string>b;\n", "a.ts"), None);
        assert!(fails(typed, "a.js").is_some());
        assert_eq!(fails("const a = require('a');\nreturn;\n", "a.js"), None);
        assert_eq!(fails("with (a) b();\n", "a.cjs"), None);
        assert_eq!(fails("await a;\n", "a.mjs"), None);
    }

    #[test]
    fn a_syntax_error_names_its_line() {
        let error = fails("const a = 1;\r\n\r\nconst = 2;\r\n", "a.ts").unwrap();
        assert_eq!(error.line, 3, "{error}");
        assert!(error.to_string().starts_with("syntax error on line 3: "));
    }

    #[test]
    fn strange_starts_are_no_errors() {
        assert_eq!(fails("\u{feff}const a = 1;\n", "a.ts"), None);
        assert_eq!(fails("#!/usr/bin/env node\nconst a = 1;\n", "a.ts"), None);
        assert_eq!(fails("", "a.ts"), None);
    }

    /// Each shape nests by itself, some of them without a bracket.
    const SHAPES: [(&str, &str, &str); 16] = [
        ("a = ", "(", ")"),
        ("a = ", "[", "]"),
        ("a = ", "{a:", "}"),
        ("a = ", "f(", ")"),
        ("a = ", "`${", "}`"),
        ("a = ", "a => {", "}"),
        ("", "{", "}"),
        ("a = ", "!", ""),
        ("a = ", "a+", ""),
        ("a = ", "a.", ""),
        ("a = ", "a=>", ""),
        ("a = ", "a?b:", ""),
        ("a = ", "a**", ""),
        ("", "if(a)b;else ", ""),
        ("a = ", "typeof ", ""),
        ("a = ", "<a>", "</a>"),
    ];

    fn nested((start, open, close): (&str, &str, &str), levels: usize) -> String {
        let inner = if start.is_empty() && close == "}" {
            ""
        } else {
            "a"
        };
        format!(
            "{start}{}{inner}{}",
            open.repeat(levels),
            close.repeat(levels)
        )
    }

    #[test]
    fn the_deepest_source_that_is_let_through_fits_the_stack() {
        for shape in SHAPES {
            let (mut fits, mut refused) = (1, MAX_DEPTH + 1);
            while refused - fits > 1 {
                let middle = fits.midpoint(refused);
                match check_depth(&nested(shape, middle), true) {
                    Ok(()) => fits = middle,
                    Err(_) => refused = middle,
                }
            }
            assert!(fits > 1000, "{shape:?} only {fits} deep");
            let source = nested(shape, fits);
            let options = crate::find::FindOptions {
                strings: true,
                ..Default::default()
            };
            let path = Path::new("a.tsx");
            let found = crate::typescript::find::find_mutants(&source, path, &options);
            assert!(found.is_ok(), "{shape:?}: {:?}", found.err());
        }
    }

    #[test]
    fn too_deep_source_is_refused_and_names_the_line() {
        for shape in SHAPES {
            let error = check_depth(&format!("\n{}", nested(shape, 100_000)), true);
            let error = error.expect_err(shape.1);
            assert_eq!(error.line, 2, "{shape:?}");
            assert!(error.message.contains("too deep"), "{shape:?}");
        }
    }

    #[test]
    fn long_files_are_not_deep() {
        for line in [
            "const a = b.c + `(${d})` / 2;\n",
            "const a = b.c + `(${d})` / 2\n",
            "a.b(c => !c)\nif (a) {\n  b.c()\n} else {}\n",
            "if (a) { b(); } else { c(/[(/]\\/(/); }\n",
            "a = <b c=\"it's\">don't (</b>;\n",
            "a(b<<c,d<<2,(e)<<f);b<<=c;",
            "if(a){b()}if(c+d){e()}else{f()}for(;;){}",
            "a(<b c=\"d\">don't<br/> e = <i>f</i> {g} </b>)\n",
            "a = \"(((\" + '[[[' /* ((( */; // (((\n",
        ] {
            assert_eq!(check_depth(&line.repeat(50_000), true), Ok(()), "{line}");
        }
    }

    #[test]
    fn a_thread_can_have_this_stack() {
        assert_eq!(on_stack(STACK_BYTES, || 1), Ok(1));
    }
}
