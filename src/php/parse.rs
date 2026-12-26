//! The one place where Chaos parses PHP. The parser refuses what is nested too deep by itself,
//! but not a long chain, and no walk over its tree can. A stack that overflows cannot be caught,
//! so source is checked for depth first, and work on a tree runs on a thread with a large stack.

use crate::find::{FindError, SyntaxFailure};
use crate::mutant::Span;
use mago_database::file::FileId;
use mago_span::HasSpan;
use mago_syntax::cst::Program;
use mago_syntax::error::ParseError;
use mago_syntax::lexer::Lexer;
use mago_syntax::parser::parse_file_content_with_settings;
use mago_syntax::settings::{LexerSettings, ParserSettings};
use mago_syntax::token::TokenKind;
use mago_syntax_core::input::Input;

/// Room for the deepest tree that `check_depth` lets through, with room to spare: see
/// `the_deepest_source_that_is_let_through_fits_the_stack`.
pub const STACK_BYTES: usize = 512 * 1024 * 1024;

/// How deep source can be nested. A bracket counts for more than what stands between two, since
/// the parser goes through several calls for it.
const MAX_DEPTH: usize = 20_000;
const BRACKET: usize = 5;

const TOO_DEEP: &str = "the code is nested too deep";

/// Holds the tree of a file.
pub type Arena = mago_allocator::LocalArena;

#[derive(Debug)]
pub struct Parsed<'a> {
    pub program: &'a Program<'a>,
    /// In the order of the source.
    pub comments: Vec<Span>,
}

/// Where a part of the tree stands in the source.
pub fn span_of(node: &impl HasSpan) -> Span {
    let span = node.span();
    Span {
        start: span.start.offset as usize,
        end: span.end.offset as usize,
    }
}

/// What stands before the `<?php` that `text` ends with. PHP takes that in capitals as well.
pub fn before_opening_tag(text: &str) -> Option<&str> {
    const TAG: &str = "<?php";
    let (before, tag) = text.split_at_checked(text.len().checked_sub(TAG.len())?)?;
    tag.eq_ignore_ascii_case(TAG).then_some(before)
}

/// Parses `source`, refusing what is nested too deep and every file with a syntax error. Call
/// it on a thread made with `STACK_BYTES`.
pub fn parse<'a>(arena: &'a Arena, source: &str) -> Result<Parsed<'a>, FindError> {
    check_depth(source).map_err(FindError::Syntax)?;
    parse_as(arena, source, true)
        // Where PHP does not know `<?`, it is text, as in `<?xml`.
        .or_else(|failure| parse_as(arena, source, false).map_err(|_| failure))
        .map_err(FindError::Syntax)
}

fn parse_as<'a>(
    arena: &'a Arena,
    source: &str,
    enable_short_tags: bool,
) -> Result<Parsed<'a>, SyntaxFailure> {
    let settings = ParserSettings {
        lexer: LexerSettings { enable_short_tags },
        ..ParserSettings::default()
    };
    let file = FileId::zero();
    let program = parse_file_content_with_settings(arena, file, source.as_bytes(), settings);
    if let Some(error) = program.errors.first() {
        let message = match error {
            ParseError::RecursionLimitExceeded(_) => TOO_DEEP.to_string(),
            error => error.to_string(),
        };
        return Err(SyntaxFailure {
            line: line_of(source, span_of(error).start),
            message,
        });
    }
    let comments = (program.trivia.iter())
        .filter(|trivia| trivia.kind.is_comment())
        .map(span_of)
        .collect();
    Ok(Parsed { program, comments })
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = &source.as_bytes()[..offset.min(source.len())];
    let newlines = before.iter().filter(|b| **b == b'\n').count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

/// Whether what stands before a closing brace goes on with this.
fn goes_on(kind: TokenKind) -> bool {
    kind.is_infix()
        || kind.is_postfix()
        || matches!(
            kind,
            TokenKind::Else
                | TokenKind::ElseIf
                | TokenKind::Catch
                | TokenKind::Finally
                | TokenKind::While
                | TokenKind::LeftParenthesis
                | TokenKind::LeftBracket
                | TokenKind::MinusGreaterThan
                | TokenKind::QuestionMinusGreaterThan
                | TokenKind::ColonColon
                | TokenKind::Question
                | TokenKind::Colon
        )
}

/// A rough count that only has to catch what could overflow the stack: brackets, and all that
/// stands between two separators. A wrong guess on odd source costs a false refusal at worst,
/// and only when it is extreme.
fn check_depth(source: &str) -> Result<(), SyntaxFailure> {
    let input = Input::new(FileId::zero(), source.as_bytes());
    let mut lexer = Lexer::new(input, LexerSettings::default());
    // What stood before each bracket that is open, and how deep all of them are together.
    let mut around: Vec<usize> = Vec::new();
    let mut outer = 0;
    // What stands before this in the same part of the code.
    let mut links = 0;
    let mut closed_brace = false;
    // The parser tells what the lexer cannot read.
    while let Some(Ok(token)) = lexer.advance() {
        let kind = token.kind;
        if kind.is_trivia() {
            continue;
        }
        if std::mem::take(&mut closed_brace) && !goes_on(kind) {
            links = 0;
        }
        match kind {
            TokenKind::LeftParenthesis
            | TokenKind::LeftBracket
            | TokenKind::LeftBrace
            | TokenKind::DollarLeftBrace
            | TokenKind::HashLeftBracket => {
                around.push(links);
                outer += links + BRACKET;
                links = 0;
            }
            TokenKind::RightParenthesis | TokenKind::RightBracket | TokenKind::RightBrace => {
                if let Some(before) = around.pop() {
                    outer -= before + BRACKET;
                    links = before + 1;
                }
                closed_brace = kind == TokenKind::RightBrace;
            }
            TokenKind::Comma
            | TokenKind::Semicolon
            | TokenKind::OpenTag
            | TokenKind::EchoTag
            | TokenKind::ShortOpenTag
            | TokenKind::CloseTag => links = 0,
            _ => links += 1,
        }
        if outer + links > MAX_DEPTH {
            return Err(SyntaxFailure {
                line: line_of(source, token.start.offset as usize),
                message: TOO_DEEP.to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::FindOptions;
    use crate::php::find::find_mutants;
    use crate::stack::on_stack;
    use std::path::Path;

    fn fails(source: &str) -> Option<SyntaxFailure> {
        match parse(&Arena::new(), source) {
            Ok(_) => None,
            Err(FindError::Syntax(failure)) => Some(failure),
            Err(other) => panic!("{other}"),
        }
    }

    #[test]
    fn a_syntax_error_names_its_line() {
        let error = fails("<?php\r\n$a = 1;\r\n$b = = 2;\r\n").unwrap();
        assert_eq!(error.line, 3, "{error}");
        assert!(error.to_string().starts_with("syntax error on line 3: "));
    }

    #[test]
    fn strange_starts_are_no_errors() {
        for source in [
            "",
            "text only",
            "\u{feff}<?php $a = 1;",
            "#!/usr/bin/env php\n<?php $a = 1;\n",
            "<p><?= $a ?></p>\n<?php if ($a): ?>b<?php endif ?>\n",
            "<?xml version=\"1.0\"?>\n<a><?php echo 1; ?></a>",
            "<?php\ndeclare(strict_types=1);\nnamespace A { const B = 1; } namespace C { }",
        ] {
            assert_eq!(fails(source), None, "{source}");
        }
    }

    #[test]
    fn a_million_open_brackets_are_refused() {
        for bracket in ["(", "[", "{"] {
            let error = fails(&format!("<?php\n$a = {}", bracket.repeat(1_000_000))).unwrap();
            assert_eq!(
                error.to_string(),
                "syntax error on line 2: the code is nested too deep"
            );
        }
    }

    /// Each nests by itself: what stands before it, one level, what closes one, and what is
    /// inside of all. The parser refuses the ones that go through its own recursion.
    const SHAPES: [(&str, &str, &str, &str); 24] = [
        ("$a = ", "(", ")", "1"),
        ("$a = ", "[", "]", "1"),
        ("$a = ", "f(", ")", "1"),
        ("$a = ", "function () { return ", ";}", "1"),
        ("$a = ", "fn () => ", "", "1"),
        ("$a = ", "!", "", "$b"),
        ("$a = ", "$b + ", "", "1"),
        ("$a = ", "$b . ", "", "1"),
        ("$a = ", "$b && ", "", "1"),
        ("$a = ", "$b ?? ", "", "1"),
        ("$a = ", "$b ** ", "", "1"),
        ("$a = ", "$b = ", "", "1"),
        ("$a = ", "$b ?: ", "", "1"),
        ("$a = $b", "->c", "", ""),
        ("$a = $b", "?->c()", "", ""),
        ("$a = $b", "[0]", "", ""),
        ("$a = $b", "(1)", "", ""),
        ("$a = ", "match (1) { default => ", "}", "1"),
        ("$a = ", "$", "", "$b"),
        ("$a = 1", " |> f(...)", "", ""),
        ("", "{", "}", "f();"),
        ("", "if ($a) f(); else ", "", "f();"),
        ("", "while ($a) ", "", "f();"),
        ("$a = function (): ", "(A&B)|", "", "C {}"),
    ];

    fn nested((before, open, close, inside): (&str, &str, &str, &str), levels: usize) -> String {
        let (open, close) = (open.repeat(levels), close.repeat(levels));
        format!("<?php\n{before}{open}{inside}{close};")
    }

    #[test]
    fn the_deepest_source_that_is_let_through_fits_the_stack() {
        for shape in SHAPES {
            let (mut fits, mut refused) = (1, MAX_DEPTH + 1);
            while refused - fits > 1 {
                let middle = fits.midpoint(refused);
                match check_depth(&nested(shape, middle)) {
                    Ok(()) => fits = middle,
                    Err(_) => refused = middle,
                }
            }
            assert!(fits > 1000, "{shape:?} only {fits} deep");
            let options = FindOptions {
                strings: true,
                ..FindOptions::default()
            };
            match find_mutants(&nested(shape, fits), Path::new("a.php"), &options) {
                Ok(_) => {}
                Err(FindError::Syntax(error)) if error.message == TOO_DEEP => {}
                Err(error) => panic!("{shape:?}: {error}"),
            }
        }
    }

    #[test]
    fn too_deep_source_is_refused_and_names_the_line() {
        for shape in SHAPES {
            let source = nested(shape, 100_000);
            match find_mutants(&source, Path::new("a.php"), &FindOptions::default()) {
                Err(FindError::Syntax(error)) => {
                    let told = (error.line, error.message.as_str());
                    assert_eq!(told, (2, TOO_DEEP), "{shape:?}");
                }
                _ => panic!("{shape:?} is not refused"),
            }
        }
    }

    #[test]
    fn long_files_are_not_deep() {
        for line in [
            "$a = $b->c(1, 2)['d'] . \"e {$f} g\";\n",
            "if ($a) { b(); } elseif ($c) { d(); } else { e(); }\n",
            "function a(int $b): ?string { return null; }\n",
            "foreach ($a as $b => $c) { d($b); }\n",
            "try { a(); } catch (B $c) { } finally { d(); }\n",
            "do { a(); } while ($b);\n",
            "$a = ['b' => 1, 'c' => [2, 3]];\n",
            "/** (((( */ // ((((\n",
            "?><p>((((</p><?= $a ?><?php\n",
        ] {
            let source = format!("<?php\n{}", line.repeat(50_000));
            assert_eq!(check_depth(&source), Ok(()), "{line}");
        }
        let methods = "/** a */ #[B] public function c(): void { d(); }\n".repeat(20_000);
        assert_eq!(
            check_depth(&format!("<?php class A {{ {methods} }}")),
            Ok(())
        );
        let items = "'a' => ['b', 'c'],\n".repeat(50_000);
        assert_eq!(check_depth(&format!("<?php return [{items}];")), Ok(()));
    }

    #[test]
    fn a_thread_can_have_this_stack() {
        assert_eq!(on_stack(STACK_BYTES, || 1), Ok(1));
    }
}
