from query import Page, Version
from report import is_missing, title, without_date


def test_without_date():
    rows = [{"left_on": None}]
    assert without_date(rows) == rows


def test_is_missing():
    assert is_missing(Version(1)) is False


def test_title():
    assert title(Page("home")) == "<home>"
