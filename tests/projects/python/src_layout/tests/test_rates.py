from shop.rates import delivery_seconds, describe, shipping, tax


def test_tax():
    assert tax(200) == 42


def test_shipping_is_free_from_the_limit_up():
    assert shipping("nl", 150) == 0


def test_shipping_by_country():
    assert shipping("nl", 10) == 5
    assert shipping("de", 10) == 7
    assert shipping("fr", 10) == 15


def test_delivery_seconds():
    assert delivery_seconds(2) == 172800


def test_describe():
    assert describe("nl") == "NL: 5"
