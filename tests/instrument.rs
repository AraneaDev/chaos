//! Runs instrumented source with real Python and a stub `chaos_runtime`.

mod common;

use chaos::mutant::{Mutant, Mutator, Place};
use chaos::python::compiler::Compiler;
use chaos::python::find::{FindOptions, find_mutants};
use chaos::python::instrument::{
    DecodeError, Instrumented, decode_source, instrument, instrument_again, instrument_for,
};
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// The active id is the first argument of the process.
const RUNTIME: &str = "\
import sys
ACTIVE = int(sys.argv[1])
def begin(token, path):
    assert token == 'tok'
def on(number):
    return number == ACTIVE
def none(first, last):
    return not first <= ACTIVE <= last
def end(token):
    assert token == 'tok'
    if len(sys.argv) > 2:
        print('ended')
def itself(value):
    return value
class NeverRaised(Exception):
    pass
class NoItems:
    def __aiter__(self):
        return self
    async def __anext__(self):
        raise StopAsyncIteration
NO_ITEMS = NoItems()
";

/// Runs each mutant twice in one process, switched on and written by hand, and compares
/// what they print and how they end.
const COMPARE: &str = r#"
import contextlib, io, pathlib, sys
import chaos_runtime
here = pathlib.Path(__file__).parent

def result(name):
    code = compile((here / name).read_text(), name, "exec")
    out, error = io.StringIO(), None
    with contextlib.redirect_stdout(out):
        try:
            exec(code, {"__name__": "__main__", "__file__": name, "_chaos_rt": chaos_runtime})
        except Exception as e:
            error = repr(e)
    return out.getvalue(), error

count = int(sys.argv[2])
sys.argv = sys.argv[:2]
for number in range(1, count + 1):
    chaos_runtime.ACTIVE = number
    switched, by_hand = result("app.txt"), result(f"{number}.txt")
    assert switched == by_hand, (number, switched, by_hand)
print(count, "compared")
"#;

/// Every kind of place, several levels deep, with alternatives that span lines. Only 20
/// items are taken from `gen`, which never ends when its `n -= 1` takes off nothing.
const SRC: &str = r#""""A module."""
from __future__ import annotations
import asyncio

TABLE = {"a": [1, 2], "b": [3]}


def price(amount, rate=1 + 1):
    """Doc of price."""
    total = big = 0
    total += (
        amount  # the amount
        * rate
    )
    if total > 10 and not amount == 3:
        total -= 1
    elif (big := total * 2) > 4:
        total += big
    else:
        total = total ** 2 ** 1
    return total


def kind(value):
    match value:
        case int() if value > 2 or value < -2:
            return "big"
        case [first, *_]:
            return f"list {first + 1:>{first + 3}} {'x' if first else 'y'}"
        case (None):
            return "none"
        case _:
            return "other"


def gen(n):
    while 0 < n < 9:
        yield n
        n -= 1


async def agen():
    log = []
    log.append(1)
    yield len(log) + 1


async def double(x):
    await asyncio.sleep(0)
    return x * 2


async def main():
    result = [x async for x in agen()]
    return await double(3) + await double(
        4
    ), result


class Box:
    size = 1 + 1

    def __init__(self):
        self.items = []
        self.fill([
            i for i in range(5)
            if i % 2 == 0
        ],
            extra=True)

    def fill(self, items, extra):
        self.items.extend(items if extra else [])


def scan(items, limit=20):
    seen = []
    for item in items:
        if item < 0:
            continue
        seen.append(min(item, limit))
    else:
        seen.append(any(seen))
    return seen


print(price(2), price(5), price(3, 7))
print(scan([3, -1, 40]))
print(kind(1), kind(5), kind([4]), kind(None), kind("s"))
print([n for n, _ in zip(gen(3), range(20))], list(map(lambda v, w=2 - 1: v + w, [1, 2])))
print(asyncio.run(main()))
print(Box().items, Box.size, price.__doc__, __doc__)
total = len(TABLE["a"]) \
    + 5
print(total, 10 - 3 - 2)
"#;

fn mutants(src: &str) -> Vec<Mutant> {
    let options = FindOptions {
        strings: true,
        number_defaults: true,
        ..FindOptions::default()
    };
    find_mutants(src, &options).unwrap().mutants
}

fn id_in(src: &str, mutator: Mutator, original: &str) -> u32 {
    mutants(src)
        .iter()
        .find(|m| m.mutator == mutator && m.original == original)
        .unwrap_or_else(|| panic!("no {mutator:?} mutant of {original:?}"))
        .id
}

fn id_of(src: &str, original: &str, replacement: &str) -> u32 {
    mutants(src)
        .iter()
        .find(|m| m.original == original && m.replacement == replacement)
        .unwrap_or_else(|| panic!("no mutant {original} -> {replacement}"))
        .id
}

fn instrument_in(src: &str, runtime_dir: &Path) -> Instrumented {
    instrument(src, &mutants(src), "tok", runtime_dir).unwrap()
}

fn instr(src: &str) -> Instrumented {
    instrument_in(src, Path::new("/r"))
}

/// The source without the two header lines and the last line.
fn body(src: &str) -> String {
    let all = instr(src).source;
    all.lines()
        .filter(|l| !l.contains("_chaos_sys") && !l.contains("_chaos_rt.begin"))
        .filter(|l| !l.contains("_chaos_rt.end"))
        .map(|l| format!("{l}\n"))
        .collect()
}

fn python(file: &Path, args: &[&str]) -> Output {
    Command::new(common::python())
        .arg("-B")
        .arg(file)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: Output, source: &str) -> String {
    assert!(
        output.status.success(),
        "{}\n{source}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Runs the instrumented `src`. The runtime sits in `folder`, apart from the file.
fn output_in(src: &str, args: &[&str], folder: &str) -> (Output, Instrumented) {
    let dir = TempDir::new().unwrap();
    let runtime_dir = dir.path().join(folder);
    std::fs::create_dir(&runtime_dir).unwrap();
    std::fs::write(runtime_dir.join("chaos_runtime.py"), RUNTIME).unwrap();
    let result = instrument_in(src, &runtime_dir);
    let file = dir.path().join("app.py");
    std::fs::write(&file, &result.source).unwrap();
    (python(&file, args), result)
}

fn run(src: &str, active: u32) -> String {
    let (output, result) = output_in(src, &[&active.to_string()], "runtime");
    stdout(output, &result.source)
}

/// Runs `src` as it is.
fn plain(src: &str) -> Output {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("app.py");
    std::fs::write(&file, src).unwrap();
    python(&file, &[])
}

fn run_plain(src: &str) -> String {
    stdout(plain(src), src)
}

/// The original line of the last line in the traceback.
fn traceback_line(src: &str, active: u32) -> u32 {
    let (output, result) = output_in(src, &[&active.to_string()], "runtime");
    let error = String::from_utf8(output.stderr).unwrap();
    let line: usize = error
        .lines()
        .rfind(|l| l.contains("app.py\", line "))
        .and_then(|l| l.split("line ").nth(1))
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_else(|| panic!("no traceback in {error}"))
        .parse()
        .unwrap();
    result.line_map[line - 1]
}

fn assert_compiles(sources: &[String]) {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("check.py");
    std::fs::write(
        &script,
        "import sys\nfor p in sys.argv[1:]:\n    compile(open(p, 'rb').read(), p, 'exec')\n",
    )
    .unwrap();
    let mut paths = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let path = dir.path().join(format!("source{index}.py"));
        std::fs::write(&path, source).unwrap();
        paths.push(path.to_str().unwrap().to_string());
    }
    let args: Vec<&str> = paths.iter().map(String::as_str).collect();
    let output = python(&script, &args);
    let all = sources.join("\n=====\n");
    stdout(output, &all);
}

/// The source with one mutant written into it directly, as a reference.
fn by_hand(src: &str, m: &Mutant) -> String {
    let (before, after) = (&src[..m.span.start], &src[m.span.end..]);
    match m.place {
        Place::Expression => format!("{before}({}){after}", m.replacement),
        Place::Statement { .. } => format!("{before}{}{after}", m.replacement),
        Place::FunctionBody { insert_at } => {
            let line = src[..insert_at].rfind('\n').unwrap() + 1;
            let indent = &src[line..insert_at];
            let rest = &src[insert_at..];
            if !indent.trim().is_empty() {
                return format!("{before}return; {rest}");
            }
            format!("{before}return\n{indent}{rest}")
        }
        Place::MatchCase { guard, colon } => {
            let end = guard.map_or(colon, |g| g.start);
            let end = if guard.is_some() {
                src[..end].rfind("if").unwrap()
            } else {
                end
            };
            format!("{} if False{}", &src[..end], &src[colon..])
        }
        Place::CaseLabel { .. } | Place::CatchBody { .. } | Place::NullSafe { .. } => {
            unreachable!("only PHP has them")
        }
    }
}

/// Every mutant of `src` does the same switched on as written by hand.
fn assert_switches_like_by_hand(src: &str) {
    let all = mutants(src);
    let dir = TempDir::new().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("chaos_runtime.py", RUNTIME);
    write("app.txt", &instrument_in(src, dir.path()).source);
    for m in &all {
        write(&format!("{}.txt", m.id), &by_hand(src, m));
    }
    write("compare.py", COMPARE);
    let count = all.len().to_string();
    let output = python(&dir.path().join("compare.py"), &["0", &count]);
    assert_eq!(stdout(output, src), format!("{count} compared\n"));
}

#[test]
fn original_behavior_with_nothing_active() {
    assert_eq!(run(SRC, 0), run_plain(SRC));
}

#[test]
fn every_switch_does_what_its_mutant_says() {
    let all = mutants(SRC);
    for wanted in [
        Mutator::Arithmetic,
        Mutator::Assignment,
        Mutator::Block,
        Mutator::Branch,
        Mutator::Call,
        Mutator::Condition,
        Mutator::Logic,
        Mutator::Number,
        Mutator::String,
    ] {
        assert!(all.iter().any(|m| m.mutator == wanted), "{wanted:?}");
    }
    assert_switches_like_by_hand(SRC);
}

/// Statements that share their line with other code, in every place where they can.
const SHARED: &str = r#""""Doc."""; import asyncio; total = 0; total += 1
class C: "Doc."; size = 2; size *= 3
def one(x): total = x; total += 1; return total
def doc(x): "Doc."; print("doc", x); return x
def below(x):
    "Doc."; print("below", x); return x
def gen(x): yield x; yield x + 1
async def agen(): yield 1; yield 2
def loops(items):
    n = 0; out = []
    for i in items:
        if i == 1: continue
        elif i == 2: n += 1; continue  # note
        else: n += 2
        if i == 5: out.append(n); break
        out.append(i); n -= 1; out.append(n)
    else: n += 100
    for i in items: n += i; continue
    return out, n
def tries(a, b):
    n = 1
    for i in range(3):
        try: n *= 2; a / b
        except ZeroDivisionError: n += 5; continue
        else: n += 7; continue
        finally: n += 11
    with open("/dev/null") as f: n += 1; f.read()
    return n
def matches(items):
    n = 0
    for i in items:
        match i:
            case 1: n += 1; continue
            case 2 if n: n += 2
            case _: break
    return n
def tabs(items):
\tn = 0
\tfor i in items:
\t\tif i: n += i; continue
\t\tn -= 9
\treturn n
def backslash(x):
    if x: \
        x += 1
    x += 1; \
      x *= 2
    return x
async def collect(): return [i async for i in agen()]
print(total, C.size, C.__doc__, one(1), doc(2), doc.__doc__, below(3), below.__doc__, list(gen(4)))
print(asyncio.run(collect()), loops([1, 2, 3, 4]), loops([2, 5, 6]), tries(1, 0), tries(1, 1))
print(matches([1, 2, 1, 3, 1]), tabs([1, 0, 2]), backslash(0), backslash(1))
if total: total += 1; print(total)
"#;

#[test]
fn a_switch_on_a_shared_line_does_what_its_mutant_says() {
    let src = SHARED.replace("\\t", "\t");
    let all = mutants(&src);
    let made = |mutator: Mutator| all.iter().filter(|m| m.mutator == mutator).count();
    assert_eq!(made(Mutator::Block), 10);
    assert_eq!(made(Mutator::Assignment), 21);
    // Nine jumps and three cases that never match.
    assert_eq!(made(Mutator::Branch), 12);
    assert!(instr(&src).left_out.is_empty());
    assert_eq!(run(&src, 0), run_plain(&src));
    assert_switches_like_by_hand(&src);
}

#[test]
fn a_shared_line_is_split_only_for_a_statement_that_changes() {
    assert_eq!(
        body("a; x += b; c  # note\n"),
        "a; \nif _chaos_rt.on(1): x -= b\nelse: x += b; \nc  # note\n"
    );
    assert_eq!(
        body("if a: x += b\nd; e\n")
            .lines()
            .skip(1)
            .collect::<Vec<_>>(),
        [" if _chaos_rt.on(4): x -= b", " else: x += b", "d; e"]
    );
}

#[test]
fn lines_of_a_split_line_are_the_original_ones() {
    let src = "a = 1\nfor i in 1, 2:\n    if i: a += 1; a / 0; continue\n    a = 3\n";
    assert_eq!(traceback_line(src, 0), 3);
    let src = "a = 1\nif a: a += 1; b = 2\na = 3\na / 0\n";
    assert_eq!(traceback_line(src, 0), 4);
    let i = instr(src);
    assert_eq!(i.line_map.len(), i.source.lines().count());
    assert!(i.line_map.is_sorted(), "{:?}", i.line_map);
}

#[test]
fn any_all_min_and_max_switch_to_their_partner() {
    let src = "a = any([0, 1])\nb = all([0, 1])\nc = min(3, 5)\nd = max(3, 5)\nprint(a, b, c, d)\n";
    assert_eq!(run(src, 0), "True False 3 5\n");
    assert_eq!(
        run(src, id_in(src, Mutator::Logic, "any")),
        "False False 3 5\n"
    );
    assert_eq!(
        run(src, id_in(src, Mutator::Logic, "all")),
        "True True 3 5\n"
    );
    assert_eq!(
        run(src, id_in(src, Mutator::Logic, "min")),
        "True False 5 5\n"
    );
    assert_eq!(
        run(src, id_in(src, Mutator::Logic, "max")),
        "True False 3 3\n"
    );
}

#[test]
fn continue_switches_to_break_and_skips_the_else() {
    let src = "out = []\nfor i in range(5):\n    if i == 2:\n        continue\n    out.append(i)\nelse:\n    out.append('else')\nprint(out)\n";
    assert_eq!(run(src, 0), "[0, 1, 3, 4, 'else']\n");
    let id = id_in(src, Mutator::Branch, "continue");
    assert_eq!(run(src, id), "[0, 1]\n");
    let written = format!("        if _chaos_rt.on({id}): break\n        else: continue\n");
    assert!(body(src).contains(&written), "{}", body(src));
}

#[test]
fn break_switches_to_continue_and_then_the_else_runs() {
    let src = "out = []\nfor i in range(4):\n    if i == 1:\n        break\n    out.append(i)\nelse:\n    out.append('else')\nprint(out)\n";
    assert_eq!(run(src, 0), "[0]\n");
    let id = id_in(src, Mutator::Branch, "break");
    assert_eq!(run(src, id), "[0, 2, 3, 'else']\n");
}

#[test]
fn code_in_asserts_prints_and_broad_handlers_is_switched() {
    let src = "a, d = 2, {'k': 1}\ntry:\n    assert a - 2, 'no'\nexcept Exception:\n    print(a + 1, {**d})\n";
    assert_eq!(run(src, 0), "3 {'k': 1}\n");
    assert_eq!(run(src, id_of(src, "a - 2", "True")), "");
    assert_eq!(run(src, id_of(src, "a + 1", "a * 1")), "2 {'k': 1}\n");
    assert_eq!(run(src, id_of(src, "{**d}", "{*d}")), "3 {'k'}\n");
    let uncaught = id_of(src, "Exception", "_chaos_rt.NeverRaised");
    assert_eq!(traceback_line(src, uncaught), 3);
}

#[test]
fn a_not_goes_where_it_is_typed() {
    let src = "a, b, c = 0, 0, 1\ny = [b if a and b or c else 5]\nprint(*y)\n";
    assert_eq!(run(src, 0), "0\n");
    // `not a` is true and `b` is not, so `c` still decides.
    let typed = id_of(src, "a and b or c", "not a and b or c");
    assert_eq!(run(src, typed), "0\n");
    let or = id_of(src, "a and b or c", "a and b and c");
    assert_eq!(run(src, or), "5\n");
    let src = "a, b = 0, 0\ny = [1 if (a and b) else 5, 1 if a and b else 5]\nprint(*y)\n";
    let whole = id_of(src, "a and b", "not (a and b)");
    assert_eq!(run(src, whole), "1 5\n");
    let first = id_of(src, "a and b", "not a and b");
    assert_eq!(run(src, first), "5 5\n");
}

#[test]
fn lines_around_a_switched_continue_are_the_original_ones() {
    let src = "for i in range(3):\n    if i == 1:\n        continue\n    pass\n1 / 0\n";
    let id = id_in(src, Mutator::Branch, "continue");
    assert_eq!(traceback_line(src, 0), 5);
    assert_eq!(traceback_line(src, id), 5);
    let i = instr(src);
    let at: Vec<(u32, &str)> = i.line_map.iter().copied().zip(i.source.lines()).collect();
    let on = format!("        if _chaos_rt.on({id}): break");
    assert!(at.contains(&(3, on.as_str())), "{at:?}");
    assert!(at.contains(&(3, "        else: continue")), "{at:?}");
}

#[test]
fn number_defaults_switch_to_one_more() {
    let src = "def f(limit=20, *, ratio=-0.5):\n    return limit, ratio\ng = lambda n=7: n\nprint(f(), g())\n";
    assert_eq!(run(src, 0), "(20, -0.5) 7\n");
    assert_eq!(
        run(src, id_in(src, Mutator::Number, "20")),
        "(21, -0.5) 7\n"
    );
    assert_eq!(
        run(src, id_in(src, Mutator::Number, "0.5")),
        "(20, -1.5) 7\n"
    );
    assert_eq!(run(src, id_in(src, Mutator::Number, "7")), "(20, -0.5) 8\n");
}

#[test]
fn a_switched_loop_runs_zero_times() {
    let src = "out = []\nfor i in range(3):\n    out.append(i)\nelse:\n    out.append('else')\nprint(out)\n";
    assert_eq!(run(src, 0), "[0, 1, 2, 'else']\n");
    assert_eq!(
        run(src, id_in(src, Mutator::Loop, "range(3)")),
        "['else']\n"
    );
}

#[test]
fn a_switched_async_loop_runs_zero_times_or_fails() {
    let src = "import asyncio\nasync def gen():\n    yield 1\nasync def f(source):\n    out = []\n    async for i in source:\n        out.append(i)\n    else:\n        out.append('else')\n    return out\n\
               try:\n    print(asyncio.run(f(gen())))\nexcept TypeError:\n    print('TypeError')\n";
    assert_eq!(run(src, 0), "[1, 'else']\n");
    assert_eq!(run(src, id_of(src, "source", "no items")), "['else']\n");
    assert_eq!(run(src, id_of(src, "source", "[]")), "TypeError\n");
}

#[test]
fn a_switched_decorator_is_left_out() {
    let src = "def loud(f):\n    return lambda: f().upper()\n\n\
               def twice(f):\n    return lambda: f() + f()\n\n\
               @loud\n@twice\ndef hi():\n    return 'hi'\n\n\
               @twice\nclass A:\n    pass\n\nprint(hi(), type(A).__name__)\n";
    let twice: Vec<u32> = mutants(src)
        .iter()
        .filter(|m| m.mutator == Mutator::Decorator && m.original == "twice")
        .map(|m| m.id)
        .collect();
    assert_eq!(run(src, 0), "HIHI function\n");
    assert_eq!(
        run(src, id_in(src, Mutator::Decorator, "loud")),
        "hihi function\n"
    );
    assert_eq!(run(src, twice[0]), "HI function\n");
    // Without its decorator the class stays a class.
    assert_eq!(run(src, twice[1]), "HIHI type\n");
}

#[test]
fn a_switched_handler_no_longer_catches_its_type() {
    let src = "def parse(x):\n    try:\n        return int(x)\n    except (ValueError, TypeError):\n        return None\n\n\
               def run(v):\n    try:\n        print(parse(v))\n    except Exception as e:\n        print(type(e).__name__)\n\n\
               run('a')\nrun(None)\n";
    let left = |replacement: &str| {
        mutants(src)
            .into_iter()
            .find(|m| m.mutator == Mutator::Exception && m.replacement == replacement)
            .unwrap()
            .id
    };
    assert_eq!(run(src, 0), "None\nNone\n");
    assert_eq!(run(src, left("TypeError")), "ValueError\nNone\n");
    assert_eq!(run(src, left("ValueError")), "None\nTypeError\n");
}

#[test]
fn a_switched_sign_is_changed_or_dropped() {
    // Not in the `print` itself, whose arguments are never mutated.
    let src = "x = 3\ny = (-x, -abs(x))\nprint(*y)\n";
    assert_eq!(run(src, 0), "-3 -3\n");
    for (original, replacement, printed) in [
        ("-x", "x", "3 -3\n"),
        ("-x", "~x", "-4 -3\n"),
        ("-x", "not x", "False -3\n"),
        ("-abs(x)", "abs(x)", "-3 3\n"),
        ("-abs(x)", "+abs(x)", "-3 3\n"),
    ] {
        assert_eq!(run(src, id_of(src, original, replacement)), printed);
    }
    // `not` takes all that follows it, and stays on its own behind an operator.
    let src = "x = 3\ny = (-x * 2 < 0, 5 * -x)\nprint(*y)\n";
    assert_eq!(run(src, 0), "True -15\n");
    let whole = id_of(src, "-x * 2 < 0", "not x * 2 < 0");
    assert_eq!(run(src, whole), "True -15\n");
    let own = mutants(src);
    let own: Vec<_> = own
        .iter()
        .filter(|m| m.replacement.trim_matches(['(', ')']) == "not x")
        .collect();
    assert_eq!(own.len(), 2);
    assert_eq!(run(src, own[0].id), "False -15\n");
    assert_eq!(run(src, own[1].id), "True 0\n");
}

#[test]
fn a_comparison_that_becomes_is_gives_no_warning() {
    let src = "a = 'x y'\nb = ''.join(list(a))\ny = b == 'x y' and -1 != a != (1, 2)\nprint(y)\n";
    for (original, replacement, printed) in [
        ("b == 'x y'", "b is 'x y'", "False\n"),
        ("-1 != a != (1, 2)", "-1 is not a != (1, 2)", "True\n"),
        ("-1 != a != (1, 2)", "-1 != a is (1, 2)", "False\n"),
    ] {
        let id = id_of(src, original, replacement).to_string();
        let (output, result) = output_in(src, &[&id], "runtime");
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(error, "", "{}", result.source);
        assert_eq!(output.stdout, printed.as_bytes());
    }
}

#[test]
fn each_switch_changes_only_itself() {
    // `print` arguments are never mutated, so the value is computed first.
    let src = "x = (6 + 2) * 3\nprint(x)\n";
    assert_eq!(run(src, id_in(src, Mutator::Arithmetic, "6 + 2")), "12\n");
    assert_eq!(run(src, 0), "24\n");
}

#[test]
fn switches_are_written_exactly() {
    let cases = [
        (
            "x = 5\n",
            "x = ((5) if _chaos_rt.none(1, 2) else (5 + 1) if _chaos_rt.on(1) else (5 - 1))\n",
        ),
        (
            "if a:\n    pass\n",
            "if ((a) if _chaos_rt.none(1, 3) else (True) if _chaos_rt.on(1) else (False) if _chaos_rt.on(2) else (not a)):\n    pass\n",
        ),
        ("run(x)\n", "((run(x)) if _chaos_rt.none(1, 1) else None)\n"),
        (
            "async def f():\n    await run(x)\n",
            "async def f():\n    if _chaos_rt.on(1): return\n    ((await run(x)) if _chaos_rt.none(2, 2) else None)\n",
        ),
        (
            "if c:\n\tt += v\n",
            "if ((c) if _chaos_rt.none(1, 3) else (True) if _chaos_rt.on(1) else (False) if _chaos_rt.on(2) else (not c)):\n\tif _chaos_rt.on(4): t -= v\n\telse: t += v\n",
        ),
        (
            "match v:\n    case X:\n        pass\n    case Y if g:\n        pass\n",
            "match v:\n    case X if not _chaos_rt.on(1):\n        pass\n    case Y if  not _chaos_rt.on(2) and (((g) if _chaos_rt.none(3, 3) else (not g))):\n        pass\n",
        ),
        (
            "x = a and (b or c)\n",
            "x = ((a and (((b or c) if _chaos_rt.none(2, 2) else (b and c)))) if _chaos_rt.none(1, 1) else (a or (b or c)))\n",
        ),
    ];
    for (src, expected) in cases {
        assert_eq!(body(src), expected);
    }
}

#[test]
fn alternatives_keep_their_grouping() {
    let src = "x = 2 ** 3 ** 2\ny = 7 ^ 3 & 5\nprint(x, y)\n";
    let id = |original, replacement| id_of(src, original, replacement);
    let power = id("3 ** 2", "(3 * 2)");
    let and = id("3 & 5", "(3 | 5)");
    assert_eq!(run(src, power), format!("{} {}\n", 2u64.pow(6), 7 ^ 1));
    assert_eq!(run(src, and), format!("512 {}\n", 7 ^ (3 | 5)));
    // Typed over the old operator, where Python gives the new one other operands.
    let power = id("2 ** 3 ** 2", "2 ** 3 * 2");
    let and = id("7 ^ 3 & 5", "7 ^ 3 | 5");
    assert_eq!(run(src, power), format!("16 {}\n", 7 ^ 1));
    assert_eq!(run(src, and), format!("512 {}\n", (7 ^ 3) | 5));
}

#[test]
fn augmented_target_is_evaluated_once() {
    let src = "d={0:1}\ndef k():\n    print('k'); return 0\nd[k()] += 1\n";
    assert_eq!(run(src, 0), "k\n");
    assert_eq!(
        run(src, id_in(src, Mutator::Assignment, "d[k()] += 1")),
        "k\n"
    );
}

#[test]
fn empty_body_keeps_docstring_and_generators() {
    let src = r#"import asyncio
def f():
    """Doc."""
    print("ran")
    return 1
def gen():
    x = 1
    yield x
async def agen():
    x = 2
    yield x
async def collect():
    values = []
    async for value in agen():
        values.append(value)
    return values
print(f.__doc__, f(), list(gen()), asyncio.run(collect()))
"#;
    assert_eq!(run(src, 0), "ran\nDoc. 1 [1] [2]\n");
    let block = |function: &str| {
        mutants(src)
            .iter()
            .find(|m| m.mutator == Mutator::Block && m.function == function)
            .unwrap()
            .id
    };
    assert_eq!(run(src, block("f")), "Doc. None [1] [2]\n");
    assert_eq!(run(src, block("gen")), "ran\nDoc. 1 [] [2]\n");
    assert_eq!(run(src, block("agen")), "ran\nDoc. 1 [1] []\n");
}

#[test]
fn errors_show_original_lines() {
    let src = "def f(a):\n    x = 1\n    x += a\n    return x / 0\nf(1)\n";
    assert_eq!(traceback_line(src, 0), 4);
    // Alternatives of several lines, above and around the failing line.
    let src = "def f(a):\n    y = (a *\n         2 -\n         1)\n    z = [\n        a < 1,\n        a / 0,\n    ]\nf(1)\n";
    assert_eq!(traceback_line(src, 0), 7);
    // The end of one alternative and the start of the next switch share a new line, and the
    // failing operation starts there.
    let nested = "a = 1\nx = (\n    a +\n    a +\n    None)\n";
    assert_eq!(traceback_line(nested, 0), 3);
    // Inside the alternative itself.
    assert_eq!(
        traceback_line(src, id_in(src, Mutator::Boundary, "a < 1")),
        7
    );
    let src = "x = [1][0] + (\n    2 +\n    nope\n)\n";
    let outer = id_in(src, Mutator::Arithmetic, "[1][0] + ( 2 + nope )");
    assert_eq!(traceback_line(src, outer), 3);
}

#[test]
fn original_lines_for_every_new_line() {
    let i = instr(SRC);
    assert_eq!(i.line_map.len(), i.source.lines().count());
    // New lines that still end like an original line must map to that line.
    let mut checked = 0;
    for (number, original) in (1..).zip(SRC.lines()) {
        if SRC.lines().filter(|l| l.ends_with(original)).count() > 1 {
            continue;
        }
        for (new, line) in i.source.lines().zip(&i.line_map) {
            if new.ends_with(original) {
                assert_eq!(*line, number, "{new}");
                checked += 1;
            }
        }
    }
    assert!(checked > 20, "{checked}");
    let i = instr("\"\"\"d\"\"\"\nx = (a and\n     b)\ny = c\nz += c\n");
    let lines: Vec<(u32, &str)> = i.line_map.iter().copied().zip(i.source.lines()).collect();
    assert_eq!(
        lines[3..],
        [
            (2, "x = (((a and"),
            (3, "     b) if _chaos_rt.none(1, 1) else (a or"),
            (3, "     b)))"),
            (4, "y = c"),
            (5, "if _chaos_rt.on(2): z -= c"),
            (5, "else: z += c"),
            (5, "_chaos_rt.end(\"tok\")"),
        ]
    );
}

#[test]
fn lines_ended_by_a_lone_carriage_return_count() {
    // Python counts them, so the map must as well.
    assert_eq!(traceback_line("a = 1\rb = 2\ra / 0\r", 0), 3);
}

#[test]
fn header_goes_after_docstring_and_future_lines() {
    let cases = [
        ("", 0),
        ("# only a comment", 1),
        ("\u{feff}", 0),
        ("\u{feff}# only a comment\n", 1),
        ("x = 1", 0),
        ("#!/usr/bin/python\n# -*- coding: utf-8 -*-\nx = 1\n", 2),
        ("\"\"\"Doc.\"\"\"", 1),
        ("\"\"\"Doc.\"\"\"\nx = 1", 1),
        ("\"\"\"Doc.\"\"\"; x = 1; y = 2\n", 1),
        ("\"\"\"Doc.\"\"\"; \\\n  x = 1\n", 2),
        ("\"\"\"Doc.\"\"\"\nfrom __future__ import annotations\n", 2),
        (
            "\"\"\"Doc.\"\"\"; from __future__ import annotations; x = 1\n",
            1,
        ),
        (
            "from __future__ import annotations\nfrom __future__ import (\n  division)\nx = 1\n",
            3,
        ),
        ("from __future__ import annotations;\n", 1),
    ];
    for (src, before) in cases {
        let i = instr(src);
        let lines: Vec<&str> = i.source.lines().collect();
        assert!(
            lines[before].starts_with("import sys as _chaos_sys; "),
            "{lines:?}"
        );
        assert_eq!(
            lines[before + 1],
            "import chaos_runtime as _chaos_rt; _chaos_rt.begin(\"tok\", __file__)"
        );
        assert_eq!(lines.last(), Some(&"_chaos_rt.end(\"tok\")"));
        assert_eq!(i.line_map.len(), lines.len());
        assert!(i.line_map.is_sorted() && i.line_map[0] == 1, "{i:?}");
        let (output, _) = output_in(src, &["0", "show"], "runtime");
        assert_eq!(stdout(output, &i.source), "ended\n");
        let doc = format!("{src}\nprint(__doc__)\n");
        assert_eq!(run(&doc, 0), run_plain(&doc));
    }
}

#[test]
fn runtime_folder_with_unusual_characters() {
    let folder = "it's \"q\" \\n {x} caf\u{e9} \u{1f40d}\nend";
    let (output, result) = output_in("print('ok')\n", &["0"], folder);
    assert_eq!(stdout(output, &result.source), "ok\n");
    // ASCII only, so a coding comment in the file cannot change its meaning.
    assert!(result.source.is_ascii());
}

#[cfg(target_os = "linux")]
#[test]
fn runtime_folder_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let dir = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
    let source = instrument_in("", dir).source;
    assert!(source.contains(r#"append("/tmp/\udcff")"#), "{source}");
}

/// Code written without spaces, and the same with spaces, where every mutator writes
/// something. The two must give the same program with the same switches.
const TIGHT: [(&str, &str); 26] = [
    ("x=a==b", "x = a == b"),
    ("x=1<a", "x = 1 < a"),
    ("x=1.<a", "x = 1. < a"),
    ("x=a[-1]=='%'", "x = a[-1] == '%'"),
    ("x='a'!=b", "x = 'a' != b"),
    ("x=(a)==(b)", "x = (a) == (b)"),
    ("x=a is(b)", "x = a is (b)"),
    ("x=(a)is b", "x = (a) is b"),
    ("x=[a]in(b)", "x = [a] in (b)"),
    ("x=a!=b==c>=d", "x = a != b == c >= d"),
    ("x=f'{a==b}{a<1}'", "x = f'{a == b}{a < 1}'"),
    ("x=(a)and(b)or[c]", "x = (a) and (b) or [c]"),
    ("x='a'and'b'or'c'", "x = 'a' and 'b' or 'c'"),
    ("x=not(a)", "x = not (a)"),
    ("x=(a)if(b)else-c", "x = (a) if (b) else -c"),
    ("x=a-b*-c**-d", "x = a - b * -c ** -d"),
    (
        "x=a//b%c<<d>>e&f|g^h",
        "x = a // b % c << d >> e & f | g ^ h",
    ),
    ("x=~a<-b", "x = ~a < -b"),
    ("a+=1;", "a += 1;"),
    ("a+=1", "a += 1"),
    ("a[b==c]-=d==e", "a[b == c] -= d == e"),
    ("x={**a}", "x = {**a}"),
    ("x=[a,1,True,{b:'t'}]", "x = [a, 1, True, {b: 't'}]"),
    ("x=any(a)", "x = any(a)"),
    ("run(a==b,*c,**d)", "run(a == b, *c, **d)"),
    (
        "@d\ndef f(a=-1):\n    for i in(a):\n        try:\n            if(a)and[i]:continue\n            while-a:\n                break\n        except(A,B):\n            assert-a\n    return-a==i\n",
        "@d\ndef f(a = -1):\n    for i in (a):\n        try:\n            if (a) and [i]: continue\n            while -a:\n                break\n        except (A, B):\n            assert -a\n    return -a == i\n",
    ),
];

#[test]
fn code_without_spaces_is_changed_like_code_with_spaces() {
    let mut wanted = HashSet::from([
        Mutator::Arithmetic,
        Mutator::Boundary,
        Mutator::Equality,
        Mutator::Logic,
        Mutator::Condition,
        Mutator::Boolean,
        Mutator::Number,
        Mutator::Assignment,
        Mutator::Return,
        Mutator::Call,
        Mutator::Block,
        Mutator::Branch,
        Mutator::Collection,
        Mutator::String,
        Mutator::Loop,
        Mutator::Decorator,
        Mutator::Exception,
        Mutator::Sign,
    ]);
    let dir = TempDir::new().unwrap();
    let write = |name: String, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    let guards = (
        "match a:\n    case[b]if(a)and b:\n        pass\n    case b if[a]:\n        pass\n    case b if-a:\n        pass\n    case c if\"a\"==b:\n        pass\n",
        "match a:\n    case [b] if (a) and b:\n        pass\n    case b if [a]:\n        pass\n    case b if -a:\n        pass\n    case c if \"a\" == b:\n        pass\n",
    );
    let all: Vec<_> = TIGHT.into_iter().chain([guards]).collect();
    for (index, (tight, spaced)) in all.iter().enumerate() {
        for m in mutants(tight) {
            wanted.remove(&m.mutator);
        }
        assert!(instr(tight).left_out.is_empty(), "{tight}");
        write(format!("{index}.tight"), &instr(tight).source);
        write(format!("{index}.spaced"), &instr(spaced).source);
    }
    assert!(wanted.is_empty(), "no snippet for {wanted:?}");
    let script = dir.path().join("check.py");
    write("check.py".to_string(), SAME_PROGRAM);
    let output = python(&script, &[&all.len().to_string()]);
    assert_eq!(stdout(output, ""), "same\n");
}

/// Compares the syntax trees, which know nothing of spaces, and reports every difference.
const SAME_PROGRAM: &str = r#"
import ast, pathlib, sys, warnings
warnings.simplefilter("error")
here, wrong = pathlib.Path(__file__).parent, []
for number in range(int(sys.argv[1])):
    tight, spaced = ((here / f"{number}.{kind}").read_text() for kind in ("tight", "spaced"))
    try:
        compile(tight, "tight", "exec")
        if ast.dump(ast.parse(tight)) == ast.dump(ast.parse(spaced)):
            continue
        why = "another program"
    except SyntaxError as error:
        why = f"{error.msg}: {error.text.strip()[:300]}"
    wrong.append(f"{number}: {why}")
print("\n".join(wrong) or "same")
"#;

#[test]
fn a_yield_in_a_comparison_stays_valid() {
    let src = "def g(x):\n    y = x == (yield)\n    z = (yield x) != (yield from y) < 1\n    return y\n\
               async def h(x):\n    return (await x) == (z := 1) != (lambda: 2)\n";
    let i = instr(src);
    assert!(i.left_out.is_empty());
    assert_compiles(&[i.source]);
}

#[test]
fn a_mutant_that_breaks_the_file_is_left_out_alone() {
    let src = "x = a + b\ny = a + c\nif x:\n    x += 1\n";
    let all = mutants(src);
    let source = instrument(src, &all, "tok", Path::new("/r"))
        .unwrap()
        .source;
    for (at, bad) in [
        ("a - b", "a -"),
        ("a - c", "yield )"),
        ("x -= 1", "x -= = 1"),
    ] {
        let mut all = all.clone();
        let m = (all.iter_mut()).find(|m| m.replacement == at).unwrap();
        m.replacement = bad.to_string();
        let id = m.id;
        let i = instrument(src, &all, "tok", Path::new("/r")).unwrap();
        let left: Vec<_> = i.left_out.iter().map(|l| (l.id, l.reason)).collect();
        assert_eq!(left, [(id, "its change is not valid Python here")], "{bad}");
        assert_compiles(std::slice::from_ref(&i.source));
        // Only what belongs to that mutant is missing.
        assert!(i.source.lines().count() >= source.lines().count() - 1);
        assert!(i.source.contains("(a * b)") && i.source.contains("(a * c)"));
    }
}

#[test]
fn a_mutant_that_only_the_interpreter_refuses_is_left_out() {
    // The parser takes these, and Python stops at them when it compiles.
    let src = "x = a + b\ny = a + c\n";
    let mut all = mutants(src);
    for (at, bad) in [("a - b", "(yield)"), ("a * c", "(await a)")] {
        let m = (all.iter_mut()).find(|m| m.replacement == at).unwrap();
        m.replacement = bad.to_string();
    }
    let bad: Vec<u32> = (all.iter())
        .filter(|m| m.replacement.contains("(yield)") || m.replacement.contains("await"))
        .map(|m| m.id)
        .collect();
    let dir = Path::new("/r");
    assert!(
        instrument(src, &all, "tok", dir)
            .unwrap()
            .left_out
            .is_empty()
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let compiler = || Some(Compiler::start(&common::python(), deadline).unwrap());
    let i = instrument_for(compiler(), src, &all, "tok", dir).unwrap();
    let left: Vec<u32> = i.left_out.iter().map(|l| l.id).collect();
    assert_eq!(left, bad);
    assert_compiles(std::slice::from_ref(&i.source));
    // Another copy of the project gets the same file.
    assert_eq!(
        instrument_again(src, &all, &i.left_out, "tok", dir).unwrap(),
        i
    );
    // A file that does not compile by itself is no fault of the mutants.
    let broken = "x = a + b\nreturn x\n";
    let i = instrument_for(compiler(), broken, &mutants(broken), "tok", dir).unwrap();
    assert!(i.left_out.is_empty());
}

#[test]
fn unusual_sources_stay_valid() {
    let sources = [
        "def f(a):\n\tif a > 1:\n\t\ta += 1\n\treturn a\n",
        "def f(a):\r\n    x = (a +\r\n      1)\r\n    x += 1\r\n    return x\r\n",
        "\u{feff}x = 1 + 1\n",
        "\u{feff}x += 1\n",
        "# -*- coding: latin-1 -*-\nx = 1 + 1\n",
        "\"\"\"Doc.\"\"\"\nfrom __future__ import annotations\nx = 1 + 1\n",
        "async def f(g):\n    return await g() + await g()\n",
        "async def f(g):\n    x = 0\n    x += await g()\n    return x\n",
        "if (y := 3) > 2:\n    pass\nif z := 1 + 1:\n    pass\n",
        "f = lambda a=1 + 1, *b: a - 1\n",
        "a = 1\nx = f'{a + 1:>{a + 2}} {f\"{a - 1}\"} {\"s\" if a else \"t\"}'\n",
        "x = f'''{\n  a + 1\n} {f\"{a == 'b'}\"}'''\n",
        "f(\n    a + 1,  # one\n    b=2,\n    *c or d,\n    **e or g,\n)\n",
        "x = 1 + \\\n    2\nif x:\n    \\\n  x += 1\n",
        "if a:\n    x \\\n        += 1  # more\n",
        "def f():\n    \\\n  x = 1\n    return x\n",
        "match a + 1, b:\n    case 1, if a:\n        pass\n    case (2) if (y := a): pass\n    case x, :\n        pass\n    case (3  # c\n    ):\n        pass\n",
        "match -a:\n    case _: pass\n",
        "def f(a):\n    return *a, 1\ndef g(a):\n    return 1,\n",
        "def f():\n    @d(1)\n    def g(): pass\n    return g\n",
        "x = 1if a>1else 2\ny = not(a)and(b)\n",
        "x = a[1 - 1:b + 1, ::2]\na[b + 1], c = 1, 2\ndel a[b + 1]\n",
        "def f(a):\n    x = yield a + 1\n    x += yield\n",
        "[a for a in b if a > 1 if not a]\n",
    ];
    let results: Vec<String> = sources.iter().map(|src| instr(src).source).collect();
    for (src, result) in sources.iter().zip(&results) {
        assert!(instr(src).left_out.is_empty());
        assert_ne!(*result, *src);
    }
    assert_compiles(&results);
}

#[test]
fn f_strings_stay_valid_before_python_3_12() {
    let src = "a = 1\nprint(f\"{a}\")\nx = f\"{a + 1!r:>{a + 3}} {'s'} {''}\" f'{\"t\"}' f'''{f\"{'q'}\"} {\n  a * 2}'''\n";
    let i = instr(src);
    assert!(i.left_out.is_empty());
    let field = i.source.split("f\"{((a").nth(1).unwrap();
    assert!(field.contains(") else (''))"));
    assert!(!field.contains('\\'));
    assert_compiles(&[i.source]);
}

#[test]
fn alternatives_that_cannot_stand_in_an_f_string_are_left_out() {
    let src = "x = f\"{a + b}\"\ny = f'''{a + c}'''\n";
    let mut all = mutants(src);
    // One in each string.
    all.retain(|m| ["a - b", "a - c"].contains(&m.replacement.as_str()));
    let in_field: Vec<Mutant> = all.clone();
    for bad in ["\"\"", "'\\n'", "1 # c\n", "(1\n)"] {
        all[0].replacement = bad.to_string();
        let i = instrument(src, &all, "tok", Path::new("/r")).unwrap();
        let ids: Vec<u32> = i.left_out.iter().map(|l| l.id).collect();
        assert_eq!(ids, [in_field[0].id], "{bad}");
        assert!(i.source.contains("f\"{a + b}\""));
        assert!(i.source.contains("f'''{((a + c) if"));
    }
    // Fine between triple quotes.
    let mut all = in_field;
    all[1].replacement = "(1\n)".to_string();
    assert!(
        instrument(src, &all, "tok", Path::new("/r"))
            .unwrap()
            .left_out
            .is_empty()
    );
}

#[test]
fn template_strings_show_their_source_so_they_are_left_alone() {
    // `t"{a + 1}"` keeps the text `a + 1` as a value the program can read.
    let src = "x = t\"{a and b} {f'{b or c}'}\"\ny = a and b\n";
    let i = instr(src);
    assert_eq!(i.left_out.len(), 2);
    assert!(i.source.contains("x = t\"{a and b} {f'{b or c}'}\"\n"));
    assert!(
        i.source
            .contains("y = ((a and b) if _chaos_rt.none(3, 3) else (a or b))\n")
    );
}

#[test]
fn nesting_deeper_than_python_allows_is_left_out() {
    let chain = format!("a = 1\nx = [{}a]\nprint(x)\n", "a - ".repeat(150));
    let i = instr(&chain);
    assert!(
        !i.left_out.is_empty() && i.left_out.len() < 100 * 11,
        "{}",
        i.left_out.len()
    );
    assert!(i.left_out.is_sorted_by_key(|l| l.id));
    assert_eq!(run(&chain, 0), run_plain(&chain));
    // The outermost is kept. Before it come the two mutants of the number in `a = 1` and
    // the list.
    assert_eq!(run(&chain, 4), "[-147]\n");
}

#[test]
fn decodes_utf8_and_names_other_encodings() {
    let unsupported = |name: &str| {
        Err(DecodeError::Unsupported {
            encoding: name.to_string(),
        })
    };
    let ok = |text: &str| Ok(text.to_string());
    assert_eq!(decode_source("é = 1".as_bytes()), ok("é = 1"));
    assert_eq!(decode_source(b""), ok(""));
    for name in ["utf-8", "UTF8", "utf_8", "utf-8-unix"] {
        let text = format!("#!/bin/sh\n# vim: set fileencoding={name} :\nx = 'é'\n");
        assert_eq!(decode_source(text.as_bytes()), ok(&text));
    }
    // All ASCII means the same in both encodings.
    let ascii = "# -*- coding: latin-1 -*-\nx = 1\n";
    assert_eq!(decode_source(ascii.as_bytes()), ok(ascii));
    assert_eq!(
        decode_source(b"# -*- coding: latin-1 -*-\nx = '\xe9'\n"),
        unsupported("latin-1")
    );
    // Valid UTF-8 bytes, but Python reads them as two other characters.
    assert_eq!(
        decode_source("\n# coding=cp1252\nx = 'é'\n".as_bytes()),
        unsupported("cp1252")
    );
    // Only a comment on the first two lines counts, and the second only after a comment
    // or an empty line.
    let late = "x = 1\n# coding: latin-1\ny = 'é'\n";
    assert_eq!(decode_source(late.as_bytes()), ok(late));
    let third = "\n\n# coding: latin-1\ny = 'é'\n";
    assert_eq!(decode_source(third.as_bytes()), ok(third));
    assert_eq!(decode_source(b"x = '\xe9'\n"), Err(DecodeError::Invalid));
    assert!(
        DecodeError::Unsupported {
            encoding: "latin-1".into()
        }
        .to_string()
        .contains("latin-1")
    );
}
