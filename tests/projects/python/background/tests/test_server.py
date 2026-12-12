from server import start


def test_start():
    process, port = start(1)
    with open("pids", "a") as file:
        print(process.pid, file=file)
    assert port == 2
