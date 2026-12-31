//! The one place where Chaos parses TypeScript and JavaScript. The parser and every walk over
//! its tree recurse, and a stack that overflows cannot be caught. So source is checked for
//! depth first, and work on a tree runs on a thread with a large stack.

use crate::find::SyntaxFailure;
use crate::mutant::Span;
use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_parser::config::{NoTokensParserConfig, ParserConfig, TokensParserConfig};
use oxc_parser::{Kind, Parser, ParserReturn};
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
const NESTING_WORDS: [&str; 22] = [
    "as",
    "await",
    "class",
    "delete",
    "do",
    "else",
    "extends",
    "for",
    "if",
    "in",
    "infer",
    "instanceof",
    "keyof",
    "new",
    "readonly",
    "satisfies",
    "typeof",
    "unique",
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
    parse_all(allocator, source, path, NoTokensParserConfig).map(|parsed| parsed.program)
}

/// The same, with each token and where it stands.
pub(crate) fn parse_with_tokens<'a>(
    allocator: &'a Allocator,
    source: &'a str,
    path: &Path,
) -> Result<(Program<'a>, Vec<(Kind, Span)>), SyntaxFailure> {
    parse_all(allocator, source, path, TokensParserConfig).map(with_tokens)
}

/// Of a piece of a file, that does not have to be valid on its own.
pub(crate) fn tokens_of_part<'a>(
    allocator: &'a Allocator,
    code: &'a str,
    path: &Path,
) -> (Program<'a>, Vec<(Kind, Span)>) {
    let kind = kind_of(path).unwrap_or_default();
    let parser = Parser::new(allocator, code, kind).with_config(TokensParserConfig);
    with_tokens(parser.parse())
}

fn with_tokens(parsed: ParserReturn<'_>) -> (Program<'_>, Vec<(Kind, Span)>) {
    let tokens = parsed.tokens.iter().map(|token| {
        let (start, end) = (token.start() as usize, token.end() as usize);
        (token.kind(), Span { start, end })
    });
    let tokens = tokens.collect();
    (parsed.program, tokens)
}

fn kind_of(path: &Path) -> Result<SourceType, SyntaxFailure> {
    let kind = SourceType::from_path(path).map_err(|error| SyntaxFailure {
        line: 1,
        message: error.to_string(),
    })?;
    // Plenty of projects have JSX in their `.js` files.
    Ok(match kind.is_typescript() {
        true => kind,
        false => kind.with_jsx(true),
    })
}

fn parse_all<'a, C: ParserConfig + Copy>(
    allocator: &'a Allocator,
    source: &'a str,
    path: &Path,
    config: C,
) -> Result<ParserReturn<'a>, SyntaxFailure> {
    let kind = kind_of(path)?;
    check_depth(source, kind.is_jsx(), kind.is_typescript())?;
    let failure = match parse_as(allocator, source, kind, config) {
        Ok(parsed) => return Ok(parsed),
        Err(failure) => failure,
    };
    // Some code is only allowed outside a module, such as a `return` at the top.
    parse_as(allocator, source, kind.with_commonjs(true), config).map_err(|_| failure)
}

fn parse_as<'a, C: ParserConfig>(
    allocator: &'a Allocator,
    source: &'a str,
    kind: SourceType,
    config: C,
) -> Result<ParserReturn<'a>, SyntaxFailure> {
    let parsed = Parser::new(allocator, source, kind)
        .with_config(config)
        .parse();
    let error = parsed
        .diagnostics
        .errors()
        .next()
        .map(|error| SyntaxFailure {
            line: (error.labels.first())
                .map_or(1, |label| line_of(source, label.offset() as usize)),
            message: error.message.to_string(),
        });
    match error {
        Some(error) => Err(error),
        None if parsed.fatal_error => Err(SyntaxFailure {
            line: 1,
            message: "the file cannot be read as code".to_string(),
        }),
        None => Ok(parsed),
    }
}

fn line_of(source: &str, offset: usize) -> u32 {
    let before = &source.as_bytes()[..offset.min(source.len())];
    let newlines = before.iter().filter(|b| **b == b'\n').count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

/// Words that go on with what stands before them, also after a brace or on a line of their own.
/// So does the `while` of a `do`.
const CONTINUING: [&str; 8] = [
    "as",
    "catch",
    "else",
    "extends",
    "finally",
    "in",
    "instanceof",
    "satisfies",
];

/// Words after which the same statement or type goes on.
const BEFORE_MORE: [&str; 11] = [
    "abstract",
    "as",
    "asserts",
    "class",
    "extends",
    "infer",
    "is",
    "keyof",
    "readonly",
    "satisfies",
    "unique",
];

/// Words with brackets behind them after which a statement comes.
const HEADS: [&str; 4] = ["for", "if", "while", "with"];

/// What the scan has just passed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Passed {
    /// A `/` here starts a regular expression.
    Operator,
    Value,
    ClosingBrace,
    /// A word after which something has to come: no new statement, and no element.
    Word,
}

/// What the scan is inside of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Around {
    File,
    /// A JSX element, or what looks like one.
    Element,
    /// What could be the arguments of a type. A comparison looks the same.
    Angle,
    Bracket,
    /// The brackets of one of `HEADS`.
    Head,
    /// Those of the `while` of a `do`.
    DoHead,
    Template,
}

impl Around {
    fn cost(self) -> usize {
        match self {
            Around::File | Around::Template => 0,
            Around::Angle => 1,
            _ => BRACKET,
        }
    }
}

/// What nests between two brackets.
#[derive(Clone, Copy)]
struct Level {
    around: Around,
    /// Operators and the like since the last separator.
    links: usize,
    /// Calls and the like that stand right behind each other. The next operator takes all of them
    /// for one value.
    chain: usize,
    /// The links before the separators in this statement: an `else` goes on with what stands
    /// before it.
    ended: usize,
    /// Each `do` in this statement that has no `while` yet.
    open_dos: usize,
}

impl Level {
    fn new(around: Around) -> Self {
        Level {
            around,
            links: 0,
            chain: 0,
            ended: 0,
            open_dos: 0,
        }
    }

    fn deep(&self) -> usize {
        self.links + self.chain
    }

    fn separate(&mut self) {
        self.ended = self.ended.max(self.deep());
        (self.links, self.chain) = (0, 0);
    }
}

/// All that the scan is inside of.
struct Levels {
    current: Level,
    around: Vec<Level>,
    /// How deep the levels around the current one are together.
    outer: usize,
}

impl Levels {
    fn open(&mut self, around: Around) {
        self.outer += self.current.deep() + around.cost();
        self.around.push(self.current);
        self.current = Level::new(around);
    }

    /// Goes back to the level around this one, and gives the one that ends.
    fn close(&mut self) -> Level {
        let Some(before) = self.around.pop() else {
            return self.current;
        };
        self.outer -= before.deep() + self.current.around.cost();
        std::mem::replace(&mut self.current, before)
    }

    /// Ends each `<` that had no `>`. What stands behind it still belongs to the same statement.
    fn close_angles(&mut self) {
        while self.current.around == Around::Angle {
            let inner = self.close();
            self.current.links += inner.deep().max(inner.ended) + 1;
        }
    }

    fn start_statement(&mut self) {
        self.close_angles();
        self.current = Level::new(self.current.around);
    }

    fn depth(&self) -> usize {
        self.outer + self.current.deep()
    }
}

/// A rough scan that only has to catch what could overflow the stack. A wrong guess on odd
/// source costs a false refusal at worst, and only when it is extreme.
fn check_depth(source: &str, jsx: bool, typed: bool) -> Result<(), SyntaxFailure> {
    let bytes = source.as_bytes();
    let mut levels = Levels {
        current: Level::new(Around::File),
        around: Vec::new(),
        outer: 0,
    };
    let mut passed = Passed::Operator;
    let mut fresh_line = false;
    // Whether a semicolon was the last thing.
    let mut stopped = false;
    // What the brackets right behind the word just passed are.
    let mut head = None;
    // The last byte that is no space and no part of a comment.
    let mut last = b';';
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let in_element = levels.current.around == Around::Element;
        if levels.current.around == Around::Template {
            match b {
                b'\\' => i += 1,
                b'`' => {
                    levels.close();
                    passed = Passed::Value;
                    last = b;
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    i += 1;
                    levels.open(Around::Bracket);
                    passed = Passed::Operator;
                    last = b'{';
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        match b {
            b'\n' => {
                fresh_line = true;
                i += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') && !in_element => {
                i = end_of_line(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = source[i + 2..].find("*/").map(|n| i + n + 4);
                // Between tags this is text, with the elements that stand in it.
                if in_element {
                    let text = &bytes[i..end.unwrap_or(i)];
                    levels.current.links += text.iter().filter(|b| **b == b'<').count();
                }
                match end {
                    None if in_element => {}
                    end => {
                        i = end.unwrap_or(bytes.len());
                        continue;
                    }
                }
            }
            _ => {}
        }
        let word = word_at(source, i);
        // `a.if` and `a.#if` are no keywords, and `...` is no dot.
        let is_property = last == b'#' || last == b'.' && !source[..i].trim_end().ends_with("...");
        let ends_do = word == "while" && levels.current.open_dos > 0 && !is_property;
        let goes_on = ends_do || CONTINUING.contains(&word);
        if stopped && !goes_on && b != b';' {
            (levels.current.ended, levels.current.open_dos) = (0, 0);
        }
        stopped = false;
        match b {
            // `</a>` or `/>`.
            b'<' | b'/'
                if in_element
                    && bytes.get(i + 1) == Some(if b == b'<' { &b'/' } else { &b'>' }) =>
            {
                levels.close();
                i = (bytes[i..].iter())
                    .position(|b| *b == b'>')
                    .map_or(bytes.len(), |n| i + n);
                passed = Passed::Value;
            }
            // A shift, whose second half looks like the start of an element.
            b'<' if !typed && passed == Passed::Value && bytes.get(i + 1) == Some(&b'<') => {
                i += 1;
                levels.current.links += 1;
                passed = Passed::Operator;
            }
            b'<' if jsx
                && (passed == Passed::Operator && last != b'<' || in_element)
                && starts_element(&source[i + 1..]) =>
            {
                levels.open(Around::Element);
            }
            b'<' if typed && !in_element => {
                levels.open(Around::Angle);
                passed = Passed::Operator;
            }
            b'>' if levels.current.around == Around::Angle && last != b'=' => {
                let inner = levels.close();
                levels.current.links += inner.deep().max(inner.ended) + 1;
                passed = Passed::Operator;
            }
            b'\'' | b'"' if in_element && last != b'=' => {}
            b'/' | b'`' | b'(' | b')' | b'[' | b']' if in_element => {}
            b'(' | b'[' | b'{' => {
                let around = head.filter(|_| b == b'(').unwrap_or(Around::Bracket);
                if b != b'{' && passed == Passed::Value && around == Around::Bracket {
                    levels.current.chain += 1;
                }
                levels.open(around);
                passed = Passed::Operator;
            }
            b')' | b']' | b'}' => {
                // A cast looks like an element that is never closed.
                while matches!(levels.current.around, Around::Element | Around::Angle) {
                    levels.close();
                }
                passed = match (levels.close().around, b) {
                    (Around::Head, _) => Passed::Operator,
                    (Around::DoHead, _) => {
                        levels.current.separate();
                        stopped = true;
                        Passed::Operator
                    }
                    (_, b'}') => Passed::ClosingBrace,
                    _ => Passed::Value,
                };
            }
            b'`' => {
                if passed == Passed::Value {
                    levels.current.chain += 1;
                }
                levels.open(Around::Template);
            }
            b'\'' | b'"' => {
                i = end_of_text(bytes, i + 1, b);
                passed = Passed::Value;
            }
            b'/' if passed != Passed::Value => {
                let end = end_of_regex(bytes, i + 1);
                // Behind a brace it can also be a division. Then all that opens here nests.
                if passed == Passed::ClosingBrace {
                    let skipped = &bytes[i..end.min(bytes.len())];
                    let opens = |b: &&u8| matches!(**b, b'(' | b'[' | b'{');
                    let opened = skipped.iter().filter(opens).count();
                    levels.current.links += 1 + opened * BRACKET;
                }
                i = end;
                passed = Passed::Value;
            }
            // Both stand behind a value here, so a `<` or a `/` after them is an operator.
            b'+' | b'-'
                if passed == Passed::Value && !fresh_line && bytes.get(i + 1) == Some(&b) =>
            {
                i += 1;
                levels.current.links += 1;
            }
            b'!' if passed == Passed::Value && !fresh_line && bytes.get(i + 1) != Some(&b'=') => {
                levels.current.links += 1;
            }
            b',' => {
                levels.current.separate();
                passed = Passed::Operator;
            }
            b';' => {
                if !in_element {
                    levels.close_angles();
                }
                levels.current.separate();
                stopped = true;
                passed = Passed::Operator;
            }
            _ if !word.is_empty() => {
                // A new statement, also without a semicolon before it. After a brace it needs no
                // line of its own: minified code has everything on one.
                if !goes_on
                    && match passed {
                        Passed::Operator | Passed::Word => false,
                        Passed::Value => fresh_line,
                        Passed::ClosingBrace => true,
                    }
                {
                    levels.start_statement();
                }
                let level = &mut levels.current;
                if ends_do || word == "else" {
                    level.links = level.links.max(level.ended);
                }
                if is_property {
                    passed = Passed::Value;
                    head = None;
                } else {
                    level.links += usize::from(NESTING_WORDS.contains(&word));
                    level.open_dos += usize::from(word == "do");
                    level.open_dos -= usize::from(ends_do);
                    head = match word {
                        // `for await (..)`
                        "await" => head,
                        _ if ends_do => Some(Around::DoHead),
                        _ => HEADS.contains(&word).then_some(Around::Head),
                    };
                    passed = if BEFORE_REGEX.contains(&word) {
                        Passed::Operator
                    } else if BEFORE_MORE.contains(&word) {
                        Passed::Word
                    } else {
                        Passed::Value
                    };
                }
                i += word.len();
                last = bytes[i - 1];
                fresh_line = false;
                if levels.depth() > MAX_DEPTH {
                    return Err(too_deep(source, i - 1));
                }
                continue;
            }
            b'#' | b'@' | b'\\' => {}
            _ => {
                let level = &mut levels.current;
                // A dot goes on with the chain.
                if b != b'.' && b != b'?' {
                    level.chain = 0;
                }
                level.links += 1;
                passed = Passed::Operator;
            }
        }
        if levels.depth() > MAX_DEPTH {
            return Err(too_deep(source, i));
        }
        (fresh_line, head) = (false, None);
        last = b;
        i += 1;
    }
    Ok(())
}

/// The word that starts here, or nothing.
fn word_at(source: &str, at: usize) -> &str {
    let length = (source.as_bytes()[at..].iter())
        .take_while(|b| is_name(**b))
        .count();
    &source[at..at + length]
}

/// Whether `<` before this starts an element. `<T,>(a: T) => a` and `<T extends A>` do not.
fn starts_element(rest: &str) -> bool {
    let name = word_at(rest, 0);
    let after = rest[name.len()..].trim_start();
    if name.is_empty() {
        return rest.starts_with('>');
    }
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !after.starts_with(',')
        && !(after.starts_with("extends ") && after.len() < rest.len() - name.len())
}

fn too_deep(source: &str, at: usize) -> SyntaxFailure {
    SyntaxFailure {
        line: line_of(source, at),
        message: "the code is nested too deep".to_string(),
    }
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
    const SHAPES: [(&str, &str, &str); 32] = [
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
        ("a = ", "a?{}:", ""),
        ("type T = ", "{}extends X?{}:", ""),
        ("type T = ", "{}extends X\n?{}\n:", ""),
        ("type T = ", "keyof ", ""),
        ("a = ", "class extends ", "{}"),
        ("a = ", "class extends\n", "{}"),
        ("a = ", "class\nextends ", "{}"),
        ("", "if(a)b\nelse ", ""),
        ("", "if(a)\nb;\nelse ", ""),
        ("", "if(a)\nb\nelse ", ""),
        ("", "if(a){}else ", ""),
        ("", "if(a)try{}catch{}else ", ""),
        ("", "if(a)try{}finally{}else ", ""),
        ("", "if(a)do{}while(b);else ", ""),
        ("", "for(;;)\n", ""),
        ("", "while(a)\nif(a)\n", ""),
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
                match check_depth(&nested(shape, middle), true, true) {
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
            let mutants = found.unwrap_or_else(|e| panic!("{shape:?}: {e}")).mutants;
            let language = crate::project::Language::TypeScript;
            let keys = crate::identity::keys(&source, path, language, &mutants).unwrap();
            assert_eq!(keys.len(), mutants.len());
        }
    }

    #[test]
    fn too_deep_source_is_refused_and_names_the_line() {
        for shape in SHAPES {
            let error = check_depth(&format!("\n{}", nested(shape, 100_000)), true, true);
            let error = error.expect_err(shape.1);
            if !shape.1.contains('\n') {
                assert_eq!(error.line, 2, "{shape:?}");
            }
            assert!(error.message.contains("too deep"), "{shape:?}");
        }
    }

    /// Where a level can end without a bracket, with the extension of the file, what stands
    /// before it, one level and what stands behind the last.
    const OPEN_SHAPES: [(&str, &str, &str, &str); 50] = [
        ("js", "", "if(a)b,c;else ", "d;"),
        ("js", "", "if(a)do x;while(0);else ", "d;"),
        ("js", "", "if(a)do x;while(0)\nelse ", "d;"),
        ("js", "", "if(a)b,function(){c;d};else ", "d;"),
        (
            "js",
            "async function f(){\n",
            "for await(a of b)\nc:\n",
            ";}",
        ),
        ("js", "x=", "class\nA extends ", "B{}"),
        ("js", "x=", "class A extends ", "B{}"),
        ("ts", "type T=", "abstract new(x:a)=>x is\n", "b;"),
        ("ts", "type T=", "(x:a)=>asserts x is\n", "b;"),
        ("ts", "x=a", " as\nb", ";"),
        ("ts", "x=a", " satisfies\nb", ";"),
        ("ts", "type T=", "A<b,", "c;"),
        ("ts", "type T=", "A<b,c<d>,", "c;"),
        ("ts", "let x:", "Map<string,", "c;"),
        ("ts", "class C implements ", "A<b,", " c{}"),
        ("ts", "x=f<", "A<b,", "c;"),
        ("ts", "type T=", "<A,>()=>", "b;"),
        ("ts", "type T=", "<A,B extends C<D,E>>()=>", "b;"),
        ("ts", "type T=", "A<<B,>()=>", "b;"),
        ("js", "a", "()", ";"),
        ("js", "a", "\n(1)", ";"),
        ("js", "a", "(b,c)", ";"),
        ("js", "a", "[0]", ";"),
        ("js", "a", "``", ";"),
        ("js", "a", "?.b", ";"),
        ("js", "a", "?.()", ";"),
        ("js", "a", "\n.b()", ";"),
        ("ts", "type T=a", "[]", ";"),
        ("ts", "type T=a", "[0]", ";"),
        ("ts", "@a", "()", " class A{}"),
        ("js", "x=", "{}/({}/", "1;"),
        ("js", "x=", "{}/((((({}/", "1;"),
        ("js", "x=", "function(){}/(function(){}/", "1;"),
        ("js", "x=", "a. if(1)/(a. if(1)/", "1;"),
        ("js", "x=", "a.#if(1)/(a.#if(1)/", "1;"),
        ("js", "x=", "a.case/((((((((a.case/", "1;"),
        ("jsx", "x=", "<a b= \"}\">", ";"),
        ("jsx", "x=", "<a /*}*/>", ";"),
        ("jsx", "x=", "<a /*<b>*/>", ";"),
        ("jsx", "x=", "<>\nb;c,\nd", ";"),
        ("jsx", "x=", "<a b=<a>;,c</a> d=", ";"),
        ("ts", "type T=", "unique ", "symbol;"),
        ("ts", "type T=", "keyof\n", "b;"),
        ("ts", "type T=a extends ", "infer U extends ", "b?c:d;"),
        ("ts", "x=a", "!", ";"),
        ("ts", "type T=", "import(\"a\",", "b;"),
        ("ts", "type T=", "|(", "b;"),
        ("js", "x=", "(a,b)=>", "c;"),
        ("js", "x=", "async a=>\n", "c;"),
        ("js", "x=a", " in\nb", ";"),
    ];

    fn check(source: &str, extension: &str) -> Result<(), SyntaxFailure> {
        let typed = extension.starts_with("ts");
        check_depth(source, extension != "ts", typed)
    }

    #[test]
    fn levels_without_a_bracket_count_too() {
        let mut wrong = Vec::new();
        for shape in OPEN_SHAPES {
            let (extension, before, level, after) = shape;
            let source = |levels| format!("{before}{}{after}", level.repeat(levels));
            if check(&source(40_000), extension).is_ok() {
                wrong.push(format!("{shape:?} is let through"));
            }
            if let Err(error) = check(&source(100), extension) {
                wrong.push(format!("{shape:?} is refused: {error}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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
            "a=b++<c;",
            "a=b--<c;a=b!<c;a=(b)++/d/e;",
            "a(b++<c,d[1]--<e);\n",
            "class A extends B {}\nclass C extends D {}\n",
            "class A extends B{}class C extends D{}while(a){}",
            "interface A {\n  readonly a: string\n  readonly b: B extends C ? D : E\n}\n",
            "type A = B extends C ? D : E\n",
            "export type A = keyof B\ntype C = { a: D }\n",
            "if (a)\n  b()\nelse\n  c()\nd()\n",
            "const a = Symbol.for(b)\n",
            "a = b\n++c\n!d\n",
            "if (a)\n  b()\n",
            "for (const a of b)\n  c()\n",
            "while(a){b}",
            "while (a) b()\n",
            "do a(); while (b)\nc()\n",
            "do{a}while(b);",
            "await a()\nawait b()\n",
            "new A()\ntypeof b\nvoid c\n",
            "a;while(b)c;while(d)e;",
            "a(b)+c(d);e=a<b&&c>d;",
            "const a = b < c\nconst d = e < f\n",
            "let a: Map<b, c>;let d = e < f, g = h < i;\n",
            "const a = b(c)\n  .d(e, f < g)\n  .h()\n",
            "a={}\n/(/.test(b);\n",
            "if (a) {}\n/[(\"]/.test(b);\n",
            "<T,>(a: T) => a;",
            "a = \"(((\" + '[[[' /* ((( */; // (((\n",
        ] {
            for extension in ["js", "ts", "tsx"] {
                // Only with JSX is this an element.
                if extension != "ts" || !line.contains("</b>") {
                    let source = line.repeat(50_000);
                    assert_eq!(check(&source, extension), Ok(()), "{extension}: {line}");
                }
            }
        }
    }

    #[test]
    fn a_thread_can_have_this_stack() {
        assert_eq!(on_stack(STACK_BYTES, || 1), Ok(1));
    }
}
