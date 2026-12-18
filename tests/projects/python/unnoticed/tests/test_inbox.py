import asyncio

from inbox import Letter, collected, folder, label, line, settings, subject, unsigned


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


def test_unsigned():
    assert unsigned("ann") is False


def test_line():
    assert line("ann") == "ann"
    assert line(3) == "3"
