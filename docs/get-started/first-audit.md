# Your first audit

A day with Chaos goes in four steps. `chaos triage` finds the files whose tests miss the most, `chaos audit` shows what the tests of one of them miss, `chaos verify` checks that the tests you then add catch it, and `chaos ignore` sets aside what no test needs to catch. Each has its own page, and the MCP server offers the same four as tools.

This page walks through one small Python file. The steps are the same for the other languages.

## The file and its tests

`price.py`:

```python
def total(a, b):
    return a + b


def discount(amount):
    if amount > 100:
        return amount - 10
    return amount
```

`tests/test_price.py`:

```python
from price import discount, total


def test_total():
    assert total(1, 2) == 3


def test_discount():
    assert discount(200) == 190
    assert discount(50) == 50
```

Every line runs in these tests, so a coverage report shows nothing to do.

## Audit the file

```text
$ chaos audit price.py
price.py   score 87   32 mutants   2s   run 9390a4
28 caught, 0 timed out, 4 survived, 0 not reached by any test
String mutations are off.
Left out 6 more changes, because another change on the same line covers them.
Used 1 test file.

Survived, worst first (3 of 3 places):
 line 6  discount   boundary     amount > 100  ->  amount >= 100   #17
          No test notices what happens exactly on this limit.
 line 2  total      arithmetic   a + b  ->  a | b   #10
                                        ->  a ^ b   #12
          No test tells the result of this calculation from the changed one.
 line 6  discount   number       100  ->  100 + 1   #22
          No test tells this number from the changed one.

After adding tests: verify 9390a4
```

Three places are weak:

- `discount` gives 10 off above 100, and no test uses an amount of exactly 100. With `>=` in place of `>` the tests still pass.
- No test uses 101 either, so a limit of 101 goes unnoticed too.
- `total(1, 2)` is 3, and so are `1 | 2` and `1 ^ 2`. Other numbers tell those apart.

The report ends with the id of the run, which the next step needs. Yours is another one than `9390a4`.

## Add tests and check them

```python
def test_the_limit():
    assert discount(100) == 100
    assert discount(101) == 91


def test_total_of_numbers_that_share_a_bit():
    assert total(2, 3) == 5
```

`chaos verify` tests only what the run missed:

```text
$ chaos verify 9390a4
price.py   run 9390a4 checked again   1s
4 now caught, 0 still missed, 0 gone, 0 unknown

Now caught:
 line 2  total      arithmetic   a + b  ->  a | b   #10
 line 2  total      arithmetic   a + b  ->  a ^ b   #12
 line 6  discount   boundary     amount > 100  ->  amount >= 100   #17
 line 6  discount   number       100  ->  100 + 1   #22
```

A new audit of `price.py` now gives a score of 100.

## Go on with your own project

- [Find the weakest files](../guides/triage.md) with `chaos triage`.
- [Audit a file](../guides/audit.md), or only the lines you changed.
- [Ignore a change](../guides/ignore.md) that no test needs to catch.
- [Let an agent do the same](../agents/claude-code.md) in Claude Code or another MCP client.

Only audit code you trust: the tests run as normal programs. See [Limits](../reference/limits.md).
