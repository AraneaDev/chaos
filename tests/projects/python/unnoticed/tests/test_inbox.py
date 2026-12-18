import asyncio

from inbox import Letter, collected, folder, label, settings, subject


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


def test_collected():
    async def broken():
        raise ConnectionError
        yield

    assert asyncio.run(collected(broken())) == ["failed"]


def test_settings():
    assert settings({"lamp": 1}) == {"lamp": 1}
