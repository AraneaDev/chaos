"""Odd code, to see that every change in it is told right."""
import re

LIMIT = 65
NAMES = ["a", "b"]
KINDS = {"a": 1}


@cached
def age(total: int, items: list[int], n=3) -> int | None:
    def inner(x):
        return x + 1

    if not total or total > LIMIT and items:
        return None
    if 0 < total < 10:
        return -total
    if len(items) >= n + 1 == total:
        return inner(total)
    while True:
        total -= 1
        if total < 5:
            break
        else:
            continue
    for item in items:
        if item is None:
            continue
        log(item.name, total)
    return total * 2 if items else 0


class Cart:
    size = 3

    def total(self):
        self.count += 1
        self.names: list[str] = []
        try:
            value = self.load()["x"] / 100
        except (KeyError, ValueError) as error:
            raise CartError("none") from error
        finally:
            self.close()
        assert value > 0, "text"
        return value

    async def rows(self, a, b):
        async for row in a:
            yield row
        ok = a == b, a != b, a is b, a is not b, a in b, a not in b
        both = a and b or not (a and b)
        sums = a + b, a - b, a * b, a / b, a // b, a % b, a**b, a & b, a | b, a ^ b, a << b, a >> b
        signs = -a, +a, ~a, -1
        some = any(x > 1 for x in a if x), all(a), min(a), max(b), sorted(a), {**a, "k": 1}, {1, 2}, (1, 2)
        text = f"{a!r} and {b}", "", b"x", re.compile(r"^a+$"), "x" * 2
        a += b
        a //= 2
        last = a[1:], a[:-1], a[0], True, False, 1.5, None
        return ok, both, sums, signs, some, text, last

    def kind(self, shape):
        match shape:
            case 1 | 2:
                return "few"
            case [x, *rest] if x > 3:
                return rest
            case {"a": y}:
                return y
            case _:
                return ""

    def __init__(self, a):
        self.a = a or 1

    @cached
    def once(self, a):
        if a > 1: log(a)
        def wrap(x):
            self.push(x > 1)
        return a > 1 and wrap

    def flags(self):
        return self.a > 3 and self.very_long_name_of_a_thing == self.another_long_name

    def nothing(self):
        return

    @property
    def name(self) -> str:
        return lambda x: x > 1

    def keeps(self):
        while self.size > 0 and not self.done():
            self.size -= 1
        self.push(self.size).then(3)
        del self.cache
        return [x for x in self.items if x.ok]
