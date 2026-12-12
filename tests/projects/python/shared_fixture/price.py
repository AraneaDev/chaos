class Store:
    def __init__(self):
        self.items = []

    def add(self, x):
        self.items.append(x)

    def clear(self):
        self.items.clear()
