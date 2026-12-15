def total_positive(values):
    total = 0
    for value in values:
        if value < 0:
            continue
        total += value
    return total


def all_ready(flags):
    return all(flags)


def smallest(values):
    return min(values)
