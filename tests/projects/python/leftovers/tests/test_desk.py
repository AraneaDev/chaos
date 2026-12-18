from desk import allowed, copied, first_free, mirrored, paid, read


def test_allowed():
    assert allowed(True, True, False) is True
    assert allowed(False, False, False) is False


def test_first_free():
    assert first_free([(1, True), (2, False)]) == 2


def test_paid():
    assert paid(5) == 5


def test_copied():
    assert "lamp" in copied({"lamp": 1})


def test_read():
    assert read(lambda: 4) == 4


def test_mirrored():
    assert mirrored(3) == -4
