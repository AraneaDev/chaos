import asyncio

import pytest
import pytest_asyncio

from stream import fetch, fetch_all, publish


class Source:
    """Gives None for the first `misses` calls of a name, then the name in capitals."""

    def __init__(self, misses=0):
        self.misses = misses
        self.seen = {}

    async def __call__(self, name):
        await asyncio.sleep(0)
        self.seen[name] = self.seen.get(name, 0) + 1
        return None if self.seen[name] <= self.misses else name.upper()


@pytest_asyncio.fixture
async def queue():
    return asyncio.Queue()


@pytest.mark.asyncio
async def test_fetch_returns_the_first_value():
    assert await fetch(Source(), "a") == "A"


@pytest.mark.asyncio
async def test_fetch_tries_again_after_nothing():
    source = Source(misses=2)
    assert await fetch(source, "a") == "A"
    assert source.seen["a"] == 3


@pytest.mark.asyncio
async def test_fetch_gives_up():
    assert await fetch(Source(misses=9), "a", retries=1) is None


@pytest.mark.asyncio
async def test_fetch_all_keeps_every_name():
    assert await fetch_all(Source(), ["a", "b"]) == {"a": "A", "b": "B"}


@pytest.mark.asyncio
async def test_publish_stops_at_the_limit(queue):
    assert await publish(queue, range(10), limit=2) == 2
    assert queue.qsize() == 2
