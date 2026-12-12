from store import add, alone, double

state = {}


def test_first():
    state["value"] = 2
    assert double(2) == 4


def test_second():
    assert add(state["value"], 1) == 3


def test_third():
    assert alone(3) == 2
