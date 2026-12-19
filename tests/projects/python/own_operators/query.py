"""Classes that give operators a meaning of their own."""


class Column:
    """Compares into a filter, as the columns of a query builder do."""

    def __init__(self, name):
        self.name = name

    def __eq__(self, other):
        return lambda row: row[self.name] == other

    def __ne__(self, other):
        return lambda row: row[self.name] != other


def chosen(rows, where):
    return [row for row in rows if where is True or where(row)]


class Version:
    """Comes after None, which is no version at all."""

    def __init__(self, number):
        self.number = number

    def __lt__(self, other):
        return other is not None and self.number < other.number

    def __gt__(self, other):
        return other is None or self.number > other.number


class Page:
    """Goes into a text with `text | page` too."""

    def __init__(self, name):
        self.name = name

    def __str__(self):
        return self.name

    def __ror__(self, text):
        return text.replace("%s", self.name)
