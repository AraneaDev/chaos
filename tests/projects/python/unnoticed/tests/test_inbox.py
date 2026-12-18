from inbox import Letter, folder, label, subject


def test_folder():
    assert folder(["bill"], True, True) == "front"
    assert folder(["bill"], False, True) == "front"
    assert folder([], True, True) == "back"


def test_subject():
    assert subject(" hello ") == "hello"


def test_sender():
    assert Letter.sender("ann") == "ANN"


def test_label():
    assert label(3) == "number"
