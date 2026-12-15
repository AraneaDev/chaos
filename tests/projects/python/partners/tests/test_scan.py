from scan import all_ready, smallest, total_positive


def test_total_skips_negatives():
    assert total_positive([1, -2, 3]) == 4


def test_all_ready():
    assert all_ready([True, True]) is True
    assert all_ready([True, False]) is False


def test_smallest():
    assert smallest([3, 1, 2]) == 1
