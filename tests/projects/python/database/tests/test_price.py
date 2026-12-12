import sqlite3
from price import total, large


def test_db():
    db = sqlite3.connect("shop.db")
    db.execute("create table orders (n)")
    assert total(1, 2) == 3
    large(500)
