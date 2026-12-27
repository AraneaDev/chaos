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
  is no `Box<str>`, and Chaos makes `"".into()`. The same for a `Box` of a slice, and for a `Cow`.
  A `Box<dyn ..>` or a `&dyn ..` has no value that can be made up.
  "test code behind a `cfg` that cargo-mutants does not know": such as `#[cfg(all(test, unix))]`.
  It only knows `#[cfg(test)]`, and no test tests such code.
- What Chaos lists itself as left out or skipped, with its reason, for that place and that kind of
  change.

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

CARGO_MUTANTS = "27.1.0"
OTHER_SIDES = "the new sign takes other sides, where Chaos keeps those of the old one"
OTHER_WORDS = "the same value, written in another way"
NOTHING = "changes nothing"
NO_SUCH_VALUE = "a value that does not compile for this type"
TEST_CODE = "test code behind a `cfg` that cargo-mutants does not know"
# What a function gives back, and what cargo-mutants makes of it.
NO_SUCH_VALUES = [
    (r"\bBox<str>", r"\bBox::new\(\""),
    (r"\bBox<\[", r"\bBox::new\((Box|Vec)::leak\("),
    (r"\bBox<dyn\b", r"\bBox::new\(Default::default\(\)\)"),
    (r"&(?:'\w+ )?(?:mut )?\(?dyn\b", r"\bBox::leak\(Box::new\(Default::default\(\)\)\)"),
    (r"\bCow<", r"\bCow::(Borrowed\(Default::default\(\)\)|Owned\(Default::default\(\)\.to_owned)"),
]
COLLECTIONS = "HashSet|BTreeSet|HashMap|BTreeMap|VecDeque|BinaryHeap|LinkedList"
# As in src/rust/find.rs. It is about one value, and the other reasons for `block` about all of them.
CALLS_ITSELF = "`Default::default()` would call itself here"


# --- Reading Rust. Source is one character per byte (latin-1), since both tools' places become
# bytes. ----------------------------------------------------------------------------------------

Token = collections.namedtuple("Token", "text start end")

TOKEN = re.compile(
    r"""
    (?P<space>\s+|//[^\n]*)
  | (?P<comment>/\*)
  | (?P<raw>(?:b|c)?r(?P<hashes>\#*)".*?"(?P=hashes))
  | (?:b|c)?"(?:\\.|[^"\\])*"
  | b?'(?:\\.[^'\n]*|[\x00-\x26\x28-\x5b\x5d-\x7f]|[\x80-\xff]{2,4})'
  | '[A-Za-z_\x80-\xff][\w\x80-\xff]*
  | (?:r\#)?[A-Za-z_\x80-\xff][\w\x80-\xff]*
  | 0x\w+
  | \d\w*(?:\.\d\w*)?(?:(?<=[eE])[+-]\d\w*)?
  | <<=|>>=|\.\.\.|\.\.=|::|->|=>|==|!=|<=|>=|&&|\|\||[-+*/%^&|]=|<<|>>|\.\.
  | .
    """,
    re.X | re.S,
)


def after_comment(code, at):
    """The end of the comment that starts here. Comments of Rust can hold others."""
    depth = 0
    for mark in re.compile(r"/\*|\*/").finditer(code, at):
        depth += 1 if mark.group() == "/*" else -1
        if depth == 0:
            return mark.end()
    return len(code)


def tokens(code):
    """The tokens of the code, without layout and comments."""
    found, at = [], 0
    while at < len(code):
        match = TOKEN.match(code, at)
        at = after_comment(code, at) if match["comment"] else match.end()
        if not match["comment"] and not match["space"]:
            found.append(Token(match.group(), match.start(), match.end()))
    return found


OPENING, CLOSING = "([{", ")]}"
ASSIGNMENTS = ("=", "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<=", ">>=")
# From loose to tight. The first one goes from right to left.
LEVELS = [
    ASSIGNMENTS, ("||",), ("&&",), ("==", "!=", "<", "<=", ">", ">="), ("|",), ("^",), ("&",),
    ("<<", ">>"), ("+", "-"), ("*", "/", "%"), ("as",),
]  # fmt: skip
LEVEL_OF = {sign: level for level, signs in enumerate(LEVELS) for sign in signs}
# What ends an operand and is none itself.
APART = {
    ",", ";", ":", "=>", "->", "..", "..=", "...", "#", "@", "$", "let", "else", "for", "in", "return",
    "break", "continue", "move", "async", "mut", "ref",
}  # fmt: skip


class Tree:
    """Reads a piece of code as a tree of operators, calls and brackets. It does not know types or
    items: those come out odd, but in the same way for the same tokens.

    `held` is the index of an operator that takes the sides that `sign` would take."""

    def __init__(self, texts, held=None, sign=None):
        self.texts = texts
        self.at = 0
        self.held = held
        self.sign = sign

    def peek(self):
        return self.texts[self.at] if self.at < len(self.texts) else ""

    def next(self):
        self.at += 1
        return self.texts[self.at - 1]

    def row(self, tested=False, statements=False):
        """Everything up to the bracket that closes, or up to the block behind what is `tested`,
        where a `{` does not start the fields of a struct."""
        found = []
        while self.peek() and self.peek() not in CLOSING:
            before = self.at
            if self.peek() == "{":
                if tested:
                    break
                found.append(self.group())
            elif self.is_branch() and statements and (not found or found[-1][0] in ("apart;", "branch", "{")):
                # A statement. No operator behind it belongs to it.
                branch = self.branch()
                found.append(self.chain(branch, tested) if self.peek() in (".", "?") else branch)
            elif self.is_head():
                found.append(self.head())
            elif self.peek() == "in":
                self.next()
                found.append(("in", self.row(tested=True)))
            elif self.peek() in APART:
                found.append(("apart;" if self.peek() == ";" else "apart", self.next()))
            else:
                found.append(self.expression(0, tested))
                if self.at == before:
                    found[-1] = ("apart", self.next())
        return tuple(found)

    def is_head(self):
        behind = self.texts[self.at + 1] if self.at + 1 < len(self.texts) else ""
        if self.peek() == "#":
            return behind in ("[", "!")
        return self.peek() in ("impl", "struct", "enum", "trait", "mod") or (self.peek() == "fn" and behind != "(")

    def head(self):
        """An attribute, or an item up to its `{` or `;`: no operator or call starts there."""
        found, depth, attribute = [], 0, self.peek() == "#"
        while self.peek() and (depth or self.peek() not in ("{", ";", *CLOSING)):
            depth += (self.peek() in OPENING) - (self.peek() in CLOSING)
            found.append(self.next())
            if attribute and depth == 0 and found[-1] == "]":
                break
        return ("apart;", tuple(found))

    def is_branch(self):
        behind = self.texts[self.at + 1] if self.at + 1 < len(self.texts) else ""
        return self.peek() in ("if", "while", "match") or (self.peek() in ("loop", "unsafe") and behind == "{")

    def branch(self):
        """An `if`, a `match` or a loop, with its blocks."""
        name = self.next()
        found = ["branch", name, self.row(tested=True)]
        if self.peek() == "{":
            found.append(self.group())
        if name == "if" and self.peek() == "else":
            self.next()
            found.append(self.branch() if self.peek() == "if" else self.group() if self.peek() else None)
        return tuple(found)

    def group(self):
        """What is in brackets, with them. `{ () }` is the same as `{}`."""
        opening = self.next()
        inside = self.row(statements=opening == "{")
        if self.peek():
            self.next()
        if opening == "{" and inside == (("(", ()),):
            inside = ()
        return (opening, inside)

    def expression(self, loosest, tested):
        left = self.operand(tested)
        while True:
            sign = self.peek()
            level = LEVEL_OF.get(self.sign if self.at == self.held else sign)
            if level is None or level < loosest:
                return left
            self.next()
            left = (sign, left, self.expression(level + (level > 0), tested))

    def operand(self, tested):
        sign = self.peek()
        if sign in ("-", "!", "*", "&", "&&"):
            self.next()
            if sign[0] == "&" and self.peek() == "mut":
                sign += self.next()
            inner = ("before", sign.replace("&&", "&"), self.operand(tested))
            return ("before", "&", inner) if sign.startswith("&&") else inner
        if sign in ("|", "||"):
            return self.closure(tested)
        if self.is_branch():
            return self.chain(self.branch(), tested)
        if sign == "(":
            group = self.group()
            inside = group[1]
            # Brackets around one thing only hold it together.
            alone = len(inside) == 1 and inside[0] is not None and inside[0][0] not in ("apart", "apart;", "{")
            return self.chain(inside[0] if alone else group, tested)
        if sign == "[":
            return self.chain(self.group(), tested)
        if sign == "<":
            return self.chain(("type", self.angle()), tested)
        if not re.match(r"""[\w'"\x80-\xff]""", sign) or sign in APART or sign == "as":
            return None
        return self.chain(("name", self.next()), tested)

    def closure(self, tested):
        inputs = []
        if self.next() == "|":
            depth = 0
            while self.peek() and (depth or self.peek() != "|"):
                depth += (self.peek() in OPENING) - (self.peek() in CLOSING)
                inputs.append(self.next())
            if self.peek():
                self.next()
        return ("closure", tuple(inputs), self.expression(0, tested))

    def angle(self):
        """The types in `<..>`."""
        found, depth = [], 0
        while self.peek():
            found.append(self.next())
            depth += found[-1].count("<") - (found[-1].count(">") if found[-1] not in ("->", "=>") else 0)
            if depth <= 0:
                break
        return tuple(found)

    def chain(self, base, tested):
        """Everything that is behind an operand: fields, calls, indexes, `?`."""
        steps = []
        if base[0] == "chain" and self.peek() != "(":
            base, steps = base[1], list(base[2])
        while True:
            sign = self.peek()
            if sign in (".", "::"):
                self.next()
                steps.append((sign, self.angle() if self.peek() == "<" else self.next() if self.peek() else ""))
            elif sign == "?":
                steps.append(self.next())
            elif sign in ("(", "["):
                steps.append(self.group())
            elif sign == "!" and self.at + 1 < len(self.texts) and self.texts[self.at + 1] in OPENING:
                steps.append((self.next(), self.group()))
            elif sign == "{" and not tested and self.names_a_type():
                steps.append(self.group())
            else:
                return ("chain", base, tuple(steps)) if steps else base

    def names_a_type(self):
        return self.at > 0 and re.match(r"[A-Z]", self.texts[self.at - 1]) is not None


def tree(texts, held=None, sign=None, statements=True):
    reader = Tree(texts, held, sign)
    found = [reader.row(statements=statements)]
    while reader.peek():
        # A bracket that closes nothing.
        found += [reader.next(), reader.row()]
    return found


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


def needs_test(condition):
    """Whether a `cfg` with these tokens in it only holds in a test, as `needs_test` in
    src/rust/find.rs tells it."""
    if condition[:1] not in (["all"], ["any"]):
        return condition == ["test"]
    parts, depth = [[]], 0
    for text in condition[2:-1]:
        depth += (text == "(") - (text == ")")
        if text == "," and depth == 0:
            parts.append([])
        else:
            parts[-1].append(text)
    held = [needs_test(part) for part in parts if part]
    return any(held) if condition[0] == "all" else bool(held) and all(held)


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
        """The index of the token that closes this bracket."""
        depth = 0
        for at in range(opening, len(self.tokens)):
            depth += (self.tokens[at].text in OPENING) - (self.tokens[at].text in CLOSING)
            if depth == 0:
                return at
        return None

    def line_before(self, offset):
        """The line of the last token before this place."""
        before = self.tokens[max(0, bisect.bisect_left(self.starts, offset) - 1)]
        return self.source.count("\n", 0, before.start) + 1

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
                while self.tokens[end + 1].text == "#":
                    end = self.closes(end + 2)
                while self.tokens[end + 1].text not in ("{", ";"):
                    end = self.closes(end + 1) if self.tokens[end + 1].text in OPENING else end + 1
                last = self.closes(end + 1) if self.tokens[end + 1].text == "{" else end + 1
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
            there = [each for each in there if each["mutator"] == "block"]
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
            holds = each["start"] <= start and end <= each["end"]
            if holds or (head and head[0] <= each["start"] and each["end"] <= head[1]):
                return each["reason"]
        return None

    def reason(self, theirs, edit):
        """What this change of cargo-mutants counts as, or None when Chaos lacks it."""
        if theirs["genre"] == "FnValue" and in_other_words(self.source[edit[0] : edit[1]]) == in_other_words(edit[2]):
            return NOTHING
        found = self.match(theirs, edit, self.listing["mutants"])
        if found:
            return f"exception: {found[0]}" if found[0] else "the same"
        for name, changes in (("left out", self.listing["left_out"]), ("ignored", self.listing.get("ignored", []))):
            if found := self.match(theirs, edit, changes):
                return f"{name}: {found[1]['reason']}"
        if why := self.skipped(theirs, edit):
            return f"skipped: {why}"
        returned = (theirs["function"] or {}).get("return_type", "") if theirs["genre"] == "FnValue" else ""
        if any(re.search(of, returned) and re.search(value, theirs["replacement"]) for of, value in NO_SUCH_VALUES):
            return f"exception: {NO_SUCH_VALUE}"
        return f"exception: {TEST_CODE}" if self.in_test_code(edit) else None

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
