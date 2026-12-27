"""Reads Rust as tokens and as a tree of operators, calls and brackets, for cargo_mutants_gaps.py
and compare_rust.py.

It does not know types or items. The code is one character per byte (latin-1), so that every place
is one in bytes."""

import collections
import re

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
  | \d\w*(?:\.\d\w*|\.(?![.\w\x80-\xff]))?(?:(?<=[eE])[+-]\d\w*)?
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


def closes(found, opening):
    """The index of the token that closes the bracket at the index `opening`, or None."""
    depth = 0
    for at in range(opening, len(found)):
        depth += (found[at].text in OPENING) - (found[at].text in CLOSING)
        if depth == 0:
            return at
    return None


# Keywords that start an item with a head, in which a `,` stands between types. Only words that can
# be no name: `union`, `default`, `auto`, `safe` and `macro_rules` can be that of a field.
HEADED = ("fn", "impl", "mod", "struct", "enum", "trait")
# What can stand before those.
QUALIFIERS = ("const", "async", "unsafe", "extern")
# What cannot start something new, so the thing with the `}` before it goes on: `if a {} else {}`,
# `A { b } => c`, `match a {}.b()` and `match a {}?`.
GOES_ON = ("else", "=>", ".", "?")


def token_before(found, at):
    """The text in front of the thing at the index `at` and of its attributes, or nothing."""
    at -= 1
    while at > 0 and found[at].text == "]":
        opening = next((i for i in range(at, 0, -1) if found[i].text == "[" and closes(found, i) == at), None)
        if opening is None or found[opening - 1].text != "#":
            break
        at = opening - 2
    return found[at].text if at >= 0 else ""


def end_of(found, at):
    """The index behind the thing that starts at the index `at`, behind its attributes: an item, a
    statement, a field, a variant, an arm or an argument.

    When it is not sure where that is, this is the first place where it can be: a `;`, a `,`, a `}`
    that closes, or the bracket around the thing. What is taken for too short shows up as a gap that
    is none. What is taken for too long hides one. Each way past such a place is named here."""
    texts = [each.text for each in found] + [""] * 4
    # Something in a row, which can be in `<..>` or be an input of a closure. No bracket ends those,
    # so a `>` that closes and a `|` or `||` do. No item or statement stands here.
    in_row = token_before(found, at) in ("<", ",", "|")
    angles = 0
    if texts[at] == "pub":
        at += 1
        if texts[at] == "(" and texts[at + 1] in ("crate", "super", "self", "in"):
            at = (closes(found, at) or at) + 1
    word = at
    while texts[word] in QUALIFIERS or (texts[word].endswith('"') and texts[word - 1] == "extern"):
        word += 1
    # Past a `,`: the head of an item, up to its block or its `;`.
    # `fn(` is a type.
    is_headed = not in_row and texts[word] in HEADED and texts[word : word + 2] != ["fn", "("]
    # Past a `,` and past a `}`: these always have a `;`. `const {`, `const |a|` and `static ||` are
    # expressions, and a constant has a type.
    name = at + 2 if texts[at + 1] == "mut" else at + 1
    has_end = texts[at] in ("let", "use", "type") or (texts[at] in ("const", "static") and texts[name + 1] == ":")
    has_end = has_end and not in_row
    while at < len(found):
        text = texts[at]
        # `T: A<u8>=u8` has a `>=` that closes. As a comparison it ends too early.
        if text in ("<", ">", "<<", ">>", ">=", ">>="):
            angles += text.count("<") - text.count(">")
        if text in CLOSING or (in_row and (angles < 0 or text in ("|", "||"))):
            return at
        if text == ";" or (text == "," and not is_headed and not has_end):
            return at + 1
        if text in OPENING:
            end = closes(found, at)
            if end is None:
                return len(found)
            # Past a `}`: also where the next word cannot start something new.
            if text == "{" and not has_end and texts[end + 1] not in GOES_ON:
                return end + 1
            at = end
        at += 1
    return at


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
