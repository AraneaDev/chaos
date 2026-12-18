def allowed(member, open_now, invited):
    return member and open_now or invited


def first_free(seats):
    free = None
    for number, taken in seats:
        if not taken:
            free = number
            break
    return free


def paid(amount):
    assert amount > 0, "an amount is needed"
    return amount


def copied(options):
    return {**options}


def read(source):
    try:
        return source()
    except Exception:
        return None


def mirrored(bits):
    return ~bits


if __name__ == "__main__":
    print(paid(3))
