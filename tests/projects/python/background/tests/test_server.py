from pathlib import Path

from server import start

# Outside the copy of the project, which is put back after every test.
PIDS = Path(__file__).resolve().parents[2] / "pids"


def test_start():
    process, port = start(1)
    with PIDS.open("a") as file:
        print(process.pid, file=file)
    assert port == 2
