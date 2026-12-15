class Cart:
    """A shopping cart."""

    FREE_SHIPPING = 50

    def __init__(self, discount=0):
        self.items = []
        self.discount = discount

    def add(self, name, price, quantity=1):
        if quantity < 1:
            raise ValueError("quantity")
        self.items.append((name, price, quantity))

    def subtotal(self):
        total = 0
        for _, price, quantity in self.items:
            total += price * quantity
        return total

    def total(self):
        amount = self.subtotal() - self.discount
        if amount > self.FREE_SHIPPING:
            return amount
        return amount + 5

    @property
    def empty(self):
        return not self.items

    def names(self):
        return [name for name, _, _ in self.items if name]
