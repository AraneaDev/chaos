from limits import has_left, is_full


def test_full_at_the_limit():
    assert is_full(2, 3) is False
    assert is_full(3, 3) is True


def test_has_left():
    assert has_left(0) is False
    assert has_left(1) is True
