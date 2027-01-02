# Audit a file

`chaos audit <file>` changes one file in small ways and runs the tests against each change. On a small project, a `price.py` whose tests never use an amount of exactly 100:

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

What the outcomes and the score mean is on [Outcomes and score](../concepts/outcomes.md).

## Options

- `--lines 10-40` only changes code that starts on those lines. `--lines 12` is one line.
- `--diff-base main` only changes code on the lines that changed since that commit, so you can check your own change quickly. The file is compared as it is now, changes that are not committed included, with the commit where `HEAD` left the line of `main`, or with `main` itself when they have none in common. A change is tested when any of its lines changed, so a change on the second line of a statement also tests the operator on its first. Where lines were only deleted, the line before and the line after count as changed, so removing a guard tests the code around it. A renamed file counts by its own changes, and a file that git does not track counts whole. With `--lines` as well, a change has to start on those lines too. When nothing on them can be changed, the report has no score and says `Nothing to change on the changed lines.`, or with `--lines` that no change on the changed lines starts on the asked lines, and nothing is copied, run or saved. Such a run is never complete, so it does not tell which entries of `.chaos/ignored.json` match nothing any more. In the JSON, `lines` is what `--lines` asked for and absent without it, `diff_base` the base as you gave it, and `changed_lines` the lines that changed since then: empty when none changed, and absent when the file is new since then or without a base. The text names both limits in one line, with one line as `3` and more as `3-5`, and says when the file is new.
- `--strings` also changes string literals. They are left alone by default, because most of those changes are noise. `--no-strings` leaves them alone also when `chaos.toml` says `strings = true`.
- `--max-survivors N` shows at most N places with survivors. The rest are counted. For Rust it also shows at most N patterns with values that no test uses. Changes of one kind at one place that survived are one entry.
- `--time-limit SECONDS` sets the time for the whole audit, from the start.
- `--fresh` tests every change again, also those that an earlier audit of the same code and tests measured. See [Reusing earlier results](../concepts/reuse.md).
- `--list` only prints the mutants an audit would test: line, kind of change, the original and what it becomes. Mutants that could not be switched into the file are left out and counted, as in an audit, and those that `.chaos/ignored.json` sets aside are listed apart with their reason. How many were left out because [another change covers them](../concepts/covered-changes.md) stands at the end. Nothing is copied and no test runs. It also reads [TypeScript, JavaScript](../languages/typescript.md), [PHP](../languages/php.md) and [Rust](../languages/rust.md) files. With `--json` each mutant has the bytes of the file it replaces and what goes there, and each covered change is named with the one that covers it. That text is made to go into the file as it is: it has brackets around it where the code beside it would take a part of it, as in `a || (b ?? c)`, and in TypeScript without semicolons a `;` in front where the line above would go on with it. A change that takes something out of a pattern in Rust begins at what goes, so `start` can be another place there than `line` and `column`. Also, the places that were skipped or left out have their reason.
- `--json` prints the same numbers as structured output, with the changes of an entry in `replacements` and the number of each in `numbers`. It also lists the mutants that no test reaches (`not_reached_mutants`, with number, line, function, mutator and the change), which the text only counts.

## Exit codes and stopping

Progress goes to stderr, and only on a terminal. The exit code is 0 when the audit ran and 1 when it could not, for example when every test fails without any change. When some tests fail and others work, the audit runs and the exit code is 0. A CI job that has to notice that reads the JSON: `failing_tests` is there when tests fail without any change, and `score_note` when [possible weak spots](../concepts/outcomes.md#possible-weak-spots) are open. Ctrl-C, SIGTERM and SIGHUP stop the audit and delete the copy. When Chaos itself is killed, on Linux the pytest that waits for jobs ends with it; a test that is running at that moment can go on until it ends. On Linux a PHPUnit that is running ends with it too. The processes of vitest and jest end within a few seconds. On Linux a cargo that is building ends too, but a build script that runs at that moment, and what it has started, can go on until it ends. The copy, and the build folder of a Rust project, stay until the next audit.

## The run

Every audit is saved as a run. The first line of the report ends with its id, and `#17` behind a change is the number of that change in the run. The JSON has the id in `run`. A run keeps `lines`, `diff_base` and `changed_lines` of its audit, so a later command can tell which part of the file it was. The runs are in your cache folder, in `chaos/runs`: the newest of each file, and those of the last 200 audits. [Limits](../reference/limits.md) says what else stays, and when one goes.
