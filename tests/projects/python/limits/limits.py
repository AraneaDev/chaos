def is_full(current, limit):
    return current >= limit


def has_left(remaining):
    return remaining > 0


def seats_left(seats, taken):
    return max(0, seats - taken)


def is_sold_out(left):
    return left == 0


def is_open(balance):
    return balance != 0
