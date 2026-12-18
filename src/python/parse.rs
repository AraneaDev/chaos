//! The one place where Chaos parses Python. The parser and every walk over its tree
//! recurse, so source nested far beyond what Python itself accepts would overflow the stack,
//! and that cannot be caught. Source is checked for depth first, and work on a tree runs on
//! a thread with a stack that is large enough for what is let through.

use ruff_python_ast::ModModule;
use ruff_python_parser::{Parsed, parse_module};

/// Python refuses more nested brackets than this ("too many nested parentheses").
pub const MAX_BRACKETS: usize = 200;
/// Operators, calls and the like that sit inside one another without a bracket or comma
/// between them. CPython compiles a sum of about 10,000 terms and fails at 30,000.
const MAX_LINKS: usize = 12_000;
/// `elif`s in one ladder. CPython compiles 5,000 and runs out of memory at 10,000.
const MAX_ELIFS: usize = 6_000;
/// Room for a tree of the deepest shape that `check_depth` lets through, with the parser,
/// a walk and the drop of the tree each taking their turn. The deepest shapes need 64 MiB
/// in a debug build (`tests/deep_nesting.rs`), so this has room to spare.
pub const STACK_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFailure {
    pub line: u32,
    pub message: String,
}

impl std::fmt::Display for ParseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "syntax error on line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseFailure {}

/// Parses `source`, refusing what is nested too deep. Call it where the stack is large
/// enough: inside `on_big_stack`, or on a thread made with `STACK_BYTES`.
pub fn parse(source: &str) -> Result<Parsed<ModModule>, ParseFailure> {
    check_depth(source)?;
    parse_module(source).map_err(|error| ParseFailure {
        line: line_of(source, error.location.start().to_usize()),
        message: error.error.to_string(),
    })
}

/// Whether `source` surely is not Python. What is nested too deep to look at is not called
/// broken. Call it where the stack is large enough, like `parse`.
pub fn is_broken(source: &str) -> bool {
    check_depth(source).is_ok() && parse_module(source).is_err()
}

/// No thread with a stack large enough could be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoStack;

impl std::fmt::Display for NoStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot start a thread with enough stack to read Python")
    }
}

impl std::error::Error for NoStack {}

/// Runs `work` on a thread with `STACK_BYTES` of stack and returns what it returns. There
/// is no fallback to the current thread: its stack may be 2 MB, and deep source would
/// overflow it.
pub fn on_big_stack<R: Send>(work: impl FnOnce() -> R + Send) -> Result<R, NoStack> {
    on_stack(STACK_BYTES, work)
}

/// `on_big_stack` with another size, so that a failure can be tested.
pub(super) fn on_stack<R: Send>(
    bytes: usize,
    work: impl FnOnce() -> R + Send,
) -> Result<R, NoStack> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .stack_size(bytes)
            .spawn_scoped(scope, work)
            .map_err(|_| NoStack)?;
        Ok(handle
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    })
}

fn line_of(source: &str, offset: usize) -> u32 {
    let end = offset.min(source.len());
    let newlines = source.as_bytes()[..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

fn too_deep(line: usize, what: &str) -> ParseFailure {
    ParseFailure {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        message: format!("{what} is nested too deep"),
    }
}

/// What has been counted at one level of brackets since the last separator.
#[derive(Clone, Copy, Default)]
struct Chain {
    links: usize,
    /// `lambda`s whose colon has not come yet. Their commas and colons do not end the chain.
    lambdas: usize,
}

/// Where the scan is: inside a bracket, an f-string, or a field of one.
enum Ctx {
    /// A bracket, with the chain before it.
    Bracket(Chain),
    /// The `{...}` of an f-string, with the chain before it.
    Field(Chain),
    /// The format spec after the `:` of a field, text until the `}`.
    Spec(Chain),
    /// The text of an f-string or a t-string.
    FString { quote: u8, triple: bool },
}

/// A rough scan of the tokens: brackets, f-strings and the operators that make a tree
/// deeper. Plain strings and comments are skipped. It is only meant to catch what could
/// overflow the stack, so a wrong guess on odd source costs a false refusal at worst and
/// only when it is extreme.
fn check_depth(source: &str) -> Result<(), ParseFailure> {
    let bytes = source.as_bytes();
    let mut line = 1;
    let mut ctx: Vec<Ctx> = Vec::new();
    // The chain here, and the sum of the links of the brackets around.
    let mut run = Chain::default();
    let mut outer = 0usize;
    // `elif` counts of the ladders open at an indent.
    let mut ladders: Vec<(usize, usize)> = Vec::new();
    let mut fresh = true;
    let mut column = 0usize;
    let mut i = 0;
    let mut prev = b' ';
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(Ctx::FString { quote, triple }) = ctx.last() {
            let (quote, triple) = (*quote, *triple);
            match b {
                // Never before a brace: `\{` is a backslash and then a field.
                b'\\' if !matches!(bytes.get(i + 1), Some(b'{' | b'}')) => i += 1,
                b'{' if bytes.get(i + 1) == Some(&b'{') => i += 1,
                b'{' => {
                    outer += run.links;
                    ctx.push(Ctx::Field(run));
                    run = Chain::default();
                }
                b'\n' => {
                    line += 1;
                    if !triple {
                        ctx.pop();
                    }
                }
                c if c == quote && (!triple || bytes[i..].starts_with(&[c, c, c])) => {
                    if triple {
                        i += 2;
                    }
                    ctx.pop();
                    prev = b'"';
                }
                _ => {}
            }
            if ctx.len() > MAX_BRACKETS {
                return Err(too_deep(line, "an f-string"));
            }
            i += 1;
            continue;
        }
        if let Some(Ctx::Spec(saved)) = ctx.last() {
            let saved = *saved;
            match b {
                b'{' => {
                    outer += run.links;
                    ctx.push(Ctx::Field(run));
                    run = Chain::default();
                }
                b'}' => {
                    ctx.pop();
                    outer -= saved.links;
                    run = saved;
                }
                b'\n' => line += 1,
                _ => {}
            }
            if ctx.len() > MAX_BRACKETS {
                return Err(too_deep(line, "an f-string"));
            }
            i += 1;
            continue;
        }
        // The first token of a line decides which `elif` ladders go on.
        if fresh && ctx.is_empty() {
            match b {
                b' ' | b'\t' => column += 1,
                b'\n' | b'\r' | b'#' | b'\x0c' => {}
                _ => {
                    fresh = false;
                    let word_end = bytes[i..]
                        .iter()
                        .position(|c| !is_name(*c))
                        .map_or(bytes.len(), |n| i + n);
                    match &bytes[i..word_end] {
                        b"elif" => {
                            while ladders.last().is_some_and(|(indent, _)| *indent > column) {
                                ladders.pop();
                            }
                            match ladders.last_mut() {
                                Some((indent, count)) if *indent == column => *count += 1,
                                _ => ladders.push((column, 1)),
                            }
                            if ladders.last().is_some_and(|(_, count)| *count > MAX_ELIFS) {
                                return Err(too_deep(line, "an if ladder"));
                            }
                        }
                        b"else" => {}
                        _ => {
                            while ladders.last().is_some_and(|(indent, _)| *indent >= column) {
                                ladders.pop();
                            }
                        }
                    }
                }
            }
        }
        match b {
            b'\n' => {
                line += 1;
                if ctx.is_empty() && prev != b'\\' {
                    run = Chain::default();
                    fresh = true;
                    column = 0;
                }
            }
            b'#' => {
                while i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    i += 1;
                }
            }
            b'\'' | b'"' => {
                let triple = bytes[i..].starts_with(&[b, b, b]);
                let quote_len = if triple { 3 } else { 1 };
                if has_fields(&bytes[..i]) {
                    ctx.push(Ctx::FString { quote: b, triple });
                    if ctx.len() > MAX_BRACKETS {
                        return Err(too_deep(line, "an f-string"));
                    }
                    i += quote_len;
                    continue;
                }
                i += quote_len;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 1;
                    } else if bytes[i] == b'\n' {
                        line += 1;
                        if !triple {
                            break;
                        }
                    } else if bytes[i] == b && (!triple || bytes[i..].starts_with(&[b, b, b])) {
                        i += quote_len - 1;
                        break;
                    }
                    i += 1;
                }
                prev = b'"';
            }
            b'(' | b'[' | b'{' => {
                if matches!(b, b'(' | b'[') && is_operand_end(prev) {
                    run.links += 1;
                }
                if ctx.len() >= MAX_BRACKETS {
                    return Err(too_deep(line, "a bracket"));
                }
                outer += run.links;
                ctx.push(Ctx::Bracket(run));
                run = Chain::default();
            }
            b')' | b']' | b'}' => {
                if let Some(Ctx::Bracket(saved) | Ctx::Field(saved)) = ctx.last() {
                    let saved = *saved;
                    ctx.pop();
                    outer -= saved.links;
                    run = saved;
                }
            }
            b':' if matches!(ctx.last(), Some(Ctx::Field(_))) => {
                if let Some(Ctx::Field(saved)) = ctx.pop() {
                    ctx.push(Ctx::Spec(saved));
                }
            }
            b':' if run.lambdas > 0 => run.lambdas -= 1,
            b':' | b'=' if ctx.is_empty() && run.lambdas == 0 => run.links = 0,
            b',' if run.lambdas > 0 => {}
            b',' | b';' => run.links = 0,
            b'<' | b'>' if bytes.get(i + 1) == Some(&b) => {
                run.links += 1;
                i += 1;
            }
            b'+' | b'-' | b'*' | b'/' | b'%' | b'|' | b'&' | b'^' | b'@' | b'~' => {
                run.links += 1;
            }
            b'.' if is_operand_end(prev) && bytes.get(i + 1).is_some_and(|c| is_name(*c)) => {
                run.links += 1;
            }
            c if is_name(c) => {
                let start = i;
                while i + 1 < bytes.len() && is_name(bytes[i + 1]) {
                    i += 1;
                }
                match &bytes[start..=i] {
                    b"lambda" => {
                        run.links += 1;
                        run.lambdas += 1;
                    }
                    b"not" | b"await" | b"else" => run.links += 1,
                    _ => {}
                }
                prev = b'a';
                if outer + run.links > MAX_LINKS {
                    return Err(too_deep(line, "an expression"));
                }
                i += 1;
                continue;
            }
            _ => {}
        }
        if outer + run.links > MAX_LINKS {
            return Err(too_deep(line, "an expression"));
        }
        if !b.is_ascii_whitespace() {
            prev = b;
        }
        i += 1;
    }
    Ok(())
}

/// Whether the quote after `before` starts an f-string or a t-string.
fn has_fields(before: &[u8]) -> bool {
    let letters = before.iter().rev().take_while(|c| is_name(**c)).count();
    let prefix = before[before.len() - letters..].to_ascii_lowercase();
    matches!(&prefix[..], b"f" | b"rf" | b"fr" | b"t" | b"rt" | b"tr")
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// A byte after which `(`, `[` or `.` continue an expression instead of starting one.
fn is_operand_end(prev: u8) -> bool {
    is_name(prev) || matches!(prev, b')' | b']' | b'}' | b'"')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_python_accepts_passes() {
        let nested = format!("x = {}1{}\n", "(".repeat(100), ")".repeat(100));
        assert!(parse(&nested).is_ok());
        let rows: String = (0..20_000).map(|i| format!("Row({i}, -{i}),\n")).collect();
        assert!(parse(&format!("R = [\n{rows}]\n")).is_ok());
        assert!(parse("s = '(((((((' + \"[[[[[\" + '''{{{{{'''\n# ((((((((\n").is_ok());
    }

    #[test]
    fn the_failure_names_the_line() {
        let source = format!("a = 1\nb = {}\n", "[".repeat(300));
        let error = parse(&source).unwrap_err();
        assert_eq!(error.line, 2);
        assert!(error.message.contains("deep"));
    }

    #[test]
    fn no_thread_means_an_error_and_not_the_small_stack() {
        // A stack of 2^50 bytes cannot be made.
        assert_eq!(on_stack(1 << 50, || 1), Err(NoStack));
    }

    #[test]
    fn work_on_the_big_stack_returns_its_result() {
        let deep = format!("x = {}1{}\n", "[".repeat(190), "]".repeat(190));
        assert!(on_big_stack(|| parse(&deep).is_ok()).unwrap());
    }
}
