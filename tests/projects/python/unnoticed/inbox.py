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
