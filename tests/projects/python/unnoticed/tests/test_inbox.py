from inbox import folder


def test_folder():
    assert folder(["bill"], True, True) == "front"
    assert folder(["bill"], False, True) == "front"
    assert folder([], True, True) == "back"
