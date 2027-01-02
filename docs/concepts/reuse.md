# Reusing earlier results

An audit uses the results of earlier ones where nothing that could change them has changed: the file, every other file that goes into the copy except `.chaos/ignored.json`, for Rust that of every package of the workspace, the settings apart from `time_limit` and `max_survivors`, the interpreter, Node, PHP or Rust and its version, the runner and its version, the installed packages, Chaos itself, and the environment variables, apart from those that differ from one terminal to the next (`TERM`, `COLUMNS` and the like). A change that was caught is used from any such run. One that survived or that no test reached is used only from a run that left no test out, did not stop early, ran every test file that could load the file, and used every vitest config above the package that lists it. A run that ran out of time counts as one that stopped early, so a triage, which gives each file a share of its time, and a later audit with more time can use each other's results. A time-out, and whatever said nothing about the tests, is tested again. A run of `--lines` or `--diff-base` helps a later audit of the whole file this way, and ignoring a change costs the others nothing. Only what it [covered](covered-changes.md) is tested then. When everything is known, nothing is copied and no test runs. The report says how many results come from an earlier audit, with the run that measured them, and the JSON has the number of each in `reused_from`. What that run said about the tests is said again in the notes, marked as from that run: a test file that broke while collecting, one missing from `tests`, test files left out or not tried, unreliable tests, a test that was still running, and which config ran the tests. When every result is reused, `no_test_loads_file` is what those runs found. The counts `test_files_used`, `test_files_left_out` and `test_files_not_tried`, and `unreliable_tests` and `still_running`, are those of this audit's own tests, so with every result reused they are 0 or empty. `verify` never uses earlier results. A run is used again only when the project was the same before the copy and after the tests: a file that changes during the audit makes it a run that nothing reuses.

With the test of `discount(100)` [added](../guides/verify.md) and change #22 [ignored](../guides/ignore.md), an audit of `price.py` tests the 31 changes that are left. A second audit straight after it, with nothing changed, tests none of them:

```text
$ chaos audit price.py
price.py   score 93   32 mutants   1s   run 9f4967
29 caught, 0 timed out, 2 survived, 0 not reached by any test
1 not scored: 1 ignored. String mutations are off.
Left out 6 more changes, because another change on the same line covers them.
31 of 31 results come from an earlier audit of the same code and tests. From run 70ae87.

Survived, worst first (1 of 1 place):
 line 2  total   arithmetic   a + b  ->  a | b   #10
                                     ->  a ^ b   #12
          No test tells the result of this calculation from the changed one.

After adding tests: verify 9f4967
```

## What reuse cannot see

When there is no reuse for one of the reasons below, or a run is not saved for reuse because the project changed while its tests ran, a note says so and why. There is no reuse when the copy is over 2 GB, a file in it cannot be read, a link in it leads to a folder outside the project, or a folder or package that Python or Node loads code from lies outside the project and is no installed package with a version: an editable install of another folder, a `file:` dependency, `npm link`, or a workspace package outside the allowed folders. Some places the fingerprint does not see, so an edit there is not noticed: a folder outside the project that a `conftest.py` adds to `sys.path` while the tests run, the folders in `NODE_PATH` and the global Node folders, and the content of a single file in `site-packages`, such as `sitecustomize.py`, of which only the name counts. Of the files that PHP runs before and after every script by its settings, `auto_prepend_file` and `auto_append_file`, the content counts, but not that of what they load from outside the project. What PHPUnit remembers of its last run, in its `cacheDirectory` or `.phpunit.result.cache`, is left out, so running PHPUnit yourself between two audits costs no results. An installed package edited in place, or a `file:` dependency installed as a copy, is seen by its version only, so use `--fresh` after editing one. What counts for Rust, and what does not, is under [Rust](../languages/rust-tests.md#what-reuse-looks-at). Nor can Chaos see what the tests reach outside the files: a database, a service, or the clock. When your tests depend on one of those, use `--fresh`.
