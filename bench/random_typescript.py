"""Writes random TypeScript and JavaScript files with odd forms, to compare tools on.

    python3 bench/random_typescript.py FOLDER COUNT SEED
    python3 bench/stryker_gaps.py --chaos target/release/chaos --quiet FOLDER/*

The same count and seed give the same files, whatever the count of another run was. The code is
never run. Some of it is not valid, which the comparison says of each file that Stryker cannot
read. `FOLDER` must not exist yet.
"""

import os
import random
import sys

OPERATORS = "+ - * / % ** & | ^ << >> >>> < <= > >= == != === !== && || ?? in instanceof".split()
ASSIGNMENTS = "= += -= *= /= %= **= &= |= ^= <<= >>= >>>= &&= ||= ??=".split()
METHODS = """
    trim slice sort reverse filter charAt substr substring some every min max startsWith
    endsWith toUpperCase toLocaleLowerCase setDate setUTCDate setTime setHours trimStart foo
    map push
""".split()
REGEXES = [
    "/^a+$/",
    "/[a-z]\\d*?/gi",
    "/(?<n>x|y){2,3}\\b/u",
    "/(?=a)b|^c/m",
    "/(?<!q)\\s[^x-z]/",
    "/a{1}\\.b?/",
    "/[\\w-]/",
    "/\\p{L}+/u",
    "/(?:ab)|$/",
    "/[]|[^]/",
    "/\\//",
]


class Code:
    """Writes the code of one file. `depth` ends what nests, and the other fields say what is
    allowed at the place that is being written."""

    def __init__(self, r, ext):
        self.random = r
        self.typed = ext in ("ts", "tsx", "mts", "cts")
        self.has_jsx = ext in ("tsx", "jsx", "js")
        self.depth = 0
        self.loop = 0
        self.in_async = False
        self.in_generator = False
        self.labels = []
        self.names = 0
        self.functions = 0
        self.classes = 0

    def one_of(self, *a):
        return self.random.choice(a)

    def chance(self, x):
        return self.random.random() < x

    def name(self):
        return self.one_of("a", "b", "c", "d", "e", "undefined", "x1", "Array", "min")

    def new_name(self):
        self.names += 1
        return f"v{self.names}"

    def type(self):
        return self.one_of(
            "number",
            "string",
            "A<B>",
            "{ a: 1 }",
            '"x" | 2',
            "string[]",
            "(a: number) => void",
            "typeof a",
            "[a: 1, b?: 2]",
        )

    def literal(self):
        return self.one_of(
            "0",
            "1",
            "5",
            "0x1F",
            "1.5",
            "1e30",
            "7n",
            "true",
            "false",
            "null",
            "undefined",
            '"s"',
            "''",
            "'it\\'s'",
            "`t`",
            "``",
            "`a${" + (self.expression() if self.chance(0.4) else "b") + "}c`",
            self.random.choice(REGEXES),
            '"é😀"',
            "[]",
            "({})",
            "this",
        )

    def args(self):
        return ", ".join(
            ("..." if self.chance(0.1) else "") + self.expression() for _ in range(self.random.randint(0, 2))
        )

    def in_brackets(self, x):
        return f"({x})"

    def expression(self):
        self.depth += 1
        try:
            if self.depth > 5:
                return self.one_of(self.name(), self.literal())
            return self.any_expression()
        finally:
            self.depth -= 1

    def operand(self):
        "something that can stand before a dot or in an operator"
        k = self.random.randint(0, 9)
        if k < 4:
            return self.name()
        if k < 7:
            return self.member()
        return self.in_brackets(self.expression())

    def member(self):
        self.depth += 1
        try:
            o = self.name() if self.depth > 5 or self.chance(0.5) else self.operand()
            for _ in range(self.random.randint(1, 3)):
                q = "?." if self.chance(0.35) else ""
                k = self.random.randint(0, 7)
                bang = "!" if self.typed and self.chance(0.07) else ""
                if k < 3:
                    o += bang + (q or ".") + self.random.choice(METHODS)
                elif k < 5:
                    o += (
                        bang
                        + (q or ".")
                        + self.random.choice(METHODS)
                        + (self.one_of("", "", "?."))
                        + "("
                        + self.args()
                        + ")"
                    )
                elif k == 5:
                    o += q + "[" + self.expression() + "]"
                elif k == 6:
                    o += (
                        q
                        + ("<" + self.type() + ">" if self.typed and self.chance(0.2) else "")
                        + "("
                        + self.args()
                        + ")"
                    )
                else:
                    o += bang + (q or ".") + "b"
            return o
        finally:
            self.depth -= 1

    def any_expression(self):
        k = self.random.randint(0, 40)
        if k < 5:
            return self.literal()
        if k < 8:
            return self.name()
        if k < 13:
            return self.member()
        if k < 20:
            op = self.random.choice(OPERATORS)
            left, r = self.operand(), self.operand()
            if self.chance(0.3):
                left = self.in_brackets(self.expression())
            if self.chance(0.3) and op not in ("??", "&&", "||", "**"):
                r = self.literal()
            if self.chance(0.25) and op in ("+", "-", "*", "&&", "||"):
                left = f"{self.operand()} {op} {left}"
            sp = self.one_of(" ", " ", "", "\n", " /* c */ ")
            if op in ("in", "instanceof") or (op in "+-/<" and not sp):
                sp = " "
            return f"{left}{sp}{op}{sp}{r}"
        if k == 20:
            return self.one_of("!", "-", "+", "~", "!!", "typeof ", "void ", "- -", "+-") + self.operand()
        if k == 21:
            return self.one_of("++", "--") + "a.b"
        if k == 22:
            return "x1" + self.one_of("++", "--")
        if k == 23:
            return self.in_brackets(f"{self.target()} {self.random.choice(ASSIGNMENTS)} {self.expression()}")
        if k == 24:
            return self.in_brackets(f"{self.operand()} ? {self.expression()} : {self.expression()}")
        if k == 25:
            return (
                "["
                + ", ".join(
                    self.one_of("", "...") * 0 + self.expression() for _ in range(self.random.randint(1, 3))
                )
                + self.one_of("", ",")
                + "]"
            )
        if k == 26:
            return self.in_brackets(self.object())
        if k in (27, 28, 29):
            return self.in_brackets(self.arrow())
        if k == 30:
            return self.in_brackets(self.function(""))
        if k == 31:
            return (
                self.one_of("new Array", "new Foo", "new a.B")
                + ("<string>" if self.typed and self.chance(0.2) else "")
                + self.one_of("", "(" + self.args() + ")")
            )
        if k == 32:
            return "Array(" + self.args() + ")"
        if k == 33:
            return (
                self.one_of("new RegExp", "RegExp")
                + "("
                + self.one_of('"^a+$"', '"[a-z]\\\\d"', "'a|b$'", '""', '"("')
                + self.one_of("", ', "g"')
                + ")"
            )
        if k == 34:
            return self.in_brackets(self.class_(""))
        if k == 35 and self.in_async:
            return self.in_brackets("await " + self.operand())
        if k == 36 and self.in_generator:
            return self.in_brackets(self.one_of("yield ", "yield* ", "yield ") + self.operand())
        if k == 37:
            return self.one_of("a", "a.b", "String.raw") + "`x${" + self.expression() + "}`"
        if k == 38 and self.typed:
            return (
                self.in_brackets(self.operand() + self.one_of(" as ", " satisfies ") + self.type())
                if self.chance(0.7)
                else self.in_brackets(self.literal() + " as const")
            )
        if k == 39 and self.has_jsx:
            return self.in_brackets(self.element())
        if k == 40:
            return self.in_brackets(f"{self.expression()}, {self.expression()}")
        if k == 35:
            return (
                self.one_of(
                    "import.meta.url",
                    'import("m")',
                    'require("m")',
                    'Symbol("s")',
                    "delete a?.b",
                    "delete a.b.trim",
                    "#p in a" if self.classes else "a",
                )
                if not self.classes or 1
                else ""
            )
        return self.name()

    def target(self):
        "something that can get a value, also in brackets, which the tree of Chaos does not have"
        target = self.one_of("a", "b.c", "a[0]")
        while self.chance(0.45):
            if self.typed and self.chance(0.5):
                forms = [f"{target} as any", f"{target} satisfies any", f"{target}!"]
                # In a .tsx file this would be an element.
                forms += [] if self.has_jsx else [f"<any>{target}"]
                target = self.random.choice(forms)
            between = self.one_of("", "", " ", "\n", " /* ) */ ")
            target = self.in_brackets(target + between) + self.one_of("", "", between)
        return target

    def element(self):
        self.depth += 1
        try:
            a = self.one_of("", ' id="x"', " {...a}", " on={" + self.expression() + "}", ' t={""}')
            if self.depth > 5 or self.chance(0.3):
                return f"<A{a} />"
            return (
                f"<{'b'}{a}>text {{{self.expression()}}}{{/* c */}}{self.element()}</b>"
                if self.chance(0.7)
                else f"<>{{{self.expression()}}}</>"
            )
        finally:
            self.depth -= 1

    def key(self):
        return self.one_of(
            "a", "b", "'k'", "5", "[" + self.expression() + "]", "['q']", "get", "async", "static"
        )

    def object(self):
        o = []
        for _ in range(self.random.randint(0, 3)):
            k = self.random.randint(0, 6)
            if k < 3:
                o.append(f"{self.key()}: {self.expression()}")
            elif k == 3:
                o.append("a")
            elif k == 4:
                o.append("..." + self.expression())
            elif k == 5:
                o.append(self.one_of("", "async ", "*", "async *", "get ") and self.method())
            else:
                o.append(self.method())
        return "{ " + ", ".join(o) + " }"

    def method(self):
        pre = self.one_of("", "", "async ", "*", "async *", "get ")
        return (
            pre
            + self.key()
            + ("()" if pre == "get " else "(" + self.params() + ")")
            + self.body("async" in pre, "*" in pre)
        )

    def params(self):
        o = []
        for i in range(self.random.randint(0, 2)):
            n = self.new_name()
            t = ": any" if self.typed and self.chance(0.3) else ""
            o.append(
                self.one_of(
                    n + t,
                    n + t,
                    n + t + " = " + self.one_of("-1", "2", self.expression()),
                    "{ " + n + " = " + self.expression() + " }" + t,
                    "[" + n + "]" + t,
                )
            )
        if self.chance(0.1):
            o.append("..." + self.new_name())
        return ", ".join(o)

    def body(self, a=False, g=False, first=""):
        old = (self.in_async, self.in_generator, self.loop, self.labels, self.functions)
        self.in_async, self.in_generator, self.loop, self.labels, self.functions = a, g, 0, [], 1
        try:
            return (
                " {"
                + self.one_of("", "", "", " 'use strict';" if 0 else "")
                + first
                + self.statements(self.random.randint(0, 3))
                + "}"
            )
        finally:
            self.in_async, self.in_generator, self.loop, self.labels, self.functions = old

    def arrow(self):
        a = self.chance(0.3)
        pr = self.params()
        h = (
            ("async " if a else "")
            + (self.one_of("x2", "(x2)") if self.chance(0.3) else f"({pr})")
            + (": any" if 0 else "")
            + " => "
        )
        if self.chance(0.4):
            return h + self.body(a)
        old = (self.in_async, self.in_generator)
        self.in_async, self.in_generator = a, False
        e = self.expression()
        self.in_async, self.in_generator = old
        return h + (self.in_brackets(e) if e.startswith("{") else e)

    def function(self, n):
        a, g = self.chance(0.3), self.chance(0.3)
        return (
            ("async " if a else "")
            + "function"
            + ("* " if g else " ")
            + n
            + "("
            + self.params()
            + ")"
            + (": any" if self.typed and self.chance(0.2) else "")
            + self.body(a, g)
        )

    def class_(self, n):
        self.classes += 1
        ext = self.chance(0.5)
        o = []
        self.depth += 1
        old = (self.in_async, self.in_generator)
        self.in_async = self.in_generator = False

        def dec():
            return self.one_of("", "", "", "@d ", '@d(1, "a") ', "@a.b ")

        if self.typed and self.chance(0.2):
            o.append("abstracted?: number;")
        o.append("#p = 1;")
        for _ in range(self.random.randint(0, 4)):
            k = self.random.randint(0, 8)
            if k < 3:
                o.append(dec() + self.one_of("", "static ") + self.method())
            elif k == 3:
                o.append(
                    dec()
                    + self.one_of("", "static ", "readonly " if self.typed else "")
                    + self.one_of("f", '"g"', "[h]")
                    + (": any" if self.typed and self.chance(0.3) else "")
                    + " = "
                    + self.expression()
                    + ";"
                )
            elif k == 4:
                o.append("static {" + self.statements(1) + "}")
            elif k == 5 and self.typed:
                key = self.one_of(f"z{len(o)}", f"'z {len(o)}'", f"['z{len(o)}']")
                o.append(f"accessor {key} = {self.expression()};")
            elif k == 6:
                o.append("set s" + str(len(o)) + "(v) { this.#p" + self.one_of("=", "+=", "&&=") + " v; }")
            elif k == 7 and self.typed:
                o.append(
                    "ov"
                    + str(len(o))
                    + "(a: 1): void; ov"
                    + str(len(o))
                    + "(a: any) { return super.foo?.(a); }"
                    if ext
                    else 'private q?: "x";'
                )
            elif k == 8:
                o.append("'m" + str(len(o)) + "'() { return this.#p?.x; }")
        if self.chance(0.4):
            pp = self.one_of("private a: number", "a = 1") if self.typed else "a = 1"
            o.append(
                "constructor("
                + pp
                + ")"
                + self.body(first="super(" + self.args().replace("this", "0") + ");" if ext else "")
            )
        self.in_async, self.in_generator = old
        self.classes -= 1
        self.depth -= 1
        return (
            "class "
            + n
            + (" extends " + self.one_of("A", "(a, B)", "f(1)") if ext else "")
            + " { "
            + " ".join(o)
            + " }"
        )

    def statements(self, n):
        return " " + " ".join(self.statement() for _ in range(n)) + " "

    def block(self):
        return self.one_of(
            "{" + self.statements(self.random.randint(0, 2)) + "}",
            "{" + self.statements(1) + "}",
            self.simple(),
            ";",
        )

    def simple(self):
        k = self.random.randint(0, 9)
        if k < 4:
            e = self.member()
            return (self.in_brackets(e) if e.startswith(("{", "function", "class", "let")) else e) + ";"
        if k == 4:
            return f"{self.one_of('a', 'b.c', 'a[0]', 'x1')} {self.random.choice(ASSIGNMENTS)} {self.expression()};"
        if k == 5:
            return "x1" + self.one_of("++", "--") + ";"
        if k == 6:
            return "throw " + self.one_of('new Error("x")', "new A", "a", self.expression()) + ";"
        if k == 7 and self.functions:
            return self.one_of("return;", "return " + self.expression() + ";")
        if k == 8 and self.loop:
            label = (" " + self.random.choice(self.labels)) if self.labels and self.chance(0.5) else ""
            return self.one_of("break", "continue") + label + ";"
        return ";" + self.in_brackets(self.expression()) + ";"

    def statement(self):
        self.depth += 1
        try:
            if self.depth > 6:
                return self.simple()
            k = self.random.randint(0, 19)
            if k < 6:
                return self.simple()
            if k < 8:
                return f"{self.one_of('const', 'let', 'var')} {self.new_name()}{': any' if self.typed and self.chance(0.2) else ''} = {self.expression()};"
            if k < 10:
                return f"if ({self.expression()}) {self.block()}" + (
                    f" else {self.block()}" if self.chance(0.4) else ""
                )
            if k in (10, 11, 12):
                self.loop += 1
                pre = ""
                if self.chance(0.3):
                    label = "l" + str(self.names)
                    self.names += 1
                    pre = label + ": "
                    self.labels = self.labels + [label]
                try:
                    b = self.block()
                    e = self.expression()
                    return pre + self.one_of(
                        f"while ({e}) {b}",
                        f"do {b} while ({e});",
                        f"for (;;) {b}",
                        f"for (let i = 0; {e}; i++) {b}",
                        f"for (const q of {self.operand()}) {b}",
                        f"for (const q in {self.operand()}) {b}",
                        f"for (let i = 0 /* ; */;; i++) {b}",
                        f"for await (const q of {self.operand()}) {b}"
                        if self.in_async
                        else f"while (true) {b}",
                    )
                finally:
                    self.loop -= 1
                    if pre:
                        self.labels = self.labels[:-1]
            if k == 13:
                self.loop_, self.loop = self.loop, self.loop
                cs = "".join(
                    f" case {self.expression()}:{self.one_of('', self.statements(1) + 'break;', '{' + self.statements(1) + '}', self.statements(2))}"
                    for _ in range(self.random.randint(0, 3))
                )
                return f"switch ({self.expression()}) {{{cs}{self.one_of('', ' default:' + self.statements(1), ' default:')} }}"
            if k == 14:
                return (
                    "try {"
                    + self.statements(1)
                    + "}"
                    + self.one_of(
                        " catch {" + self.statements(1) + "}",
                        " catch (e) {" + self.statements(1) + "}",
                        " finally {" + self.statements(1) + "}",
                        " catch { } finally {" + self.statements(1) + "}",
                    )
                )
            if k == 15:
                return self.function(self.new_name())
            if k == 16:
                return self.class_(self.new_name())
            if k == 17:
                n = "b" + str(self.names)
                self.names += 1
                return f"{n}: {{{self.statements(1)} break {n}; }}"
            if k == 18 and self.typed:
                n = self.new_name()
                return (
                    self.one_of(
                        f'enum {n} {{ A = 1 + 2, B = "x", C = A | 4 }}',
                        f"const enum {n} {{ A = -1 }}",
                        f"type {n} = `a${{string}}` | 1;",
                        f"interface {n} {{ a?: 1 }}",
                    )
                    if self.depth == 1
                    else ";"
                )
            if k == 19:
                return "{" + self.statements(2) + "}"
            return self.simple()
        finally:
            self.depth -= 1

    def top(self):
        self.in_async = True
        k = self.random.randint(0, 9)
        n = self.new_name()
        if k == 0:
            return f"export const {n} = {self.expression()};"
        if k == 1:
            return "export " + self.function(n)
        if k == 2:
            return self.one_of("", "@d ", "@d({ a: 1 })\n") + "export " + self.class_(n)
        if k == 3 and self.typed:
            return self.one_of(
                f"declare const {n}: 1;",
                f"namespace {n} {{ export const a = {self.expression()}; }}",
                f'declare module "m{n}" {{ const a: 1; }}',
                f"export function {n}(a: 1): void; export function {n}(a: any) {{ return a && 1; }}",
            )
        if k == 4:
            return f'import {n} from "m"{self.one_of("", chr(32) + "with { type: " + chr(34) + "json" + chr(34) + " }")};'
        return self.statement()


def file(seed, index):
    """The extension and the text of one file."""
    r = random.Random(f"{seed}:{index}")
    ext = r.choice(["ts", "ts", "tsx", "js", "mjs", "jsx"])
    g = Code(r, "js" if ext == "mjs" else ext)
    parts = [g.top() for _ in range(r.randint(1, 6))]
    if r.random() < 0.1:
        parts.append(
            "export default " + r.choice(["'x'", g.in_brackets(g.expression()), "async () => 1"]) + ";"
        )
    nl = "\r\n" if r.random() < 0.1 else "\n"
    t = (
        ("\ufeff" if r.random() < 0.05 else "")
        + ("#!/usr/bin/env node\n" if r.random() < 0.05 else "")
        + ("'use strict';\n" if r.random() < 0.1 else "")
        + nl.join(parts)
        + nl
    )
    return ext, t


def main():
    folder, count, seed = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    os.mkdir(folder)
    for index in range(count):
        ext, text = file(seed, index)
        with open(os.path.join(folder, f"g{index:05}.{ext}"), "w", newline="") as opened:
            opened.write(text)


if __name__ == "__main__":
    main()
