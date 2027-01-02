# Check your new tests

After you have added tests, `chaos verify 9390a4` tests again every change that survived, was not reached or was a possible weak spot in that run, also those that the report did not show, and nothing else. It finds each change by what the code says, not by its line, so code that moved or was reformatted is still checked. Each change keeps its number and is in one list:

- now caught: a test notices it now;
- still missed: it was tested again and survived or was not reached, with the same hints as in an audit;
- still a possible weak spot: no test that works notices it, and a test that was left out could. This list is only there when it has something, and the work is not finished then;
- gone: the code it changed is not there any more, or is written otherwise, so it was not tested;
- unknown: the change can still be made but has no result, with the reason, for example when there was no time left or Chaos now skips that place.

After a test of `discount(100)`:

```text
$ chaos verify 9390a4
price.py   run 9390a4 checked again   0s
1 now caught, 3 still missed, 0 gone, 0 unknown

Now caught:
 line 6  discount   boundary   amount > 100  ->  amount >= 100   #17

Still missed, worst first:
 line 2  total      arithmetic   a + b  ->  a | b   #10
 line 2  total      arithmetic   a + b  ->  a ^ b   #12
          No test tells the result of this calculation from the changed one.
 line 6  discount   number       100  ->  100 + 1   #22
          No test tells this number from the changed one.
```

`verify` uses the `strings` and `mutations_off` of the run, and `chaos.toml` for the rest, such as the tests and the time limit. So it makes the changes that the run made, also when `strings` or `mutations_off` in `chaos.toml` changed since. It saves no run of its own and leaves the one it checked as it is, so you can run it again after more tests. When no test is left that passes without any change, it stops with the same message as an audit.
