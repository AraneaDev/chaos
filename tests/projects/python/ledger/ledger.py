"""Entries with an amount, and what can be asked about them."""

LIMIT = 10 * 10
NAMES = ["cash", "bank"]


def balance(entries):
    total = 0
    for amount in entries:
        total += amount
    return total


def fee(amount, express=False):
    if amount >= LIMIT or express:
        return 0
    return amount * 5 // 100


def kind(entry):
    match entry:
        case {"to": _, "from": _}:
            return "transfer"
        case {"amount": amount} if amount < 0:
            return "expense"
        case _:
            return "income"


def known(name):
    return name is not None and name in NAMES


def forgotten(amount):
    return not amount
