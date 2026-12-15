import pytest

from cart import Cart


@pytest.fixture
def cart():
    return Cart()


@pytest.fixture
def filled(cart):
    cart.add("pen", 10, 2)
    cart.add("book", 25)
    return cart
