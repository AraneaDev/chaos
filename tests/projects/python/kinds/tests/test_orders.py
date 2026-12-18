from orders import MAX_ITEMS, first_two, last, parse, parse_all, refund, total


def test_total():
    assert total([1, 2]) == 3
    assert total.calls >= 1


def test_parse():
    assert parse("4") == 4
    assert parse("x") is None


def test_parse_all():
    assert parse_all(["1", "2"]) == [1, 2]
    assert parse_all(["1", "x"]) == []


def test_refund():
    assert refund(5) == -5


def test_last():
    assert last([1, 2, 3]) == 3


def test_first_two():
    assert first_two([1, 2, 3]) == [1, 2]


def test_limit():
    assert MAX_ITEMS > 0
