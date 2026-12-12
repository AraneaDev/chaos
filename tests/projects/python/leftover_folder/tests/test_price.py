import os
from price import total, large


def test_report():
    os.mkdir("out")
    assert total(1, 2) == 3
    assert large(500)
    os.rmdir("out")
