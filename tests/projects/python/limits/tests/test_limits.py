from limits import has_left, is_full, is_open, is_sold_out, seats_left


def test_full_at_the_limit():
    assert is_full(2, 3) is False
    assert is_full(3, 3) is True


def test_has_left():
    assert has_left(0) is False
    assert has_left(1) is True


def test_seats_left():
    assert seats_left(5, 2) == 3
    assert seats_left(5, 5) == 0


def test_is_sold_out():
    assert is_sold_out(0) is True
    assert is_sold_out(3) is False


def test_is_open():
    assert is_open(0) is False
    assert is_open(5) is True
