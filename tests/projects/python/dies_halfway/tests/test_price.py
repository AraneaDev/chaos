import os
from price import leave, total, large


def test_leave():
    os.mkdir("busy")
    leave(5)
    large(500)
    os.rmdir("busy")


def test_total():
    assert total(1, 2) == 3
