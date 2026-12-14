import subprocess
import sys
import pytest
import price


@pytest.fixture(scope="module")
def box():
    return price.Box()


@pytest.fixture(scope="session")
def saved(tmp_path_factory):
    p = tmp_path_factory.mktemp("x") / "v.txt"
    price.save(p, 21)
    return p


def test_fits(box):
    assert box.fits(12)
    assert not box.fits(13)


def test_fits_not(box):
    assert not box.fits(0)


@pytest.mark.parametrize("n,want", [(0, 0), (3, 3), (4, 6)])
async def test_wait(n, want):
    assert await price.wait_for(n) == want


def test_saved(saved):
    assert saved.read_text() == "42"


def test_lookup_warm():
    price.lookup("a")


def test_lookup():
    assert price.lookup("a") == 2


def test_program():
    out = subprocess.run([sys.executable, "price.py", "5"], capture_output=True, text=True)
    assert out.stdout.strip() == "15"


def test_usage():
    assert subprocess.run([sys.executable, "price.py"]).returncode == 2


def test_file():
    price.save("out.txt", 4)
    assert open("out.txt").read() == "8"


class TestOrder:
    seen = []

    def test_one(self):
        self.seen.append(price.triple(1))
        assert self.seen

    def test_two(self):
        assert self.seen[0] == 3
