from price import is_large, total


def test_total():
    assert total(1, 2) == 3


def test_is_large():
    assert is_large(500)
