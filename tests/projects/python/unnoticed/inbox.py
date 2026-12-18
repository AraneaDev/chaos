import functools


def folder(parts, urgent, paid):
    match parts:
        case [_, *_] if urgent or paid:
            return "front"
    return "back"


def traced(f):
    @functools.wraps(f)
    def inner(text):
        return f(text)

    return inner


@traced
def subject(text):
    return text.strip()


class Letter:
    @staticmethod
    def sender(text):
        return text.upper()


@functools.singledispatch
def label(value):
    return "thing"


@label.register
def _(value: int):
    return "number"


async def collected(source):
    found = []
    try:
        async for letter in source:
            found.append(letter)
    except Exception:
        found.append("failed")
    return found


def settings(given):
    try:
        return {**given}
    except TypeError:
        return given


def unsigned(name):
    try:
        return name is None
    except TypeError:
        return False


def line(value):
    try:
        return "%s" % value
    except TypeError:
        return str(value)
