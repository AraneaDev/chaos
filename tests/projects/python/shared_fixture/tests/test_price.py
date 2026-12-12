import pytest
from price import Store


@pytest.fixture(scope="module")
def store():
    return Store()


def test_add(store):
    store.add(1)
    assert store.items == [1]
    store.clear()


def test_again(store):
    store.add(2)
    assert store.items == [2]
    store.clear()
