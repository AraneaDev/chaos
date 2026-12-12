import ledger
import pytest


def test_balance():
    assert ledger.balance([1, 2, 3]) == 6
    assert ledger.balance([]) == 0


@pytest.mark.parametrize(("amount", "expected"), [(40, 2), (200, 0)])
def test_fee(amount, expected):
    assert ledger.fee(amount) == expected


def test_express():
    assert ledger.fee(60, express=True) == 0


def test_kind():
    assert ledger.kind({"to": 1, "from": 2}) == "transfer"
    assert ledger.kind({"amount": -1}) == "expense"
    ledger.kind({"amount": 1})


def test_known():
    assert ledger.known("cash")
    assert not ledger.known(None)
