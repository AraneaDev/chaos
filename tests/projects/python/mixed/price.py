import asyncio
import functools
import sys

LIMIT = 3 * 4
NAMES = {"a": 1, "b": 2}


def times(n):
    def wrap(f):
        @functools.wraps(f)
        def inner(*args):
            return f(*args) * n
        return inner
    return wrap


@times(2 + 1)
def triple(a):
    return a + 0


@functools.lru_cache
def lookup(name):
    return NAMES.get(name, 0) + 1


class Box:
    size = 5 - 1

    def __init__(self, n=LIMIT):
        self.n = n

    def fits(self, k):
        return k <= self.n and k > 0


async def wait_for(n):
    total = 0
    for i in range(n):
        await asyncio.gather()
        total += i
    return total


def save(path, value):
    with open(path, "w") as f:
        f.write(str(value * 2))


def main(argv):
    if len(argv) > 1:
        print(triple(int(argv[1])))
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
