# Python

Chaos runs the tests of a Python project with pytest. The versions it supports are on [Install Chaos](../get-started/installation.md#supported-versions).

## The interpreter

Chaos uses a `.venv` or `venv` in the project if there is one, else the active `VIRTUAL_ENV`, else `python3` from your path. The `python` key only works when `allow_project_commands = true` is set in your own settings file.

## What is changed

`boundary` and `equality` put each of the other seven in the place of one of `<`, `<=`, `>`, `>=`, `==`, `!=`, `is` and `is not`, in a chained comparison one operator at a time. `boundary` does so for `<`, `<=`, `>` and `>=`, `equality` for the rest. These survive when no test uses the one value that tells them apart:

| Original | Becomes | Needs a test where |
|---|---|---|
| `a < b`, `a >= b` | `a <= b`, `a > b` | `a` is exactly `b` |
| `a < b`, `a >= b` | `a != b`, `a == b` | `a` is above `b` |
| `a <= b`, `a > b` | `a < b`, `a >= b` | `a` is exactly `b` |
| `a <= b`, `a > b` | `a == b`, `a != b` | `a` is below `b` |
| `a == b`, `a != b` | `a >= b`, `a < b` | `a` is above `b` |
| `a == b`, `a != b` | `a <= b`, `a > b` | `a` is below `b` |
| `a == b`, `a != b` | `a is b`, `a is not b` | `a` equals `b` and is another object |

In front of `None` there are three: `x is None` and `x == None` both become `x is not None`, `x != None` and `x < None`. `None` has no order, so `<` raises a `TypeError` that the code around may catch, unless the class of `x` has a `<` of its own. `x is None` does not become `x == None`, which is the same for nearly every `x`. Nothing becomes `is` in front of a number, where the answer is up to Python. Behind `None`, as in `None is x`, and in front of a `None` or a number in brackets, as in `x is (None)`, all seven are made. The last row can also survive in front of a short text, for the same reason: Python often keeps equal texts as one object, and then no test can tell. `equality` also turns `in` and `not in` into each other.

`condition` makes a test always true, always false, and turns it around with a `not` in front. The `not` goes where it would be typed, so `a and b` becomes `not a and b`. It is left out where another change does exactly the same: `equality` already turns `is` and `in` around, and `logic` takes a `not` away. In front of `a == b` it is made, because a class can have a `!=` that is not the opposite of its `==`. The test of a `while` is never made always true. A guard in a `match` only gets the `not`, also in front of a constant, because `branch` already makes its `case` never match.

`number` adds one to a number and takes one off it, two separate changes, so `0` becomes `1` and `-1`, wherever it is code that runs. Numbers in type annotations, in a `Literal[...]` and in the value of a `TypeAlias` are types and are left alone; numbers in a `match` pattern cannot be switched there and are listed as skipped. A number that is a statement by itself is left alone too. Where a number only counts as true or false, only a change that turns it is made: a `0` becomes `1`, a `1` becomes `0`, and any other number, such as the one in `not 4`, is left alone. When the other number would make the whole test of an `if` always true or always false, as in `if 1` or `if not 0`, it is left alone too, because `condition` already does that, unless `condition` is switched off. The test of a `while` is only made false by `condition`, so there a number that would make it always true is changed. A float so large that one more or one less is rounded away, such as `1e20`, is left alone as well. A number below 1 in front of `**` gets a third change: `0.5 ** n` also becomes `-0.5 ** n`, which is the power below zero.

`loop` makes a `for` loop run zero times, as if it went over `[]`. An `async for` cannot go over `[]`, so it gets two changes: `no items`, with which it runs zero times, and `[]` itself, which raises a `TypeError` that the code around may catch. Comprehensions and loops over an empty `[]` or `()` are left alone, except an `async for` over `()`, which gets `[]` because its `TypeError` names the other type.

`decorator` leaves out one decorator at a time, every one of them. Much can seem to depend on a decorator that no test notices: without `@staticmethod` a call on the class still works, without `@property` `if cart.empty` is always true, and `@functools.wraps` only keeps a name. `@override`, `@final` and `@overload` do nothing when the code runs, so those always survive where a test reaches them. Switch `decorator` off if that bothers you. Where the file no longer loads without a decorator, such as a `@property` that has a `.setter`, the change counts as caught.

`exception` makes an `except` stop catching its type: `except ValueError:` then catches only a private class of Chaos that nothing raises, so the handler never runs. In a tuple, one type at a time is taken out, and all of them when the tuple has brackets of its own around it, as in `except ((A, B))`. A bare `except:` is left alone, and so is a type in a tuple that another one there surely covers: anything next to `BaseException`, and a built-in type such as `ValueError` next to `Exception`. A name that the file binds itself, or that comes from another module, is not taken for a built-in.

`arithmetic` puts each of the other eleven in the place of one of `+`, `-`, `*`, `/`, `//`, `%`, `**`, `>>`, `<<`, `|`, `&` and `^`, as if it were typed over it. An operator that binds looser or tighter can then take other operands, as in `a + b * c` to `a + b - c`; one of the eleven is also made with the operands the original had, as in `a / b ** c` to `a / (b * c)`. After a text, `%` fills in values, and most of the eleven then raise a `TypeError` that the code around may catch. A `|` between built-in types and `None`, such as `int | None`, makes a type and is left alone. With any other name, as in `Text | None`, Chaos cannot tell and changes the `|`. `+=` and the like belong to `assignment`. A power can ask for more memory or time than there is, and is then stopped as any other mutant is.

`sign` turns each of `-x`, `+x` and `~x` into the other two, into `not x` and into `x`. Before a number it leaves out what `number` already does, such as `~5`, which is `-(5 + 1)`, and what changes nothing, such as `+5` to `5`. In front of other operators `not` also takes all that follows, as it does when it is typed there: `-a * b` becomes `(not a) * b` and `not a * b`. Behind `is` it gives another operator: `a is -b` becomes `a is not b`.

`collection` empties a list, a dict or a set. A dict made of one other dict, `{**a}`, also becomes `{*a}`, the set of its keys, and `{+a}` and `{-a}`, which raise a `TypeError` that the code around may catch.

`logic` also swaps `any` and `all`, and `min` and `max`, when they are the built-ins and not a name the file defines itself. In a chain of three or more it changes each `and` or `or` by itself and all of them at once. It does so as if typed, so `a and b or c` becomes `a or b or c`. `branch` also turns `continue` and `break` into each other, except in a `finally` block.

## What is left out

Left out altogether:

- Annotations, `Literal[...]`, the value of a `TypeAlias` and what stands under `if TYPE_CHECKING:` are types, not code that runs. So are the `*` and `/` in a signature and a `|` between built-in types. The `if TYPE_CHECKING:` itself gets a `not`, because then other code runs.
- A `print`, a `warnings.warn` and a call on a logger are never left out by `call`, and their texts are never changed. What they work out is changed like any other code. The same holds for the names in `__all__`.
- Places that cannot hold a switch: `match` patterns, `{x=}` fields of f-strings, template strings, `break` and `continue` in a `finally` block, and code nested too deeply for Python. The report counts them as skipped. All changes share one copy of the file, so before any test runs Chaos has your Python compile that copy, and a change it does not take is skipped as well. That is a fault of Chaos, so the report names it: `its change is not valid Python here`.

## Compared with cosmic-ray

Every change that cosmic-ray 8.9 makes by default, Chaos makes too, except:

- the places that are [left out](#what-is-left-out);
- changes that no program can notice, such as 5 to 6 in `if 5`, also for a class that gives operators a meaning of its own;
- changes in a test that [another change on the same line covers](../concepts/covered-changes.md).

VariableReplacer and VariableInserter are no part of that: they only run for a name that you configure. `bench/cosmic_ray_gaps.py` checks all this for any file and prints what is missing. A covered change only counts as such when the change that covers it is really made on that line.

## Limits for Python

- An editable install plus a test that starts Python with an empty environment loads the original file, and Chaos does not notice.
- Source files that pytest collects through `--doctest-modules` are not used as tests.
- A process in its own session with an emptied environment escapes if its test kills pytest itself.

The limits for every language are on [Limits](../reference/limits.md).
