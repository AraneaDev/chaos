---
name: chaos
description: "Use for mutation testing of Python, TypeScript, JavaScript, PHP or Rust with the Chaos MCP server: to measure test strength, to answer \"are my tests good enough\", to find which files have the weakest tests, and after changing code, to check that your own change is tested before you say the work is done."
---

# Chaos

## Overview

Chaos changes the code of one file in small ways, such as `>` to `>=`, and runs the project's
own tests against each change. A change that no test notices is a place where the tests are
weak. Coverage says a line ran. Chaos says whether any test would notice that line being wrong.

The MCP server offers five tools: `triage`, `audit`, `verify`, `ignore` and `check`. This skill
is the loop that ties them together.

## Core Principle

**Raise the score by writing better tests. Never by touching the code under test, never by
weakening a test, never by ignoring a change you could catch.**

A score is only worth something when the tests earned it.

## Before the first audit

Call `check` when an audit is refused because a language is off, or on a new machine. Give it a
`folder` to see what an audit there would use: pytest and its interpreter, vitest or jest and
its Node, PHPUnit and its PHP, or cargo and its Rust. Do what its answer says to install or
change, then ask the user to restart the server: the machine is checked once, when the server
starts.

Every audit and every `verify` of a Rust file starts with a build of the project and all of its
dependencies, so it can take minutes before the first test runs. That is no hang: wait for the
answer, and raise `timeLimit` when the build takes too long. Only an audit that can reuse all of its
results builds nothing. Chaos downloads nothing, so when a crate is missing, ask the user to run
`cargo fetch` in the project.

## The loop

1. **Find the weakest files.** Call `triage` with `paths` (files or folders) or with `diffBase`.
   It audits each file and lists them weakest first: lowest `score`, then most missed. Start with
   the first row. A row with `possible` is not finished, also with a score of 100. Each row has its own `run`, so `verify` and `ignore` work on it directly. A long
   triage can stop at its `timeLimit`; then `partial` is true and `not_run` names the files it did
   not reach. Call it again on those, or raise `timeLimit`.
2. **Audit one file.** Call `audit` with `file`. Start with only that input. Use `lines` or
   `diffBase` to narrow it, `maxSurvivors` to see more places, and `fresh` only when you have a
   reason to distrust earlier results. An audit runs the real tests and can take minutes.
3. **Read the answer.** See "What each answer means" below. Note the run id on the first line,
   the `runId` you give `verify` and `ignore`.
4. **Repair the tests that were left out.** When the answer has `failing_tests`, `score_note` or
   `possible_weak_spots`, do this before anything else. Those tests were not used, so nobody knows
   what they would notice. Run each by itself in the project, and repair the test or what it needs.
   When it found a real bug in the code, tell the user. Never delete or skip it to get rid of
   the line. Then call `verify`.
5. **Write or improve tests** for each survivor and for each change that was not reached. A test
   that catches a change fails with the change and passes without it. Assert on the value or
   behaviour that the change breaks: the boundary, the branch, the returned value. A test that
   only runs the code catches nothing.
6. **Verify.** Call `verify` with the `runId`. It tests only what survived, was not reached or was
   a possible weak spot in that run, so it is faster than a new audit. For Rust it builds the
   project again, so write the tests for several survivors before you call it. Repeat steps 4 to 6
   until `still_possible` is gone and `still_missed` holds only what no test should catch.
7. **Ignore with a reason** what no test can or should notice. Call `ignore` with the `runId`,
   the numbers in `mutants`, and one line in `reason` that says why. See "When to ignore".
8. **Check your own change before you say you are done.** After you change code, call `audit`
   on each changed source file with `diffBase` set to the commit you started from (such as
   main, or the hash of HEAD before your work). It audits only the lines you changed. Or call
   `triage` with `diffBase` to cover every changed file at once. Any survivor there is a test you
   still owe, and any possible weak spot a test you still have to repair. Say what is left, and why, when you report.

## What each answer means

- **`score`**: the share of scored changes that the tests notice. Killed and timed out count as
  noticed; survived and not reached count as missed. Changes that are not scored say nothing
  about the tests, and the score leaves them out. There is no score when nothing could be scored.
  A score never counts possible weak spots, so a score of 100 is not the end while there are any.
- **`possible`**, with **`possible_weak_spots`** and **`score_note`**: changes that no test that works
  notices, while a test that was left out runs that code or could get there. Each can be a real weak
  spot, and nobody knows until that test works. Each entry has the change, `why`, and the
  `left_out_tests` to repair. They are as important as survivors. Report how many are open next to
  the score, always. `ignore` refuses them.
- **`failing_tests`**: tests that fail without any change to the code. Chaos left them out and went on.
  Repair them first. A test that passes in the project and fails here needs something that the copy
  does not have: the notes say what was not copied.
- **`killed`**: a test failed with the change. Good. Nothing to do.
- **`timed_out`**: the tests ran far longer with the change, which usually means a loop that no
  longer ends. It counts as noticed. Nothing to do, unless many changes time out on a slow
  machine; then say so, since the result is then less certain.
- **`survived`**, with **`survivors`**: tests run that code and none of them notices. Each entry
  has the `line`, the `function`, the `original` code, the `replacements` that survived and their
  `numbers`, and sometimes `hints`. Write a test that fails for that replacement. This is the
  main work.
- **`not_reached`**, with **`not_reached_mutants`**: no test runs that code at all. Write a test
  that calls it. If the code is dead, tell the user rather than deleting it on your own. In Rust,
  **`unused_in_patterns`** and the `unused_values` of a survivor name values in a pattern such as
  `"a" | "b"` that no test uses, while a test does get to that pattern. Write a test with that value.
- **`not_scored`**: not measured, not run, or could not be switched, each with its reason. These
  say nothing about the tests. In Rust that includes a change that does not compile. Read the
  reason; if it points at the setup (a missing package), tell
  the user.
- **`covered`**: changes that were not tested, because another change on the same line covers them. A
  test that catches that one mostly catches these too. In a loop, and in a function written out
  inside another one or in a call, changes that turn a test around (`!a`, `!=` for `==`, `>=` for
  `<`) stay. In any other function they can be left out. A line that is not in the report can still
  be weak when its test:
  - asks the comparison more than once and only looks at a total. In a loop other changes can cancel
    out (3 and 7 with `a < 5` and `a > 5`). In an ordinary function any change can, when the test
    calls it several times, or when the code does: from a loop, by name as in `filter(is_six)`, or
    from the function itself;
  - only expects an error from that line, such as a ValueError from `if int(text):`, or only looks
    at an effect of reading a key or a property;
  - uses a type or method of the project itself that has an effect or contradicts itself, such as an
    `is_empty()` that counts its calls, or `a < b` and `a == b` that are both true.

  They come on top of `mutants` and are not in the score, so do not compare a score with one from an
  older Chaos that still counted them.
- **`notes`**: what you should know about the project and its tests, such as which config of a workspace was used. Read every note. A note can mean
  the score is not what it seems. When it says that tests were skipped, look at the reasons before
  you write a test for what is not reached: the test can be there and miss a program or a package.
  Tell the user what is missing, and use `fresh` once it is installed. A short note that this can be
  why a change survived is only a possibility: when those tests have nothing to do with the file, go
  on. A triage says it once for all files, with `skipped_tests` for each file it is about.
  A note about tests that do not seem to load the file is a hint and no fact: they may have nothing
  to do with it, so look at what they start.
- **`reused`**: results taken from an earlier audit of the same code, tests and settings, listed
  in `reused_from`. They are valid. Use `fresh` only when you suspect something outside the code
  and tests changed, such as a database or a cache the tests use.
- **`partial`**: the audit stopped before every result was in, at the time limit or for the
  reason it gives. Do not report a partial score as the file's score. Audit again with a larger
  `timeLimit`, or with `lines` to cover the rest.
- **`verify` answers**: `now_caught` means your new tests notice the change. `still_missed` means
  they do not yet. `still_possible` means that no test that works notices the change, and that a test
  which was left out could: the work is not done, repair the tests in its `hint`. `gone` means that code changed since the audit, so it says nothing; audit
  again. `unknown` has no result, with the reason.

## When to ignore

Ignore a change only when no reasonable test can or should notice it, for example a limit that
callers never reach, a log message, or two forms of the same result that no caller can tell
apart. Say why in `reason`, in words that a reviewer can check. "Hard to test" is not a reason.
Ignored changes are written to `.chaos/ignored.json`, which is meant to be committed, so the
user sees each one. `remove` set to true brings them back. What an ignored change covered is tested
from then on, so the next audit can report a change on that line that it did not show before.

## Red Flags: You're Doing It Wrong

Stop when you notice yourself doing any of these:

- Deleting, skipping or loosening a test, or an assertion in one, to make an audit pass or to
  raise a score.
- Changing the code under test so that a surviving change disappears, when the code was not
  wrong. Change the code only for a real bug that a survivor showed you, and say so.
- Calling `ignore` without a reason, with a vague reason, or for a change you could catch.
- Writing a test that runs the code but asserts nothing about what the change breaks.
- Reporting a score without the possible weak spots beside it, or stopping at a score of 100 while
  `possible` is there.
- Reporting a score from a `partial` result, or saying the work is done without the
  `diffBase` audit of your own change.
- Using `fresh` on every call. It throws away valid results and only makes the run slower.

## Common Mistakes

- Auditing a test file. Audit the source file that the tests test.
- Treating a not scored change as missed. It says nothing about the tests. A possible weak spot is
  something else: that one you have to settle, by repairing the test that was left out.
- Starting a second audit while one runs. Calls run one after the other, so wait for the answer.
- Forgetting that the server only audits files under the folders the user allowed. When an audit
  is refused for that reason, tell the user which folder to allow.
