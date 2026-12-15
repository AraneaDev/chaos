import pytest

from cart import Cart


class TestCart:
    def test_subtotal(self, filled):
        assert filled.subtotal() == 45

    def test_total_pays_shipping_below_the_limit(self, filled):
        assert filled.total() == 50

    def test_total_is_free_above_the_limit(self, cart):
        cart.add("lamp", 80)
        assert cart.total() == 80

    def test_discount_comes_off_the_subtotal(self):
        cart = Cart(discount=10)
        cart.add("lamp", 80)
        assert cart.total() == 70

    def test_rejects_zero_quantity(self, cart):
        with pytest.raises(ValueError):
            cart.add("pen", 1, 0)
