from price import total


def test_fine():
    assert total(1, 2) == 3


def test_wrong():
    assert total(1, 2) == 4


def test_also_wrong():
    assert total(2, 2) == 5
