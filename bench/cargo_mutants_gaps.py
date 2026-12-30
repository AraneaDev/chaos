#!/usr/bin/env python3
"""What cargo-mutants 27.1.0 changes in Rust files and Chaos does not.

    python3 bench/cargo_mutants_gaps.py --chaos CHAOS FILE [FILE ...]

Nothing is built and no test runs: both tools only list what they would change. Each file is copied
to an empty package, so the project is not touched, its settings do not count, and a file that
belongs to no package or that has the name of a test works too.

Two changes are the same when the file is the same program with either. Each is written into the
source, and the code around it is read as a tree of operators, calls and brackets. Comments, layout
and brackets that change nothing do not count. An arm that Chaos never lets match is the same as one
that is gone.

A change of cargo-mutants that Chaos does not make is printed, with what Chaos makes at that place,
unless it changes nothing, as `vec![]` in a function that is only `Vec::new()`, or is one of these:

- An exception:
  "the new sign takes other sides, where Chaos keeps those of the old one": cargo-mutants puts the
  sign in the text, so `a + b % c` becomes `(a * b) % c`. Chaos makes `a * (b % c)`, which is the
  same sign at the same place. The two can give other values, so a test can catch only one of them.
  "the same value, written in another way": `vec![]` and `Vec::new()`, `"xyzzy".into()` and
  `"xyzzy".to_string()`, `T::from_iter([a])` and `once(a).collect()`, `[a; 2]` and `from_fn(|_| a)`,
  `1.try_into().unwrap()` and `NonZeroU8::new(1).unwrap()`.
  "a value that does not compile for this type": `Box::new("")`
  is no `Box<str>`, and Chaos makes `"".into()`. The same for a `Box` of a slice, and for
  `Cow::Owned(Default::default().to_owned())`, of which the type is not known.
  A `Box<dyn ..>` or a `&dyn ..` has no value that can be made up.
  "test code behind a `cfg` that cargo-mutants does not know": such as `#[cfg(all(test, unix))]`.
  It only knows `#[cfg(test)]`, and no test tests such code.
- What Chaos lists itself as left out or skipped, with its reason, for that place and that kind of
  change. Only not that a constant cannot hold a switch when the place is in a closure in a `const` or
  a `static`: that runs later, like any other code.

Both are counted by their reason. At the end the kinds of gaps are counted, each with its shortest
example. The exit code is 1 when anything is missing or a file could not be compared.
"""

import bisect
import collections
import contextlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import stryker_gaps  # noqa: E402
from rust_reader import CLOSING, OPENING, closes, end_of, needs_test, tokens, tree  # noqa: E402

CARGO_MUTANTS = "27.1.0"
OTHER_SIDES = "the new sign takes other sides, where Chaos keeps those of the old one"
OTHER_WORDS = "the same value, written in another way"
NOTHING = "changes nothing"
NO_SUCH_VALUE = "a value that does not compile for this type"
TEST_CODE = "test code behind a `cfg` that cargo-mutants does not know"
# A type and what is in it, and what cargo-mutants makes of it.
NO_SUCH_VALUES = [
    (r"\bBox<", r"str>", r"\bBox::new\(\""),
    (r"\bBox<", r"\[", r"\bBox::new\((Box|Vec)::leak\("),
    (r"\bBox<", r"dyn\b", r"(?<!leak\()\bBox::new\(Default::default\(\)\)"),
    (r"&", r"(?:'\w+ )?(?:mut )?\(?dyn\b", r"\bBox::leak\(Box::new\(Default::default\(\)\)\)"),
    # `&OsStr` has a default itself. No `OsStr` fits in a `Box` that is made here.
    (r"&", r"(?:'\w+ )?(?:mut )?(?:::)?(?:\w+::)*(?:OsStr|CStr)\b", r"\bBox::leak\(Box::new\(Default::default\(\)\)\)"),
    (r"\bCow<", r"", r"\bCow::Owned\(Default::default\(\)\.to_owned"),
    # Of the types of `std`, only a reference to one of these has a default.
    (r"\bCow<(?:'\w+, )?", r"(?!\[|(?:::)?(?:\w+::)*(?:str|OsStr|CStr)\b)", r"\bCow::Borrowed\(Default::default\(\)\)"),
]
COLLECTIONS = "HashSet|BTreeSet|HashMap|BTreeMap|VecDeque|BinaryHeap|LinkedList"
# As in src/rust/find.rs. It is about one value, and the other reasons for `block` about all of them.
CALLS_ITSELF = "`Default::default()` would call itself here"
CONSTANT = "a constant cannot hold a switch"


# --- The two lists ------------------------------------------------------------------------------


def edit_of(source, theirs):
    """`(start, end, new code)` of a change of cargo-mutants, in bytes. It counts lines and
    characters from 1, a byte order mark too."""

    def offset(place):
        start = 0
        for _ in range(place["line"] - 1):
            start = source.index(b"\n", start) + 1
        end = source.find(b"\n", start)
        line = source[start : end if end >= 0 else len(source)].decode()
        return start + len(line[: place["column"] - 1].encode())

    return offset(theirs["span"]["start"]), offset(theirs["span"]["end"]), theirs["replacement"]


def kind_of_sign(sign):
    if sign in ("&&", "||"):
        return "logic"
    if sign in ("==", "!="):
        return "equality"
    if sign in ("<", "<=", ">", ">="):
        return "boundary"
    return "assignment" if sign.endswith("=") else "arithmetic"


def shown(code):
    code = " ".join(code.encode("latin-1").decode("utf-8", "replace").split())
    return code if len(code) <= 160 else code[:157] + "..."


def in_other_words(value):
    """A value with one way to write what can be written in several."""
    text = " ".join(each.text for each in tokens(value))
    # `core` is a part of `std` with the same paths.
    text = re.sub(r"\bcore ::", "std ::", text)
    # The type is that of the function either way, and `collect` finds it by itself.
    text = re.sub(r"(?:(?:(?<!\S):: )?\b[a-z]\w* :: )+(?=[A-Z])", "", text)
    text = text.replace("vec ! [ ]", "Vec :: new ( )").replace(". into ( )", ". to_string ( )")
    text = text.replace(":: std :: iter :: once (", "once (")
    while found := re.search(rf"\b(?:\w+ :: from_iter|(?:{COLLECTIONS}) :: from) \( \[ ", text):
        end = closing(text, found.end() - 2)
        text = f"{text[: found.start()]}once ( {text[found.end() : end].rstrip(' ,')} ) . collect ( ){text[end + 3 :]}"
    text = re.sub(r"\bNonZero\w* (?::: < \w+ > )?:: new \( (-? ?\w+) \) \. unwrap", r"\1 . try_into ( ) . unwrap", text)
    text = re.sub(r"\( (- \w+) \) \. try_into", r"\1 . try_into", text)
    for found in reversed(list(re.finditer(r"(?<!! )\[ ", text))):
        end = closing(text, found.start())
        if each := re.fullmatch(r"(.*) ; \w+ ", text[found.end() : end]):
            text = f"{text[: found.start()]}:: std :: array :: from_fn ( | _ | {each[1]} ){text[end + 1 :]}"
    return text


def closing(text, opening):
    """Where the bracket at `opening` closes, in tokens with spaces between them."""
    depth, at = 0, opening
    for each in text[opening:].split(" "):
        depth += (each in OPENING) - (each in CLOSING)
        if depth == 0:
            return at
        at += len(each) + 1
    return len(text)


def has_no_such_value(returned, value):
    """Whether this value cannot compile for the type. Only when each such part of the type is one
    without that value: which part a value is for is not looked up."""
    return any(
        re.search(made, value) and re.search(outer, returned) and not re.search(rf"{outer}(?!{inner})", returned)
        for outer, inner, made in NO_SUCH_VALUES
    )


class File:
    """One file, in which changes of both tools are compared."""

    def __init__(self, source, listing):
        self.bytes = source
        self.source = source.decode("latin-1")
        self.tokens = tokens(self.source)
        self.starts = [each.start for each in self.tokens]
        self.listing = listing

    def around(self, start, end):
        """The piece of code that holds these bytes, up to a `;` or the bracket around it. What
        is outside of it is the same with any change in it, and no operator reaches over its ends."""
        first, last = bisect.bisect_left(self.starts, start), bisect.bisect_left(self.starts, end)
        whole = [each.text for each in self.tokens[first:last]]
        if whole and whole[0] == "{" and self.closes(first) == last - 1:
            return start, end
        for step in (-1, 1):
            opens, closes = (CLOSING, OPENING) if step < 0 else (OPENING, CLOSING)
            at, depth = (first - 1, 0) if step < 0 else (last, 0)
            while 0 <= at < len(self.tokens):
                text = self.tokens[at].text
                if depth == 0 and (text == ";" or text in closes):
                    break
                depth += (text in opens) - (text in closes)
                at += step
            if step < 0:
                first = at + 1
            else:
                last = at
        ends = self.tokens[last - 1].end if last > first else end
        return min(start, self.starts[first] if first < len(self.starts) else start), max(end, ends)

    def closes(self, opening):
        return closes(self.tokens, opening)

    def body_of(self, edit):
        """Where the `{` of the function is whose value this replaces: right before it, or before
        the attributes that the body starts with."""
        at = bisect.bisect_left(self.starts, edit[0]) - 1
        while at > 0 and self.tokens[at].text == "]":
            opening = next(i for i in range(at, -1, -1) if self.tokens[i].text == "[" and self.closes(i) == at)
            at = opening - 3
        return self.tokens[max(at, 0)].start

    def line_of(self, offset):
        return self.source.count("\n", 0, offset) + 1

    def with_edit(self, piece, edit):
        start, end, new = edit
        return self.source[piece[0] : start] + new + self.source[end : piece[1]]

    def is_same(self, theirs, ours, keep_sides=False):
        """Whether the program is the same with either edit. With `keep_sides` the new sign of
        `theirs` takes the sides of the one that was there."""
        piece = self.around(min(theirs[0], ours[0]), max(theirs[1], ours[1]))
        left = tokens(self.with_edit(piece, theirs))
        right = [each.text for each in tokens(self.with_edit(piece, ours))]
        held = sign = None
        if keep_sides:
            held = bisect.bisect_left([each.start for each in left], theirs[0] - piece[0])
            sign = self.source[theirs[0] : theirs[1]]
        first = bisect.bisect_left(self.starts, piece[0])
        statements = first == 0 or self.tokens[first - 1].text not in ("(", "[")
        return tree([each.text for each in left], held, sign, statements) == tree(right, statements=statements)

    def own_edit(self, change):
        """What an audit puts into its copy for a change of Chaos."""
        new = change["written"].encode().decode("latin-1")
        # Chaos gives the code of an expression without the brackets that it gets.
        return change["start"], change["end"], new if change["mutator"] == "block" or not new else f"({new})"

    def pattern_of(self, edit):
        """The index of the first token of an arm, behind its attributes."""
        at = bisect.bisect_left(self.starts, edit[0])
        while self.tokens[at].text == "#":
            at = self.closes(at + 1) + 1
        return at

    def in_test_code(self, edit):
        """Whether this is in something with a `cfg` that only a test can meet."""
        for at in range(bisect.bisect_right(self.starts, edit[0]) - 2):
            if [each.text for each in self.tokens[at : at + 3]] != ["#", "[", "cfg"]:
                continue
            end = self.closes(at + 1)
            if end and needs_test([each.text for each in self.tokens[at + 4 : end - 1]]):
                first = end + 1
                while self.tokens[first].text == "#":
                    first = self.closes(first + 1) + 1
                last = end_of(self.tokens, first) - 1
                if self.tokens[end].end <= edit[0] < self.tokens[last].end:
                    return True
        return False

    def match(self, theirs, edit, changes):
        """`(name of the exception or None, the change of Chaos)` for the first that is the same."""
        genre = theirs["genre"]
        there = [each for each in changes if each["start"] < max(edit[1], edit[0] + 1) and edit[0] < each["end"]]
        if genre == "MatchArm":
            pattern = self.starts[self.pattern_of(edit)]
            for each in there:
                if (each["mutator"], each["start"], each["written"]) == ("match", pattern, "never matches"):
                    return None, each
            return None
        if genre == "FnValue":
            # A function can have others in it.
            there = [each for each in there if each["mutator"] == "block" and each["start"] == self.body_of(edit)]
        for each in there:
            if self.is_same(edit, self.own_edit(each)):
                return None, each
        for each in there:
            if genre == "BinaryOperator" and self.is_same(edit, self.own_edit(each), keep_sides=True):
                return OTHER_SIDES, each
            own = self.own_edit(each)[2].strip()
            if genre == "FnValue" and in_other_words(own[1:-1]) == in_other_words(edit[2]):
                return OTHER_WORDS, each
        return None

    def kind(self, theirs, edit):
        """The mutator of Chaos for this kind of change."""
        old = self.source[edit[0] : edit[1]]
        return {
            "BinaryOperator": lambda: kind_of_sign(old),
            "UnaryOperator": lambda: "logic" if old == "!" else "sign",
            "MatchArmGuard": lambda: "condition",
            "MatchArm": lambda: "match",
            "FnValue": lambda: "block",
            "StructField": lambda: "collection",
        }.get(theirs["genre"], lambda: None)()

    def in_closure(self, at):
        """Whether the code at this offset is in a closure in a `const` or a `static`, and in nothing
        there that the compiler works out, such as the length of an array."""
        texts = [each.text for each in self.tokens]
        at, depth, found = bisect.bisect_left(self.starts, at) - 1, 0, False
        # Whether something ends between here and the place, and whether that was a `;`.
        passed = semicolon = False
        while at >= 0:
            text, before = texts[at], texts[at - 1] if at else ""
            if text in CLOSING:
                depth += 1
            elif text in OPENING and depth:
                depth -= 1
            elif text in OPENING:
                if (text == "[" and semicolon) or (text == "{" and before in ("const", "<")):
                    return False
                passed = semicolon = False
            elif depth == 0 and text in ("const", "static") and texts[at + 1] not in ("{", "|", "||"):
                return found
            elif depth == 0 and text in (";", ","):
                passed, semicolon = True, semicolon or text == ";"
            elif depth == 0 and text in ("|", "||") and not passed:
                if text == "|":
                    at = next((i for i in range(at - 1, -1, -1) if texts[i] == "|"), 0)
                    before = texts[at - 1] if at else ""
                is_word = re.fullmatch(r"[\w\"'#.]+", before) and before not in ("move", "return", "async", "else", "static")
                found = found or not (is_word or before in CLOSING)
            at -= 1
        return False

    def skipped(self, theirs, edit):
        """Why Chaos skips the place of this change, or None."""
        kind, (start, end, new) = self.kind(theirs, edit), edit
        if theirs["genre"] == "MatchArm":
            start = end = self.starts[self.pattern_of(edit)]
        head = None
        if theirs["genre"] == "FnValue" and theirs["function"]:
            # What is wrong with the type is told there.
            head = edit_of(self.bytes, {**theirs, "span": theirs["function"]["span"]})[0], start
        for each in self.listing["skipped"]:
            if each["mutator"] != kind or (each["reason"] == CALLS_ITSELF and "Default::default()" not in new):
                continue
            if each["reason"] == CONSTANT and self.in_closure(start):
                continue
            holds = each["start"] <= start and end <= each["end"]
            if theirs["genre"] == "FnValue":
                holds = each["start"] == self.body_of(edit)
            if holds or (head and head[0] <= each["start"] and each["end"] <= head[1]):
                return each["reason"]
        return None

    def cover(self, theirs, edit):
        """What covers the same change as this one, when Chaos left that out for it."""
        covered = [m for m in self.listing.get("covered", []) if cover_of(self.listing, m)]
        found = self.match(theirs, edit, covered)
        return found and cover_of(self.listing, found[1])

    def reason(self, theirs, edit):
        """What this change of cargo-mutants counts as, or None when Chaos lacks it."""
        if theirs["genre"] == "FnValue" and in_other_words(self.source[edit[0] : edit[1]]) == in_other_words(edit[2]):
            return NOTHING
        found = self.match(theirs, edit, self.listing["mutants"])
        if found:
            return f"exception: {found[0]}" if found[0] else "the same"
        if self.cover(theirs, edit):
            return "covered by another change on the same line"
        for name, changes in (("left out", self.listing["left_out"]), ("ignored", self.listing.get("ignored", []))):
            if found := self.match(theirs, edit, changes):
                return f"{name}: {found[1]['reason']}"
        if why := self.skipped(theirs, edit):
            return f"skipped: {why}"
        returned = (theirs["function"] or {}).get("return_type", "") if theirs["genre"] == "FnValue" else ""
        if has_no_such_value(returned, theirs["replacement"]):
            return f"exception: {NO_SUCH_VALUE}"
        # An arm goes with its attributes, and what they say is about what is behind them.
        place = self.starts[self.pattern_of(edit)] if theirs["genre"] == "MatchArm" else edit[0]
        return f"exception: {TEST_CODE}" if self.in_test_code((place, *edit[1:])) else None

    def gap(self, theirs, edit):
        kind = self.kind(theirs, edit)
        piece = self.around(edit[0], edit[1])
        old, new = self.source[edit[0] : edit[1]], edit[2]
        sign = f" {old} with {new or 'nothing'}" if theirs["genre"].endswith("Operator") else ""
        there = [m for m in self.listing["mutants"] if m["mutator"] == kind and m["start"] <= edit[0] and edit[1] <= m["end"]]
        return {
            "line": theirs["span"]["start"]["line"],
            "kind": theirs["genre"] + sign,
            "original": shown(self.source[piece[0] : piece[1]]),
            "replacement": shown(self.with_edit(piece, edit)),
            "chaos": [f"{m['original']} -> {m['replacement']}"[:200] for m in there[:8]],
        }


def cover_of(listing, change):
    """What covers this change, when that is made and on the same line."""
    cover = change["covered_by"]
    made = (m for m in listing["mutants"] if cover["line"] == change["line"] and cover.items() <= m.items())
    return next(made, None)


def compare(source, mutants, listing):
    """How many changes of cargo-mutants count as what, and those that Chaos lacks."""
    file, counts, gaps = File(source, listing), collections.Counter(), []
    for theirs in mutants:
        start, end, new = edit_of(source, theirs)
        edit = start, end, new.encode().decode("latin-1")
        if reason := file.reason(theirs, edit):
            counts[reason] += 1
        else:
            gaps.append(file.gap(theirs, edit))
    return {"counts": dict(counts), "gaps": gaps}


# --- Asking cargo-mutants -----------------------------------------------------------------------


def program():
    """Where cargo puts it, when it is not on the PATH."""
    return shutil.which("cargo-mutants") or os.path.expanduser("~/.cargo/bin/cargo-mutants")


def version(name):
    done = subprocess.run([name, "mutants", "--version"], capture_output=True, text=True)
    return done.stdout.strip().removeprefix("cargo-mutants ")


@contextlib.contextmanager
def alone(file):
    """A package that has nothing but a copy of this file, as `src/lib.rs`."""
    with tempfile.TemporaryDirectory() as folder:
        os.mkdir(os.path.join(folder, "src"))
        shutil.copyfile(file, os.path.join(folder, "src", "lib.rs"))
        with open(os.path.join(folder, "Cargo.toml"), "w") as opened:
            opened.write('[package]\nname = "one"\nversion = "0.0.0"\nedition = "2024"\n\n[workspace]\n')
        yield folder


def cargo_mutants(name, file):
    """Every change that cargo-mutants makes in this file."""
    with alone(file) as folder:
        # Other files of the project are not there, which it warns about.
        command = [name, "mutants", "--list", "--json", "--no-config", "--dir", folder]
        env = {**os.environ, "CARGO_NET_OFFLINE": "true"}
        done = subprocess.run(command, capture_output=True, text=True, cwd=folder, env=env)
    if done.returncode != 0:
        raise RuntimeError(f"cargo-mutants: {done.stderr.strip()[-500:]}")
    return json.loads(done.stdout)


def chaos_list(chaos, file):
    with alone(file) as folder:
        return stryker_gaps.chaos_list(chaos, os.path.join(folder, "src", "lib.rs"))


class Helper:
    """Compares one file after the other."""

    def __init__(self, name):
        self.program = name

    def compare(self, file, _source, listing):
        if listing is None:
            return {"error": "Chaos gives no list"}
        with open(file, "rb") as opened:
            source = opened.read()
        try:
            return compare(source, cargo_mutants(self.program, file), listing)
        except (RuntimeError, RecursionError) as error:
            return {"error": str(error)}

    def close(self):
        pass


def main():
    parser = stryker_gaps.argument_parser(__doc__)
    parser.add_argument("--cargo-mutants", default=program(), help="the cargo-mutants program")
    options = parser.parse_args()
    try:
        there = version(options.cargo_mutants)
    except OSError as error:
        there = str(error)
    if there != CARGO_MUTANTS:
        sys.exit(f"cargo_mutants_gaps: this needs cargo-mutants {CARGO_MUTANTS}, and there is: {there or 'nothing'}")
    sys.setrecursionlimit(20000)
    return stryker_gaps.compare_files(options, Helper(options.cargo_mutants), list_of=chaos_list)


if __name__ == "__main__":
    sys.exit(main())
