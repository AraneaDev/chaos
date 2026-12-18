import functools

MAX_ITEMS = 3
SIZES = (1, 2, 5)


def counted(f):
    @functools.wraps(f)
    def wrapper(*args):
        wrapper.calls += 1
        return f(*args)

    wrapper.calls = 0
    return wrapper


@counted
def total(prices):
    result = 0
    for price in prices:
        result += price
    return result


def parse(text):
    try:
        return int(text)
    except ValueError:
        return None


def parse_all(texts):
    try:
        return [int(t) for t in texts]
    except (ValueError, TypeError):
        return []


def refund(amount):
    return -amount


def last(items):
    return items[-1]


def first_two(items):
    return items[:2]
