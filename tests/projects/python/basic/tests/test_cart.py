from shop.cart import Cart


def filled():
    cart = Cart()
    cart.add("pen", 2)
    cart.add("book", 10)
    return cart


def test_new_cart_is_empty():
    assert Cart().items == []


def test_add():
    cart = Cart()
    cart.add("pen", 2)
    assert cart.items == [("pen", 2)]


def test_total():
    assert filled().total() == 12


def test_tax():
    assert filled().tax() == 2.4


def test_is_large():
    cart = filled()
    assert not cart.is_large()
    cart.add("lamp", 30)
    assert cart.is_large()
