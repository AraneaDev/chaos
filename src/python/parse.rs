//! The one place where Chaos parses Python. The parser and every walk over its tree
//! recurse, so source nested far beyond what Python itself accepts would overflow the stack,
//! and that cannot be caught. Source is checked for depth first, and work on a tree runs on
//! a thread with a stack that is large enough for what is let through.

use ruff_python_ast::ModModule;
use ruff_python_parser::{Parsed, parse_module};

/// Python refuses more nested brackets than this ("too many nested parentheses").
pub const MAX_BRACKETS: usize = 200;
/// Operators, calls and `elif`s that sit inside one another without a bracket or comma
/// between them. CPython runs out of recursion long before this.
const MAX_LINKS: usize = 4000;
/// Room for a tree of the deepest shape that `check_depth` lets through, with the parser,
/// a walk and the drop of the tree each taking their turn.
pub const STACK_BYTES: usize = 512 * 1024 * 1024;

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

/// Runs `work` on a thread with `STACK_BYTES` of stack and returns what it returns. Where
/// no such thread can be made it runs on the current one.
pub fn on_big_stack<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    let slot = std::sync::Mutex::new(Some(work));
    let run = || {
        let work = slot.lock().ok().and_then(|mut slot| slot.take());
        work.map(|work| work())
    };
    let done = std::thread::scope(|scope| {
        match std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, run)
        {
            Ok(handle) => handle
                .join()
                .unwrap_or_else(|payload| std::panic::resume_unwind(payload)),
            // No such thread could be made: `work` was not taken.
            Err(_) => None,
        }
    });
    done.or_else(run).expect("the work runs once")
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

/// A rough scan of the tokens: brackets, and the operators that make a tree deeper. Strings
/// and comments are skipped. It is only meant to catch what could overflow the stack, so a
/// wrong guess on odd source costs a false refusal at worst and only when it is extreme.
fn check_depth(source: &str) -> Result<(), ParseFailure> {
    let bytes = source.as_bytes();
    let mut line = 1;
    let mut open: Vec<usize> = Vec::new();
    // Links since the last separator, and the sum of those of the brackets around.
    let mut run = 0usize;
    let mut outer = 0usize;
    let mut elifs = 0usize;
    let mut i = 0;
    let mut prev = b' ';
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\n' => {
                line += 1;
                if open.is_empty() && prev != b'\\' {
                    run = 0;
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
                    run += 1;
                }
                if open.len() >= MAX_BRACKETS {
                    return Err(too_deep(line, "a bracket"));
                }
                outer += run;
                open.push(run);
                run = 0;
            }
            b')' | b']' | b'}' => {
                if let Some(before) = open.pop() {
                    outer -= before;
                    run = before;
                }
            }
            b',' | b';' => run = 0,
            b':' | b'=' if open.is_empty() => run = 0,
            b'+' | b'-' | b'*' | b'/' | b'%' | b'|' | b'&' | b'^' | b'@' | b'~' => run += 1,
            b'.' if is_operand_end(prev) && bytes.get(i + 1).is_some_and(|c| is_name(*c)) => {
                run += 1;
            }
            c if is_name(c) => {
                let start = i;
                while i + 1 < bytes.len() && is_name(bytes[i + 1]) {
                    i += 1;
                }
                match &bytes[start..=i] {
                    b"elif" => elifs += 1,
                    b"not" | b"lambda" | b"await" | b"else" => run += 1,
                    _ => {}
                }
                prev = b'a';
                if outer + run > MAX_LINKS || elifs > MAX_LINKS {
                    return Err(too_deep(line, "an expression"));
                }
                i += 1;
                continue;
            }
            _ => {}
        }
        if outer + run > MAX_LINKS {
            return Err(too_deep(line, "an expression"));
        }
        if !b.is_ascii_whitespace() {
            prev = b;
        }
        i += 1;
    }
    Ok(())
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
    fn work_on_the_big_stack_returns_its_result() {
        let deep = format!("x = {}1{}\n", "[".repeat(190), "]".repeat(190));
        assert!(on_big_stack(|| parse(&deep).is_ok()));
    }
}
