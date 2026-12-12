import os


def leave(a):
    if a > 5:
        os._exit(1)
    return a


def total(a, b):
    return a + b


def large(a):
    return a > 100
