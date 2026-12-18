def is_full(current, limit):
    return current >= limit


def has_left(remaining):
    return remaining > 0


def seats_left(seats, taken):
    return max(0, seats - taken)
