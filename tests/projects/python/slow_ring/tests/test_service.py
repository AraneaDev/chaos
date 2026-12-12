import time

from service import run


def test_run():
    time.sleep(60)
    assert run(3) == 9
