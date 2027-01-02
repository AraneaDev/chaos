# Rust

Chaos audits a `.rs` file with the Rust that the project itself uses, from 1.94 on, in the editions 2018, 2021 and 2024. It follows `rust-toolchain.toml`, an override of rustup and `RUSTUP_TOOLCHAIN`. I test it with Rust 1.94.1 and 1.100.1, on Linux only. You install nothing else, in the project or in Rust, and Chaos adds nothing to `Cargo.toml` or `Cargo.lock`. An audit goes as for the other languages:

```text
chaos audit src/price.rs
```

Chaos never downloads anything here. When the toolchain of the project or a crate is not on this machine, it stops and says which one. Run `rustup toolchain install` or `cargo fetch` in the project, and start again. A toolchain that `rust-toolchain.toml` names by its `path` is a program that the project chose, so it needs `allow_project_commands = true` in your own settings file. A project that sets a `rustc-workspace-wrapper` is refused, because Chaos needs that place itself. A `rustc-wrapper` such as `sccache` is not used during an audit.

All changes go into one build, each behind a switch, and each run of a test turns one of them on. So every audit and every `verify` with something left to test starts with a build of the project and all of its dependencies, which can take minutes. What is built belongs to that one command and is removed at its end, and the build needs at least 1 GB of free disk space. After the build a change costs only the time of its tests. An audit that can reuse all of its results builds nothing. When changes keep the project from compiling, Chaos takes them out and builds again. The build may take half of the time limit. Only a triage shares something between files: it builds the dependencies once for all files of a workspace. Packages in the project itself are built again for each file, so a triage of a large workspace takes longer.

## What is changed

The kinds of change have the same names as for the other languages:

| Kind | Change |
|---|---|
| `arithmetic` | Each of `+`, `-`, `*`, `/` and `%` into the others, each of `&`, `\|` and `^` into the others, and `<<` into `>>` and back. The operands stay the same, with brackets around them. A `+` next to a text is left alone. |
| `assignment` | The same for `+=` and the like. A statement that is only an assignment goes away. |
| `boundary`, `equality` | Each of `<`, `<=`, `>` and `>=` into the other three and into `==`. `==` into `!=` and back. |
| `logic` | `&&` and `\|\|` into each other, one operator of a chain at a time and all of them at once, and `!a` into `a`. An `&&` with a `let` on one of its sides stays. Methods into their counterpart: `any` and `all`, `min` and `max`, `min_by_key` and `max_by_key`, `is_some` and `is_none`, `is_ok` and `is_err`. `is_empty` gets a `!`. |
| `condition` | Every test, guard, comparison and `&&` or `\|\|` into `true` and `false`. The test of a loop never becomes `true`. A test with a `let` in it becomes `false` only, a guard with a `let` is skipped. A `!` goes in front of a test, of each side of a row of `&&` or `\|\|` and of all sides at once, but not where another change does the same. |
| `boolean`, `number` | `true` into `false` and back. A number one up and one down, but a `0` without a minus only into `1`. It keeps its base and its type, so `0xff` becomes `0x100`, and `255u8` gets no `256`. |
| `sign` | `-a` into `a`. |
| `return` | A value that a function gives back into another one of its type, at each place where it gives one back. |
| `block` | The body of a function that gives nothing back becomes empty. Any other body becomes each value that fits its type: `0`, `1` and `-1`, `true` and `false`, an empty and a filled text, a list without and with an item, `None`, and `Some(..)` and `Ok(..)` with each value of what is in them. A type that Chaos does not know gets `Default::default()`. One for which nothing can be made up, such as `impl Display`, is skipped. At most 64 values for each type. |
| `call` | A statement that is only a call goes away, also with `?` or `.await` behind it, and so do `let _ = a();`, `write!`, `writeln!`, `panic!`, `bail!` and `ensure!`. `println!` and `assert!` stay. |
| `loop` | A `for` goes over `[]`, a `while let` never runs, and `break` and `continue` into each other. That a plain `while` never runs is a `condition`, and a `loop` only when `condition` is off. |
| `match` | An arm never matches, when there is an arm for the rest behind it: `_` or only a name. An arm with a guard gets this from its guard, which becomes `false`, unless there is a `let` in it. A pattern no longer takes one of its alternatives, so `"a" \| "b"` becomes `"b"` and `"a"`, or the first or the last value of a range, so `1..=9` becomes `2..=9` and `1..=8`. Where another alternative surely takes the same, as the 3 and the 5 in `1..=5 \| 3..=9`, that part is skipped. That goes for `match`, `if let`, `while let` and `matches!`. |
| `collection` | `vec![a]` into `Vec::new()`. In `S { a, b, ..base }` each field goes away, so that it has the value of `base`. |
| `unwrap` | `trim` and the like, `to_lowercase` and the like and `replace` become the text that they work on. `find` and `rfind`, `starts_with` and `ends_with`, `first` and `last`, and `trim_start` and `trim_end` into each other. The closure of `filter`, `take_while` and `skip_while` lets everything through, `skip(n)` becomes `skip(0)`, and `take(n)` takes all. |
| `string` | A text into an empty one, and an empty one into a filled one. The text that says how `println!` and the like print never changes. Off by default, as for Python. |

All changes in one pattern are one entry in the report. When a test gets to a pattern and no test uses one of its alternatives, the report names that alternative. It counts as not reached and is no survivor:

```text
Values that no test uses (1 of 1 pattern):
 line 12  is_root   "c:/" (#7)
```

What is missing there is a test that calls `is_root` with `"c:/"`. An entry names at most five, and `--json` has them all, with the whole pattern. A pattern that no test gets to is only counted. So are the ends of a range of which tests only use the middle, unless the range is in an arm of a `match` without a guard, and an alternative that may take the same value as another one, such as a number beside a constant. A name in capitals only, such as `Kind::ON`, or with a small letter in front can be a constant too, unless its `enum` is in the same file and it is written as `Kind::ON` or `Self::ON`. One such as `Kind::Close` is taken for a variant.

An `if let` that never matches still works out the value it looks at in the editions 2018 and 2021, and no longer does in edition 2024. Both are fair changes, but the same code can give another result after a move to edition 2024.

The switch for a part of a pattern reads the matched value again. When that is behind a `Deref` or an `Index` of your own, as in `match *x` or `match x[i]`, that code runs once more, also while every switch is off.

## What is left alone

What is left alone. A place where something would have changed is listed as skipped, with its reason:

- Constants: the value of a `const` or a `static`, the length of an array, the numbers of an enum and what stands in a type. The compiler works them out, so they cannot hold a switch. A closure in the value of a `const` or a `static`, as in `LazyLock::new(|| ..)`, runs later and does change, and so does a value in a `thread_local!` that is not in a `const {}`.
- Other values in a pattern: `1` in a pattern never becomes `2`. Only leaving out an alternative or an end of a range is a change there, and a guard does change.
- Alternatives and ranges where a switch does not fit: in a `match` without an arm for the rest, since the compiler needs each of them there; in a `let` with an `else`; before edition 2024 in a `while let`, and in a `let` beside other tests; and where the pattern borrows a part as `&mut`. In some patterns that take apart a value that is not kept anywhere, the switch does not compile.
- Alternatives that can fit the same value and give names to its parts, the first value of a range that starts with a constant or a float, the last value of a range with `..` such as `1..9`, a pattern with a macro in it, and a pattern with many hundreds of alternatives.
- A part of a pattern in a `move` closure, when the switch would make that closure take more of the value than it does now. And one for which a later arm does the same, when two names in those arms may stand for the same thing, so that it is not certain whether anything changes.
- The visibility of functions and methods, because a declaration cannot hold a switch. Each `pub` is skipped and counted, also `pub(crate)`.
- The inside of an `unsafe fn`, since all of it is marked unsafe. cargo-mutants skips those too. An `unsafe` block in another function does change.
- Macros that Chaos does not know, since only the macro says what its arguments mean. It reads `vec!`, `format!`, `println!`, `write!`, `panic!`, `assert!`, `assert_eq!`, `matches!` and their relatives, and `anyhow!`, `bail!` and `ensure!`. In a `matches!` only the pattern and the guard change. `todo!`, `unimplemented!` and `unreachable!` with a text in them are not read. `macro_rules!` is left alone.
- Calls on `log` and `tracing`, such as `log::logger().flush()`, and macros such as `info!` and `debug_span!`, are left alone and not counted. A macro of your own with such a name is taken for one of theirs. A module of your own with the name `log` or `tracing` does change, when the file has it as a `mod` or names it in a `use`. Without that, only names that the two crates do not have, such as `log::append`, are taken for yours.
- Code behind `#[cfg(test)]` or `#[test]`, which is not counted either.

A `const fn` does change. Chaos takes the `const` away in the copy, unless a constant uses that function. Then its changes are not measured.

`#[mutants::skip]`, the attribute for cargo-mutants, is not followed. Use `chaos ignore`, or `mutations_off` for a whole kind.

Which tests run, and the limits for Rust, are on [Rust: the tests](rust-tests.md).
