# Outcomes and score

This is what each outcome means:

| Outcome | Meaning | Score |
|---|---|---|
| killed | A test fails with the change, or the tests no longer load or run to their end | caught |
| timed out | The tests take far longer than without the change | caught |
| survived | Tests run the changed code, and all of them pass | missed |
| not reached | No test runs the changed code | missed |
| possible weak spot | No test that works notices the change, and a test that was left out could | not counted, and always shown beside the score |
| not measured | Nothing certain can be said, for example because a test file fails before it loads your file | not counted |
| not run | There was no time or memory left for it | not counted |
| could not be switched | Chaos cannot put the change in the file. The page of each [language](../README.md#languages) names such places | not counted |
| ignored | Set aside with `chaos ignore`, with a reason | not counted |

The score is caught divided by caught plus missed, rounded down, so 100 means nothing was missed. It counts every change by itself, also where the report shows several as one entry, but not the ones that [another change covers](covered-changes.md). Caught is killed plus timed out. Missed is survived plus not reached by any test. Mutants that could not be switched, were not measured, were not run or are ignored are not scored, and the report counts them. A file with nothing to score has no score, and neither has one of which no change could be tried because its tests could not be started. A file that no test loads scores 0 and the report says so. A project without any test file gets a message and no report, since nothing can be said about its tests. `--list` works there too.

## Possible weak spots

A test that fails without any change to your code can say nothing about a change. Chaos leaves it out, warns about it by name, and goes on with the others. The same happens to one that Chaos cannot use for another reason, such as a test that only passes after another one. That one is tried once more with all tests of its file, or in Rust with its whole program, and when it passes there, what it says then counts. A test file that cannot load, or that ends the process, is left out in the same way, with the reason. The audit only stops when none of the tests that use the file works, or when the project itself cannot load. In Rust all tests of a package are built together, so there it also stops when one of them does not compile.

What such a test would have noticed, nobody knows. So a change that no other test notices is a possible weak spot when a test that was left out runs that code too, when only such a test does, or when such a test failed maybe before it got there. A test that fails only now and then counts as one that was left out from the moment that Chaos sees it: what it seemed to notice has to be noticed by another test. What a test that works notices stays caught.

A test that fails only now and then can, by chance, make a change look caught. Chaos does not always see that, and then nothing names the test. Repair such tests first.

Possible weak spots are not in the score, and the score never stands alone while there are any: `score 100, 7 possible weak spots open`. So the score can go up when a test breaks, which is no progress. `score_note` says what it would be with all of them missed, and triage puts the files in that order. Each is in a list of its own under the survivors, with its place, the change, and the tests to repair first. The JSON has them in `possible_weak_spots`, how many there are in `possible`, and a sentence about it in `score_note`. Tests that fail are in `failing_tests`. All of these are absent when there is nothing to tell.

Repair the tests, and run `chaos verify` with the id of the run. Each change then turns out to be caught or missed. `chaos ignore` refuses a possible weak spot until then. A test that passes in your project and fails in the audit needs something that the copy does not have, such as `.git`.

## What the report claims

The report only claims what was measured. The line under a place says what no test notices, and not that nothing is checked there: the tests may well catch the other changes at that place. When some test files were not tried, it says how many instead of saying "not reached by any test". When the time limit stops the audit, the report is marked partial and the score covers only what ran.

A test that is skipped reaches nothing, so what only that test would catch counts as missed. When tests were skipped in the run without a change and that can have cost something, a note says how many of how many, and names up to three of them with the reason that the test runner gives: `63 of 120 tests were skipped in the run without a change, and changes that only they would reach count as not reached, so the score can be too low: test_pdf.py::test_page (needs poppler), ...`. When every change is reached and some only survived, the note is short and names one test: `2 of 72 tests were skipped here, which can be why a change survived: test_pdf.py::test_page (needs poppler) and 1 more.` And `triage` says it once for all files together, and its JSON has `skipped_tests` with the number for each file. Install what they need and audit again, with `--fresh` when it is not a package of the project, because Chaos does not see that something on the machine has changed. Tests marked as todo are not counted. A test that is always off, such as one with `#[ignore]`, `it.skip` or `@pytest.mark.skip`, only leads to the note when a change is not reached. A `skip` mark that a hook in `conftest.py` adds counts as depending on the machine. vitest and jest do not tell `skipIf` from `skip`, so there a `skipIf` gives no note either when every change is reached. jest gives no reason. Ignored doc tests of Rust are not in the count.

In Python and PHP a skipped test can also be in a file that does not seem to load your file, for example because it starts a program. Chaos cannot know what such a test would reach, so it says that in other words, and only when a change is not reached: `1 test that does not seem to load this file was skipped. If it would reach it in another way, such as by starting a program, those changes count as not reached, so the score can be too low: test_cli.py::test_page (needs poppler).` Such a test can also have nothing to do with your file, and then the sentence means nothing. A test that is always off is not told here. For TypeScript, Chaos does not run test files that do not import your file, so it cannot tell what is skipped in them.

The note goes with the results. An audit that uses earlier results again only repeats it when a missed change among them comes from a run in which tests were skipped.
