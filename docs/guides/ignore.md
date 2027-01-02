# Ignore a change

Some changes no test can or should notice, such as a limit that the caller never reaches. `chaos ignore 9390a4 22 --reason "Amounts above 100 come in steps of 10, so 101 never occurs."` sets change #22 of that run aside for good, here the limit of `101` that verify still missed. Only a change that survived or was not reached can be ignored. The reason is one line of at most 500 characters. With a number that the run does not have, or one that was caught, nothing is written. The same change again gets the new reason, and `--remove` brings it back. What the ignored change [covered](../concepts/covered-changes.md) is tested from then on, so the next audit can report a change on that line that it did not show before.

```text
$ chaos ignore 9390a4 22 --reason "Amounts above 100 come in steps of 10, so 101 never occurs."
Ignored, written to /home/you/shop/.chaos/ignored.json:
 line 6  discount   number   100  ->  100+1   #22
          Amounts above 100 come in steps of 10, so 101 never occurs.
```

The changes are written to `.chaos/ignored.json` in the project folder, the one with `chaos.toml`. It is meant to be committed, and Chaos writes it only through `ignore`, on the command line, over MCP or in [`chaos tui`](terminal-app.md). An entry names the file, the function, the statement without its layout, the kind of change, the change itself, which of equal changes in that function it is, and the reason:

```json
{
  "version": 1,
  "ignored": [
    {
      "file": "price.py",
      "function": "discount",
      "statement": "if amount>100:",
      "mutator": "number",
      "original": "100",
      "replacement": "100+1",
      "occurrence": 1,
      "of": 1,
      "reason": "Amounts above 100 come in steps of 10, so 101 never occurs."
    }
  ]
}
```

So moving or reformatting the code keeps the entry, and changing the statement brings the change back. When one of two equal changes in a function goes, nobody knows which one is left, so the one that is left is tested again. An ignored change is not tested and not scored, and every audit counts the ignored changes, with each one and its reason in the JSON. `verify` does not test a change that is ignored by then either. An entry that matches nothing in the file any more is named after an audit of the whole file that did not stop early, and stays in the file until you remove it: Chaos never removes one by itself. A change of a kind that is switched off, or a string change while strings are off, is not made, so its entry is not called outdated. `.chaos` and the file must be a real folder and a real file in the project, never a link. A file that cannot be read, has another version or an unknown field stops the audit and `verify` with a message, rather than ignoring nothing.

Here the condition on line 6 became `amount > 100 and amount < 10000`. An audit of the changed lines tests the limit of `101` again, as #23 of the new run:

```text
$ chaos audit price.py --diff-base main
price.py   score 60   10 mutants   1s   run d8f2ac
6 caught, 0 timed out, 4 survived, 0 not reached by any test
String mutations are off.
Left out 9 more changes, because another change on the same line covers them.
Used 1 test file.
Only the lines changed since main were audited: 6.

Survived, worst first (3 of 3 places):
 line 6  discount   boundary   amount < 10000  ->  amount <= 10000   #25
                                               ->  amount != 10000   #26
          No test notices what happens exactly on this limit.
          No test notices what happens on one of the two sides of this limit.
 line 6  discount   number     100  ->  100 + 1   #23
          No test tells this number from the changed one.
 line 6  discount   number     10000  ->  10000 - 1   #31
          No test tells this number from the changed one.

After adding tests: verify d8f2ac
```
