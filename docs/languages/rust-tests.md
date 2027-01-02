# Rust: the tests

## Which tests of a Rust project run

Chaos runs what `cargo test` runs for the package of the file: the unit tests of its library and its programs, the programs in `tests/`, the examples and benchmarks with `test = true`, and last the doc tests. What needs a feature that is off is passed over, as `cargo test` does, and a note names it. Tests with `#[ignore]` stay ignored. A test program with `harness = false` counts as one test. First each test runs once without a change, in a process of its own, which tells which changes it reaches. After that each change gets only the tests that reach it, the quickest first, up to the first one that notices it. That test has to fail a second time with the change, and pass without it. A test gets 3 times its usual time and 2 seconds, and on Linux 4 times the memory it uses, but at least 512 MB, or less when `memory_limit` says so.

Packages of the workspace that depend on this one do not run by themselves. A note names them. To run their tests too, name them in `tests`, by their folder. An entry can also be a single test program. The paths count from the folder of `chaos.toml`, or else from the top of the workspace, and only what you name runs, so name the own package as well:

```toml
tests = [".", "crates/shop"]
features = ["serde"]
```

`chaos.toml` stands next to the `Cargo.toml` of the package. One at the top of the workspace is not read for a package below it, and a note says so when the package has none. Without `features` the project is built with its default features. With a list those come on too, each in every package that has it, and with `"all"` every one of them. To turn one on in a single package, write it as `"shop/serde"`. A feature that none of the packages has stops the audit with a message. Code behind a feature that is off, or for another system, is not in the build, and its changes are not measured.

`workers` only does something for Rust. Here too, changes are tested one at a time, but the workers run different tests of that one change side by side: the tests of one test program at once, one program after the other, as `cargo test` does. So a test never runs beside itself or beside another change. More workers help where many tests reach a change, and hardly where the first one catches it. `workers` is a maximum, and Chaos may use fewer: when memory or cores are short, when no test program has that many tests, when tests fail beside each other, or when they change files in the project. The report says why.

Doc tests come last, and only for the changes that no other test has noticed. They are compiled once and then run like other tests, so a doc test that fails with a change catches it. Those with `ignore` are left out. Those with `no_run` or `compile_fail` never run a change, but they can use a `const fn` in a constant while they compile. When that is possible, a change in such a function that nothing else catches is a [possible weak spot](../concepts/outcomes.md#possible-weak-spots). A doc test that also fails without a change is named in a note and decides nothing.

A file that no test has to notice is refused: `build.rs`, a benchmark, an example, a test file, and a module behind `#[cfg(test)]`.

## When a change to Rust is not measured

These changes do not count for the score. The report counts them by their reason, and the JSON names those that the build left out in `not_compiled`. In the JSON a change that does not compile counts under `could_not_be_switched`. The others count under `not_measured`, or under `not_run` when time or memory ran out before there was an answer:

- **It does not compile.** Chaos only says so when the same edit by hand does not compile either, for example when a type has no `Default`. The report says how many there are and gives one of them. This also holds for what the compiler refuses by a lint, unless your project allows that lint: `b == 256` for a `u8`, a division by `0`, a shift by 32 for a `u32`, and `v[2]` for an array of two. Chaos does not see all of these. An index in something that is changed, borrowed, called or indexed again, as in `v[1] = 3`, `&v[1]` and the first one of `v[1][0]`, and a number that gets there by way of a variable, are judged like any other change. The same goes for a change that takes away what gave something its type. In `let a = text.parse()?; Ok((a, 1))` only the last line says what `a` is, so with `Ok((0, 0))` there the edit by hand does not compile. In the copy the old line is still beside it, and the change is judged. When a lint can refuse a change and there was no time to find out, the reason says that instead.
- **A switch does not compile there.** The edit by hand compiles, except where only one of those lints refuses it, or Chaos had no time left to find out. This is mostly the borrow checker, which looks at the old code and the new code together. The other case is the whole body of a function that gives an `impl Iterator` or another `impl`: all that it gives has to be of one type. cargo-mutants does try such a body.
- **It is in code that would be there too many times.** For a number in a table such as `&[1, 2, 3]`, and for a change in an `assert!`, the copy has all of that code once more for each change. Chaos writes at most 250 kB for one such place and 1 MB for a file, and leaves out the changes behind that.
- **It is not compiled here.** The code is for another system, or behind a feature that is off. Turn the feature on with `features`. When the whole file is not in the build, because no `mod` names it or for one of these reasons, Chaos refuses the audit and says so.
- **A test needs others.** A test that only passes after another one in the same program fails when it runs alone. It then decides nothing, the report names it as unreliable, and what it reaches is a [possible weak spot](../concepts/outcomes.md#possible-weak-spots) unless another test notices it.
- **A test does something else from run to run**, or passes on your file and not on the one with the changes in it, for example because it reads the source. The report names such a test. The other way around Chaos cannot see: a test that fails on your file and passes on the one with the changes in it. In that copy something temporary, such as the guard of a lock, can go away a little earlier or later than in your file. So run `cargo test` first.
- **A test starts a program with an environment of its own.** That program does not know which change is switched on. Give it the variables of the test as well, so no `env_clear()`.
- **A doc test could have noticed it, and Chaos could not use that doc test.** It does not build or work with the changes in the file, it cannot be listed, or it shares its name with another one and only one of them works. Then the change is a possible weak spot too, and a note says which doc test it was.
- **There was no time for all tests or doc tests.** One of the others could have noticed the change, so it is not called survived. Raise `time_limit`.

## What the JSON has for Rust

| Field | What it says |
|---|---|
| `tests_run` | How many tests ran before the changes were tried |
| `test_programs` | The test programs that were built and run, by the name of their target |
| `doc_tests` | How many doc tests ran |
| `phases_ms` | How many milliseconds each part took: `building` the project with all changes in it, the `first_run` of every test without a change, and the tests with the `changes` |

## What reuse looks at

For Rust the results of an earlier audit also depend on the toolchain, the features, every config file that cargo reads, also above the project, and the runner and linker that such a file names. When one of those changes, everything is tested again. When all results can be reused, nothing is built. There is no reuse when a config file of cargo takes packages from a folder outside the project, or when `Cargo.lock` does not say which version of a dependency is used, and a note says so. The same goes when a build script of the project names a file outside the project with `cargo::rerun-if-changed`. When it reads one without naming it, Chaos does not see that, so use `--fresh` after you change such a file. A linker that is named in `rustflags`, and the one that Rust takes by itself, count by name only, so use `--fresh` after you update one.

The copy lies in your cache folder, so cargo also reads a config file above that folder. When the project itself does not get that file, a note names it.

## Limits for Rust

- For Rust, tests of the same change run side by side, each in a process of its own. Two tests that use the same fixed port, or the same fixed file outside of the project, can then get in each other's way. A lock inside the test program, such as a `Mutex`, does not keep them apart, though it does with `cargo test`. When Chaos may use more than one worker, it first runs the tests side by side without a change. When a test fails there and passes alone, one worker does the whole audit, and the report says so. The tests can also pass then and fail later. A test that fails beside others runs again with nothing beside it, and the change is only caught when it fails there too. When it passes there, the change can end as not measured. Set `workers = 1` for such tests.
- For Rust, the build takes disk space for as long as a command runs: about 300 MB for a small project, and more with many dependencies. Chaos does not start a build with less than 1 GB free.
- For Rust on macOS the system does not keep a memory limit for a test, so Chaos does. It looks every 50 ms and when the test ends, and a test can go over the limit for a moment before it is stopped. On macOS the limit counts the memory that the test program has used, and on Linux the memory that it has asked for, so a change that takes much memory can get another result than on Linux. When a program that the test has started goes over the limit, the change is not measured.
- For Rust, each test runs in a process of its own. When the audited file has a `static` that can change, or changes the environment or the current folder, each survivor is also tried once with all tests of its programs in one process, because a test can see what another has left behind. When only another file keeps something that way, Chaos does not do that, since it can take longer than the rest of the audit. A note then names the file and how many survivors `cargo test` may still notice.
- For Rust, what an expression makes on the way and does not give back, such as the guard of a lock, can go away a little earlier in the copy than in your code: at the end of the expression with a change in it, and not at the end of the statement. Before edition 2024, what the head of a `match` or an `if let` at the end of a function makes can go away at another moment too. A test that fails because of that is named and decides nothing.
- For Rust, some config files of cargo work in the project and not in its copy. A `runner` with a relative path that leads out of the project does not start, and a `[source]` with such a `directory` is not found. Two config files above the project that include the same file can stop the build with cargo 1.100. Each stops the audit with a message.
- For Rust, a script of a version manager that stands in front of a rustup older than 1.28 hides that version from Chaos. Such a rustup can then download a toolchain that is missing.

The limits for every language are on [Limits](../reference/limits.md).
