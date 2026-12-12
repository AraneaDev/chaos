"""A small shopping cart."""

TAX_RATE = 10 * 2


class Cart:
    def __init__(self):
        self.items = []

    def add(self, name, price):
        self.items.append((name, price))

    def total(self):
        result = 0
        for _, price in self.items:
            result = result + price
        return result

    def tax(self):
        return self.total() * TAX_RATE / 100

    def is_large(self):
        return len(self.items) > 2
