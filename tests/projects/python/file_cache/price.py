import os


def total(a, b):
    if not os.path.exists("cache.txt"):
        with open("cache.txt", "w") as f:
            f.write(str(add(a, b)))
    with open("cache.txt") as f:
        return int(f.read())


def add(a, b):
    return a + b
