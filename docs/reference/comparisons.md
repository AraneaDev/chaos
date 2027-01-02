# Compared with other tools

Each part names the version it is about. How Chaos compares with cosmic-ray is on [Python](../languages/python.md#compared-with-cosmic-ray).

## Compared with cargo-mutants

This is about cargo-mutants 27.1.0 with its default settings, as its documentation has it.

| | Chaos | cargo-mutants |
|---|---|---|
| What is changed | One file at a time | Every source file, or those you choose |
| How a change is built | All changes of a file in one build, each behind a switch | A build for each change |
| Comparison | `<` becomes `<=`, `==`, `>` and `>=` | `<` becomes `==` and `>` |
| Calculation | `+` becomes each of `-`, `*`, `/` and `%` | `+` becomes `-` and `*` |
| Other changes | Also conditions, numbers, `true` and `false`, calls and assignments that go away, loops, each `return`, and methods such as `trim` and `any` | Values for a whole function, operators, arms and guards of a `match`, fields before a `..base` |
| A change that does not compile | Left out of the score, and named in the JSON | Unviable, and counted |
| Tests for one change | Those that reach it, up to the first that notices it | `cargo test` for the package |
| Tests that do not give the same answer each time | Tried again, and the change is not measured when that does not help | One run decides |
| Time for one change | 3 times the usual time of each test and 2 seconds | 5 times the time of all tests, and at least 20 seconds |
| Switching changes off | By kind, with `mutations_off`, or one at a time with `chaos ignore` | With `#[mutants::skip]` on a function, and by name or file in its config |

Two kinds of change differ in form. For `a + b % c` cargo-mutants puts the new sign in the text, which gives `a * b % c`, while Chaos keeps what the old sign worked on and makes `a * (b % c)`. And some values for a function are written in another way.

I ran both tools on three files of a Rust project with 523 tests, with 2 build jobs, on a machine that did other work too. cargo-mutants makes 747 changes there and took 39 minutes, 3.2 seconds for each. Chaos makes 2359 and took 18 minutes, 0.45 seconds for each, with its build and its first run counted in. That was before Chaos left out changes that another one covers. Every one of the 50 changes that survived cargo-mutants survived Chaos too. Two that Chaos let survive were caught by cargo-mutants. By hand both survive as well: that project has tests that fail now and then, also without a change. The report of Chaos names the changes that survived and not each one that was caught, so the caught ones cannot be put side by side one by one. I made 60 changes from the report of Chaos by hand, 30 caught and 30 not, and `cargo test` said the same for all of them. `bench/cargo_mutants_gaps.py` lists what cargo-mutants changes in any file and Chaos does not. A change that [another one covers](../concepts/covered-changes.md) does not count as missing, as long as that other one is made. `bench/compare_rust.py` makes the whole comparison for a project of yours.

## Compared with Infection

This is about Infection 0.35.8 with its default settings, as its code has it.

| | Chaos | Infection |
|---|---|---|
| What is changed | One file at a time | Every file in the `source` of its config |
| What it needs | PHPUnit | PHPUnit and a way to measure coverage: Xdebug, PCOV or phpdbg |
| Comparison | `>` becomes each of the other comparisons that no other change covers | `>` becomes `>=` and `<=` |
| Calculation | `+` becomes each of `-`, `*`, `/`, `%` and `**` | `+` becomes `-` |
| Visibility of methods | Skipped and counted | `public` becomes `protected`, `protected` becomes `private` |
| Tests that do not give the same answer each time | Tried again, and the change is not measured when that does not help | One run decides |
| Time for one change | 3 times the usual time and 2 seconds | 10 seconds |
| Switching changes off | By kind, with `mutations_off`, or one at a time with `chaos ignore` | Also with an `@infection-ignore-all` comment |

I ran both tools on five files of another project of mine, once with all their tests and once with half of them. Chaos made about 2.4 times as many changes. That was before Chaos left out changes that another one covers. Changes of visibility aside, every line where a change of Infection went unnoticed also had one of Chaos that did. On four of these files, with all their tests, with opcache and with one worker for each tool, Chaos now tests 1,369 changes in 347 seconds and Infection 743 in 178. That is about 0.25 seconds for each change with Chaos and 0.24 with Infection. The machine did other work too. Infection can also use more threads, and Chaos always tests one change at a time. `bench/compare_php.py` makes this comparison for a file of yours.

## Compared with Stryker

This is about Stryker 10.2 with its default settings, as its code and the description of its settings have it.

| | Chaos | Stryker |
|---|---|---|
| What is changed | One file at a time | Every file that the setting `mutate` names |
| Text in the code | Only with `--strings` or `strings = true` | Changed by default |
| Comparison | `a < b` and `a === b` become each of the other comparisons that no other change covers | `<` becomes `<=` and `>=`, `===` becomes `!==` |
| Conditions | Also turned around with a `!` | Only `true` and `false` |
| Calculation | `+` becomes each of `-`, `*`, `/`, `%` and `**` | `+` becomes `-` |
| Tests that fail without any change | Left out and named in the report | The run stops |
| Tests for one change | All tests of the files that reach it | The tests that cover it |
| Pool of vitest | That of your config | `threads`, unless you set another one |
| Time for one change | 3 times the usual time and 2 seconds, or 1.5 times and 5 seconds when that is longer | 1.5 times the usual time and 5 seconds, and what Stryker itself needs on top |
| Types | Not checked | Checked when you add a checker plugin |
| Switching changes off | By kind, with `mutations_off` | Also by line, with a `// Stryker disable` comment |

I ran both tools on five files of two projects of mine that use vitest, each file with its own test file, and both tools with one worker. Both ran in turn, twice. Chaos tested 915 changes in 403 seconds and Stryker 542 in 217, with the first run counted in. That is about 0.44 seconds for each change with Chaos and 0.40 with Stryker. The machine did other work too. Every line where a change of Stryker went unnoticed also had one of Chaos that did. Stryker can also use more workers, and Chaos always tests one change at a time.
