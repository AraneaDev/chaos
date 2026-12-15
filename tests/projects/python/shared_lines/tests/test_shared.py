from shared import bump, show, total


def test_bump():
    assert bump(1) == 2


def test_total():
    assert total([1, 2]) == 3


def test_show():
    assert show(1) == "count + 1=2"
