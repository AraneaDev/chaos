"""Prints every change that cosmic-ray makes to a file and Chaos does not.

    /usr/bin/python3 bench/cosmic_ray_gaps.py --chaos target/release/chaos FILE...

Run it with the Python that has cosmic-ray installed. Nothing is tested: both tools only
list their changes. Each changed file is read as a syntax tree, and two changes are the same
when their trees are, after `simplified` has taken away differences that no program can
notice. A change of cosmic-ray that Chaos does not make is printed, unless it changes
nothing, does not compile, or is one of the exceptions that docs/languages/python.md names: those are
counted by their reason. So is one that Chaos leaves out because another change on the same line
covers it, but only when that other change is made. A change of Chaos is read as it is written into the file, which can differ
from how it is shown, and one that does not compile there is printed too. The exit code is 1
when anything is printed.

VariableReplacer and VariableInserter are left out. They only run when a configuration names
a variable for them.
"""

import argparse
import ast
import builtins
import collections
import json
import os
import re
import subprocess
import sys
import warnings

COSMIC_NEVER_RAISED = "CosmicRayTestingException"
CHAOS_NEVER_RAISED = "NeverRaised"
# What the copy of a file that Chaos makes imports.
RUNTIME = "_chaos_rt"
# As in src/switches.rs, which a test compares.
NOT_VALID = "its change is not valid Python here"

# As in src/python/find.rs, which a test compares.
TYPES = {
    "int",
    "float",
    "complex",
    "bool",
    "str",
    "bytes",
    "bytearray",
    "list",
    "tuple",
    "dict",
    "set",
    "frozenset",
    "type",
    "object",
}

# The same as a `not` in front, whatever a class says. `==` and `!=` are two methods.
OPPOSITE = {
    ast.Is: ast.IsNot,
    ast.IsNot: ast.Is,
    ast.In: ast.NotIn,
    ast.NotIn: ast.In,
}


def last_name(node):
    if isinstance(node, ast.Attribute):
        return node.attr
    return node.id if isinstance(node, ast.Name) else None


def is_number(node):
    return isinstance(node, ast.Constant) and type(node.value) in (int, float, complex)


def is_constant(node, value):
    return isinstance(node, ast.Constant) and node.value is value


def same(left, right):
    return ast.dump(left) == ast.dump(right)


# --- What no program can notice --------------------------------------------------------


def bound_names(tree):
    """The names that a file binds itself, so they are not what they are elsewhere. None when
    `from x import *` can bind any name."""
    found = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Name) and not isinstance(node.ctx, ast.Load):
            found.add(node.id)
        elif isinstance(node, ast.arg):
            found.add(node.arg)
        elif isinstance(node, ast.ImportFrom) and node.module in ("typing", "typing_extensions"):
            continue
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            names = [each.asname or each.name.split(".")[0] for each in node.names]
            if "*" in names:
                return None
            found.update(names)
        elif isinstance(node, (ast.Global, ast.Nonlocal)):
            found.update(node.names)
        elif isinstance(node, ast.MatchMapping):
            found.add(node.rest)
        elif not isinstance(node, ast.alias) and isinstance(getattr(node, "name", None), str):
            # A function, a class, a handler, a pattern or a type parameter.
            found.add(node.name)
    return found


class Simplifier(ast.NodeTransformer):
    """Writes code that means the same in the same way, also for a class that gives operators,
    `__bool__` and `__index__` a meaning of its own."""

    def __init__(self, bound):
        self.bound = bound

    def visit_Name(self, node):
        """How cosmic-ray writes one more than a float that is infinite."""
        return ast.Constant(float("inf")) if node.id == "inf" else node

    def visit_Call(self, node):
        """Chaos hides a constant from the compiler in a function that gives it back."""
        self.generic_visit(node)
        function = node.func
        if isinstance(function, ast.Attribute) and function.attr == "itself":
            if last_name(function.value) == RUNTIME:
                return node.args[0]
        return node

    def visit_For(self, node):
        """Over nothing, a tuple and a list do the same. An `async for` over either fails with
        a TypeError, whose message names the type, so there they are two things."""
        self.generic_visit(node)
        if isinstance(node.iter, ast.Tuple) and not node.iter.elts:
            node.iter = ast.List([], ast.Load())
        return node

    def visit_UnaryOp(self, node):
        self.generic_visit(node)
        if isinstance(node.op, ast.Not):
            # Of what stands behind it only the truth counts.
            node.operand = truth(node.operand)
            constant = isinstance(node.operand, ast.Constant)
            return ast.Constant(not node.operand.value) if constant else node
        operand = node.operand
        if not is_number(operand):
            return node
        value = operand.value
        if isinstance(node.op, ast.Invert) and type(value) is not int:
            return node
        work = {ast.USub: lambda: -value, ast.UAdd: lambda: +value, ast.Invert: lambda: ~value}
        return ast.Constant(work[type(node.op)]())

    def visit_BinOp(self, node):
        """Only what Chaos writes for one more and one less."""
        self.generic_visit(node)
        if is_number(node.left) and is_number(node.right):
            if isinstance(node.op, ast.Add):
                return ast.Constant(node.left.value + node.right.value)
            if isinstance(node.op, ast.Sub):
                return ast.Constant(node.left.value - node.right.value)
        return node

    def visit_BoolOp(self, node):
        self.generic_visit(node)
        # Only the last one: `(a or b) or c` can ask `a` twice whether it is true.
        last = node.values[-1]
        if isinstance(last, ast.BoolOp) and type(last.op) is type(node.op):
            node.values[-1:] = last.values
        return node

    def visit_If(self, node):
        self.generic_visit(node)
        node.test = truth(node.test)
        return node

    visit_While = visit_IfExp = visit_Assert = visit_If

    def visit_comprehension(self, node):
        self.generic_visit(node)
        node.ifs = [truth(test) for test in node.ifs]
        return node

    def visit_match_case(self, node):
        self.generic_visit(node)
        node.guard = node.guard and truth(node.guard)
        return node

    def visit_Expr(self, node):
        """A constant by itself is thrown away."""
        self.generic_visit(node)
        return ast.Pass() if isinstance(node.value, ast.Constant) else node

    def visit_ExceptHandler(self, node):
        self.generic_visit(node)
        if isinstance(node.type, ast.Tuple):
            kept = [each for each in node.type.elts if not never_raised(each)]
            names = [self.builtin(each) for each in kept]
            kept = [
                each
                for at, each in enumerate(kept)
                if not any(covers(name, names[at]) for name in names[:at] + names[at + 1 :])
            ]
            node.type.elts = kept
            if not kept:
                node.type = ast.Name(COSMIC_NEVER_RAISED, ast.Load())
            elif len(kept) == 1 and not isinstance(kept[0], ast.Starred):
                node.type = kept[0]
        elif node.type is not None and never_raised(node.type):
            node.type = ast.Name(COSMIC_NEVER_RAISED, ast.Load())
        return node

    def builtin(self, node):
        """The name of a built-in, or None when it can be something else."""
        if isinstance(node, ast.Attribute):
            return node.attr if last_name(node.value) == "builtins" else None
        name = last_name(node)
        return None if self.bound is None or name in self.bound else name

    def visit_FunctionDef(self, node):
        self.generic_visit(node)
        node.decorator_list = [each for each in node.decorator_list if not does_nothing(each)]
        return node

    visit_AsyncFunctionDef = visit_ClassDef = visit_FunctionDef


def never_raised(node):
    return last_name(node) in (COSMIC_NEVER_RAISED, CHAOS_NEVER_RAISED)


def covers(broad, narrow):
    """Whether `except broad` surely catches every `narrow`, by their names."""
    if broad == "BaseException":
        return narrow != "BaseException"
    known = getattr(builtins, narrow or "", None)
    if broad != "Exception" or narrow == "Exception" or not isinstance(known, type):
        return False
    return issubclass(known, Exception)


def does_nothing(decorator):
    """`lambda f: f`, which Chaos writes for a decorator that is left out."""
    return (
        isinstance(decorator, ast.Lambda)
        and isinstance(decorator.body, ast.Name)
        and [arg.arg for arg in decorator.args.args] == [decorator.body.id]
    )


def truth(test):
    """`test`, of which only the truth counts, in its shortest form."""
    if isinstance(test, ast.Constant):
        return ast.Constant(bool(test.value))
    if isinstance(test, ast.UnaryOp) and isinstance(test.op, ast.Not):
        inner = truth(test.operand)
        if isinstance(inner, ast.Constant):
            return ast.Constant(not inner.value)
        if isinstance(inner, ast.UnaryOp) and isinstance(inner.op, ast.Not):
            return inner.operand
        if isinstance(inner, ast.Compare) and len(inner.ops) == 1:
            opposite = OPPOSITE.get(type(inner.ops[0]))
            if opposite:
                return ast.Compare(inner.left, [opposite()], inner.comparators)
        return ast.UnaryOp(ast.Not(), inner)
    if isinstance(test, ast.BoolOp):
        # True does nothing in an `and`, and False decides it.
        nothing = isinstance(test.op, ast.And)
        values = []
        for value in map(truth, test.values):
            if is_constant(value, nothing):
                continue
            if is_constant(value, not nothing):
                if not values:
                    return value
                values.append(value)
                break
            values.append(value)
        if not values:
            return ast.Constant(nothing)
        return values[0] if len(values) == 1 else ast.BoolOp(test.op, values)
    return test


def simplified(source):
    """The tree of `source` as text, or None when Python cannot compile it."""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        try:
            compile(source, "<changed>", "exec")
            tree = ast.parse(source)
        except (SyntaxError, ValueError):
            return None
        return ast.dump(Simplifier(bound_names(tree)).visit(tree))


# --- The exceptions that docs/languages/python.md names ----------------------------------------------


class Places(ast.NodeVisitor):
    """The places of a file where Chaos leaves some changes out, as byte offsets."""

    def __init__(self, source):
        self.starts = [0]
        for line in source.encode().splitlines(keepends=True):
            self.starts.append(self.starts[-1] + len(line))
        self.types = []
        self.signatures = []
        self.not_signature = []
        tree = ast.parse(source)
        self.bound = bound_names(tree)
        self.visit(tree)

    def span(self, node):
        return (
            self.starts[node.lineno - 1] + node.col_offset,
            self.starts[node.end_lineno - 1] + node.end_col_offset,
        )

    def add_type(self, node):
        if node is not None:
            self.types.append(self.span(node))

    def function(self, node, start, end):
        self.signatures.append((start, end))
        arguments = node.args
        for value in arguments.defaults + [each for each in arguments.kw_defaults if each]:
            self.not_signature.append(self.span(value))

    def add_type_parameters(self, node):
        # Python before 3.12 has none.
        for parameter in getattr(node, "type_params", []):
            self.add_type(parameter)

    def visit_ClassDef(self, node):
        self.add_type_parameters(node)
        self.generic_visit(node)

    def visit_FunctionDef(self, node):
        self.add_type_parameters(node)
        self.add_type(node.returns)
        self.function(node, self.span(node)[0], self.span(node.body[0])[0])
        self.generic_visit(node)

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_Lambda(self, node):
        self.function(node, self.span(node)[0], self.span(node.body)[0])
        self.generic_visit(node)

    def visit_arg(self, node):
        self.add_type(node.annotation)

    def visit_AnnAssign(self, node):
        self.add_type(node.annotation)
        if last_name(node.annotation) == "TypeAlias":
            self.add_type(node.value)
        self.generic_visit(node)

    def visit_TypeAlias(self, node):
        self.add_type(node)

    def visit_Subscript(self, node):
        if isinstance(node.value, ast.Attribute):
            literal = node.value.attr == "Literal"
        else:
            literal = last_name(node.value) == "Literal" and self.unbound("Literal")
        if literal:
            self.add_type(node)
        self.generic_visit(node)

    def visit_If(self, node):
        if last_name(node.test) == "TYPE_CHECKING":
            start = self.span(node.body[0])[0]
            for decorator in getattr(node.body[0], "decorator_list", []):
                # These stand in front of what they belong to, and the `@` in front of them.
                start = min(start, self.starts[decorator.lineno - 1])
            self.types.append((start, self.span(node.body[-1])[1]))
        self.generic_visit(node)

    def visit_BinOp(self, node):
        if self.is_union(node):
            # Its operands are types by themselves, or code such as any other.
            self.types.append((self.span(node.left)[1], self.span(node.right)[0]))
        self.generic_visit(node)

    def unbound(self, name):
        return self.bound is not None and name not in self.bound

    def is_union(self, node):
        """As `is_union_of_types` in src/python/find.rs."""
        if not isinstance(node, ast.BinOp) or not isinstance(node.op, ast.BitOr):
            return False
        return self.is_type(node.left) and self.is_type(node.right)

    def is_type(self, node):
        if isinstance(node, ast.Subscript):
            return self.is_type(node.value)
        if isinstance(node, ast.Name):
            return node.id in TYPES and self.unbound(node.id)
        return is_constant(node, None) or self.is_union(node)

    def reason(self, at):
        """Why Chaos does not make this change at byte `at`, when that page names it."""

        def inside(spans):
            return any(start <= at < end for start, end in spans)

        if inside(self.types):
            return "a type"
        if inside(self.signatures) and not inside(self.not_signature):
            return "the signature of a function"
        return None


# --- The changes -----------------------------------------------------------------------


def cosmic_changes(source):
    """Yields the operator, where it starts as (line, column), and the changed source, for
    every change of cosmic-ray."""
    from cosmic_ray.ast import get_ast
    from cosmic_ray.mutating import MutationVisitor
    from cosmic_ray.plugins import get_operator, operator_names

    class Located(MutationVisitor):
        start = None

        def visit(self, node):
            positions = list(self.operator.mutation_positions(node))
            at = self._occurrence - self._count
            if 0 <= at < len(positions):
                self.start = positions[at][0]
            return super().visit(node)

    for name in operator_names():
        if "Variable" in name:
            continue
        operator = get_operator(name)()
        occurrence = 0
        while True:
            visitor = Located(occurrence, operator)
            changed = visitor.walk(get_ast(source))
            if not visitor.mutation_applied:
                break
            yield name.split("/")[-1], visitor.start, changed.get_code()
            occurrence += 1


def byte_offset(source, start):
    line, column = start
    lines = source.split("\n")
    return len("\n".join(lines[: line - 1] + [lines[line - 1][:column]]).encode())


# What Chaos writes for these is no expression or statement of its own.
NOT_WRITTEN = ("block",)


def chaos_source(source, mutant):
    """The file as this mutant makes it, or None for one that cosmic-ray has nothing like."""
    if mutant["mutator"] in NOT_WRITTEN or mutant["replacement"] == "never matches":
        return None
    data = source.encode()
    new = mutant["written"]
    if mutant["mutator"] not in ("branch", "assignment"):
        new = f"({new})"
    return (data[: mutant["start"]] + new.encode() + data[mutant["end"] :]).decode()


def names(text):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        return {each.id for each in ast.walk(ast.parse(text)) if isinstance(each, ast.Name)}


def known_names(source):
    return names(source) | set(dir(builtins)) | {RUNTIME, "f", "inf", COSMIC_NEVER_RAISED}


def broken(source, listing):
    """The changes of Chaos that do not work in the file, as `compare` gives them. Where
    nothing is written between two words they can also become one, a name the file lacks."""
    known = known_names(source)
    for each in listing["mutants"] + listing["left_out"] + listing["covered"]:
        text = chaos_source(source, each)
        if each.get("reason") == NOT_VALID or text and simplified(text) is None:
            fault = "does not compile"
        elif text and not names(text) <= known:
            fault = "uses a name that the file does not have"
        else:
            continue
        operator = f"{each['mutator']} of Chaos {fault}"
        yield each["line"], operator, f"{each['original']} -> {each['written']}"


def chaos_list(chaos, file):
    folder, name = os.path.split(os.path.abspath(file))
    command = [chaos, "audit", name, "--list", "--json"]
    done = subprocess.run(command, cwd=folder, capture_output=True, text=True)
    if done.returncode != 0:
        sys.exit(f"{file}: {done.stderr.strip()}")
    return json.loads(done.stdout)


# Which kinds of Chaos make the changes of an operator of cosmic-ray.
KINDS = {
    # The first that fits counts. `{**a}` has no power in it, but cosmic-ray sees one.
    "ReplaceBinaryOperator_Pow_": {"arithmetic", "collection"},
    "ReplaceBinaryOperator": {"arithmetic"},
    "ReplaceUnaryOperator": {"sign", "logic"},
    "ReplaceComparisonOperator": {"boundary", "equality"},
    "ReplaceTrueWithFalse": {"boolean", "condition"},
    "ReplaceFalseWithTrue": {"boolean", "condition"},
    "ReplaceAndWithOr": {"logic"},
    "ReplaceOrWithAnd": {"logic"},
    "AddNot": {"condition", "logic"},
    "ReplaceBreakWithContinue": {"branch"},
    "ReplaceContinueWithBreak": {"branch"},
    "ExceptionReplacer": {"exception"},
    "NumberReplacer": {"number"},
    "RemoveDecorator": {"decorator"},
    "ZeroIterationForLoop": {"loop"},
}


def kinds_of(operator):
    found = [kinds for name, kinds in KINDS.items() if operator.startswith(name)]
    return found[0] if found else set()


def compare(source, listing, changes):
    """The changes that Chaos lacks, as (line, operator, changed line), and how many of the
    others there were of each sort."""
    places = Places(source)
    unchanged = simplified(source)
    known = known_names(source)
    made = {simplified(text) for m in listing["mutants"] if (text := chaos_source(source, m))}
    covered = {simplified(chaos_source(source, c)) for c in listing["covered"] if has_cover(listing, c)}
    counts = collections.Counter()
    gaps = list(broken(source, listing))
    for operator, start, changed in changes:
        tree = simplified(changed)
        line = start[0]
        at = byte_offset(source, start)
        if tree is None:
            counts["does not compile"] += 1
        elif tree == unchanged:
            counts["changes nothing"] += 1
        elif tree in made:
            counts["made by Chaos"] += 1
        elif tree in covered:
            counts["covered by another change on the same line"] += 1
        elif not names(changed) <= known:
            # cosmic-ray types `is not` over the operator of `a==b`, which gives `a is notb`.
            counts["two words that cosmic-ray ran together"] += 1
        elif reason := places.reason(at):
            counts[f"exception: {reason}"] += 1
        elif reason := not_made(source, listing, operator, at):
            counts[f"reported as skipped: {reason}"] += 1
        else:
            # A line fewer when a decorator is gone.
            text = "".join(changed.splitlines()[line - 1 : line])
            gaps.append((line, operator, text.strip()))
    return gaps, counts


def has_cover(listing, change):
    """Whether what covers this change is made, on the same line."""
    cover = change["covered_by"]
    return cover["line"] == change["line"] and any(cover.items() <= m.items() for m in listing["mutants"])


def not_made(source, listing, operator, at):
    """Why Chaos says itself that it could not make a change of this kind here."""
    # cosmic-ray counts the brackets around an expression as part of it.
    at += len(re.match(rb"(#[^\n]*\n|[\s(])*", source.encode()[at:]).group())
    kinds = kinds_of(operator)
    for each in listing["left_out"] + listing["skipped"]:
        if each["mutator"] in kinds and each["start"] <= at < each["end"]:
            return each["reason"]
    return None


MARK = b"\xef\xbb\xbf"


def read(data):
    """The text of a file as cosmic-ray works on it: no mark, and one kind of line ending."""
    return re.sub("\r\n?", "\n", data.removeprefix(MARK).decode())


def in_source(data, listing):
    """The same list with the places, which count in the file as it is, moved to where they
    are in `read(data)`."""

    def moved(at):
        before = data[:at]
        return at - before.count(b"\r\n") - (len(MARK) if before.startswith(MARK) else 0)

    def place(each):
        cover = {"covered_by": place(each["covered_by"])} if "covered_by" in each else {}
        return {**each, "start": moved(each["start"]), "end": moved(each["end"]), **cover}

    return {
        kind: [place(each) for each in some]
        for kind, some in listing.items()
        if isinstance(some, list)
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--chaos", default="chaos", help="the chaos program")
    parser.add_argument("files", nargs="+")
    options = parser.parse_args()
    chaos = os.path.abspath(options.chaos) if "/" in options.chaos else options.chaos
    total = 0
    for file in options.files:
        with open(file, "rb") as opened:
            data = opened.read()
        source = read(data)
        listing = in_source(data, chaos_list(chaos, file))
        gaps, counts = compare(source, listing, cosmic_changes(source))
        for line, operator, text in gaps:
            print(f"{file}:{line}: {operator}: {text}")
        total += len(gaps)
        known = ", ".join(f"{count} {name}" for name, count in counts.most_common())
        print(f"{file}: {len(gaps)} missing, {known or 'nothing to change'}", file=sys.stderr)
    return 1 if total else 0


if __name__ == "__main__":
    sys.exit(main())
