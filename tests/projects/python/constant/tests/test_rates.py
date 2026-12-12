import rates


def test_tax():
    assert rates.tax(50) == 10


def test_spare():
    assert rates.SPARE
