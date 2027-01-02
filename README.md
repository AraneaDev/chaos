# Chaos

Chaos is a mutation testing tool for Python, TypeScript, JavaScript, PHP and Rust, written in Rust. It changes one source file in small ways, for example `>` to `>=`, and runs your tests against each change. A change that no test notices is a place where your tests are weak.

It audits one file at a time, also when `chaos triage` goes through several, and runs the tests in a copy. The only files it writes in your project are `.chaos/ignored.json`, through `chaos ignore` or the same key in `chaos tui`, and `chaos.toml`, when you change your settings in `chaos tui` and say yes. Each goes through a temporary file beside it.

## Install

```text
curl -fsSL https://github.com/AraneaDev/chaos/releases/latest/download/install.sh | sh
```

That runs a script you have not read. I recommend downloading it first and reading it: it is one POSIX shell file of about 450 lines.

```text
curl -fsSLO https://github.com/AraneaDev/chaos/releases/latest/download/install.sh
less install.sh
sh install.sh
```

The installer never asks for root. It downloads the binary for your machine with `SHA256SUMS` and `SHA256SUMS.minisig`, and puts it in `~/.local/bin` only when the signature and the checksum both hold (see [The release key](#the-release-key)). Checking needs `minisign` or OpenSSL 3 on your path. Then it runs `chaos check` and hands over to `chaos setup`, which asks on your terminal before each change. Without a terminal and without `--yes`, setup changes nothing, and the installer prints the command to run it later. When setup leaves something (see [Setting up](#setting-up)), it says so and the installer still ends with 0, because Chaos is installed. Any other failure of setup is the exit code of the installer.

| Option | Meaning |
|---|---|
| `--dir DIR` | Install into `DIR` instead of `~/.local/bin` |
| `--version vX.Y.Z` | Install that release instead of the newest |
| `--yes` | Answer yes to every setup step |
| `--code-folder DIR` | The folder that holds your code, for setup's settings step |
| `--from-source` | Build Chaos with cargo instead of downloading the binary: the newest release tag `vX.Y.Z` of the source, or the one `--version` names. A local folder without a release tag is built from its HEAD, and the installer says so |
| `--source URL` | With `--from-source`: the git repository or local folder to build, instead of `https://github.com/AraneaDev/chaos` |

With `curl | sh`, options go after `sh -s --`, as in `sh -s -- --dir ~/bin`.

Chaos supports Linux and macOS, Python 3.11 to 3.15 with pytest 9, TypeScript and JavaScript with vitest 4 or 5 or jest 30 on Node 22 or newer, PHP 8.3 to 8.6 with PHPUnit 12 or 13, and Rust 1.94 or newer with `cargo test`. Other versions are refused with a message. There are binaries for Linux on x86-64 and ARM and for macOS on Apple and Intel chips; on any other machine, build from source. I have never run it on a real Mac yet, so auditing Rust is only tried on Linux. On a Mac it is not refused.

### From source

`--from-source` needs git and the Rust version in `rust-toolchain.toml`. To build a checkout yourself:

```text
cargo build --release
```

The binary is `target/release/chaos`. Put it on your path, for example with `cargo install --locked --path .`, and run `chaos setup`. A build has the release key only when `release/minisign.pub` is in the checkout. Without it, `chaos self-update` refuses to run, so update by building again.

### The release key

I sign every release on my own machine, with a key that never goes to GitHub. GitHub builds the binaries but cannot sign them. The public half is `release/minisign.pub`, and the same key is in the `install.sh` of each release and built into each binary.

So a binary or `SHA256SUMS` that was changed after I signed it, on GitHub, on a mirror or on the way to you, is refused, and so is a signature by any other key. The version comes from the signed comment, so an old release cannot be passed off as a new one, and `chaos self-update` only ever takes a newer one.

What the key does not protect against:

- A machine of mine that is broken into. Whoever has the key can sign anything, and Chaos accepts it.
- A first `install.sh` that is not mine. It comes from the same release as the binary, and the key it checks with is in the script itself. Compare its `RELEASE_KEY` line with `release/minisign.pub` in the repository before you run it. From then on the key built into the binary checks every update.
- A build from source. It checks no signature: you trust the repository and the crates that cargo downloads.

## What this machine supports

Each time Chaos starts, every command and once when `chaos mcp` starts, it checks which languages this machine can run. Python needs the first `python3` on your path to be 3.11 to 3.15: an older or a newer one counts as off. TypeScript and JavaScript need Node 22 or newer: the one that `node` in your own settings file names, else the first on your path outside any `node_modules`. PHP needs 8.3 to 8.6: the one that `php` in your own settings file names, else the first on your path outside any `vendor/bin`. Rust needs 1.94 or newer: the `cargo` that your own settings file names, else the first on your path outside the project, else the one in the folder where rustup puts it. A rustup in front of it has to be 1.28 or newer, because an older one downloads a toolchain that is missing. Each is asked `--version` once, which takes well under a second, and nothing is kept for the next start, so a Node you install later is simply found.

```text
chaos check [<folder>] [--json]
```

`chaos check` shows each language with its version and path, or why it is off and what to install or change. With a folder it also shows what an audit of a file there would use: pytest and its interpreter, vitest or jest and its Node, PHPUnit and its PHP, or cargo and the Rust of that project, or why an audit there cannot run. It runs no tests, but it does ask the project's interpreter for its versions, as an audit does. A language that is off is no failure of the check, so it exits with 0.

An audit, verify or triage of a file whose language is off stops before anything is copied or run, with a message that says why and what to do. Triage gives such a file its row with the reason and goes on with the others. A project with an interpreter of its own (a `.venv` or `venv`, an active virtual environment, or `python` in `chaos.toml`) is audited with that one, so it is not refused because the `python3` on your path is missing or too old. `--list` and `chaos ignore` run no tests, so a missing or too old interpreter does not stop them: only a language you turned off yourself does. Like every command, they still start with the host check, which asks each interpreter for its version.

To keep a language off even when it works, name it in your own settings file. `typescript` covers JavaScript too:

```toml
languages_off = ["typescript"]
```

## Setting up

```text
chaos setup [--yes] [--code-folder DIR]
```

`chaos setup` connects Chaos to the MCP clients on this machine and to your settings. It offers each step on its own, prints exactly what that step changes (the file and the entry, or the command line), and does it only when you answer yes. `--yes` answers yes to every step. Without a terminal to ask on and without `--yes` it only shows what it would offer, and changes nothing. A client that is not on this machine is not offered.

- **Claude Code**, when `claude` is on your path. When the first `chaos` on your path is this binary, it first offers the Chaos plugin, which registers the MCP server itself: this runs `claude plugin marketplace add AraneaDev/aranea-marketplace` when the marketplace `aranea` is not added yet, and then `claude plugin install chaos@aranea`. When you say no, or the install fails, it offers `claude mcp add --scope user chaos -- <full path>/chaos mcp` instead. The plugin is only in the marketplace from the first release on, so until then its install fails, says so, and the direct registration is the way in.
- **Claude Desktop**, when its folder is there (`~/Library/Application Support/Claude` on macOS, `$XDG_CONFIG_HOME/Claude` or `~/.config/Claude` on Linux), and **Cursor**, when `~/.cursor` is there. Each gets the entry `"chaos": {"command": "<full path>/chaos", "args": ["mcp"]}` under `mcpServers` in `claude_desktop_config.json` or `~/.cursor/mcp.json`. A missing file or `mcpServers` is made. Setup puts the entry in as text, after the last server and at its indent (or on the same line, in a file written on one line), so every other byte of the file stays as it was. The file as it was is also kept next to it as `.bak` (or `.bak.2` and on, so no backup you already have is replaced). A file that is not valid JSON, comments included, is never rewritten: setup says why and prints the entry for you to add by hand. An entry `chaos` that is there already is left as it is.
- **Settings**: the MCP server audits only files in the folders that `allowed_folders` names in your own settings file (`$XDG_CONFIG_HOME/chaos/config.toml`, else `~/.config/chaos/config.toml`). Setup asks for the folder that holds your code, or takes it from `--code-folder`, and adds it to the list. It refuses the same folders the settings file refuses: `/`, your home folder or a folder above it, a system temporary folder and another user's folder. Comments and every other key in the file stay as they are, with a `.bak` of the file as it was. With `--yes` and no `--code-folder` this step is skipped.

Every client but the plugin is given the full path of the binary that runs setup, with links followed, so it never depends on your path. The plugin's server runs the `chaos` it finds on the path. So when that binary's folder is not on your path, or another `chaos` comes first on it, setup says so, gives the `export PATH=...` line to add to your shell profile, and does not offer the plugin: Claude Code gets `claude mcp add` with the full path.

What setup did is recorded in `installed.json` next to the settings file, as soon as each step is done. Running setup again does not add a second entry. A record from a newer Chaos, or one that cannot be read, stops setup and uninstall with the reason, and is never overwritten.

The exit code is 0 when everything you asked for is done, or was so already. `--yes` asks for every step, and on a terminal you ask for the steps you say yes to, and for the folder of `--code-folder`. It is 2 when one of those was left: an entry `chaos` that runs something else, a file setup does not rewrite, a folder it refuses, or a command of `claude` that failed. When only the plugin could not be installed and `claude mcp add` then worked, that is 0. The text says what was left and why, and the other steps are done. It is 1 when setup could not go on. A setup that only shows what it would offer gives 0.

Running setup again looks at what is there now. What an earlier setup added and is gone is offered again. In Claude Code setup looks at the servers and plugins of your user, not at those of a project. An entry there counts as the one of this binary when it has its path, whatever its arguments are.

## Updating

```text
chaos self-update [--check]
```

Chaos never goes online by itself. `chaos self-update` is the one command that does, and only when you run it. It fetches `SHA256SUMS` and its minisign signature from the newest release on GitHub, checks the signature against [the release key](#the-release-key) built into Chaos, and reads the version from the signed comment. Only when that version is newer than yours does it download the binary for your machine, check it against the signed checksum, write it next to the old one and rename it into place. An older or equal release changes nothing, and so does any failed check: the old binary stays as it was. A `chaos mcp` that is running keeps the old binary until it is started again.

`--check` only says whether there is a newer release. A binary that a package manager installed (in `/usr/bin`, a Homebrew folder, the Nix store or a snap) is left alone: update it with that package manager. `CHAOS_RELEASE_URL` points Chaos at another folder of release files, such as a mirror. It has to be https, or http on this machine only. A build without `release/minisign.pub` has no release key, and refuses to update at all.

## Uninstalling

```text
chaos uninstall [--yes]
```

`chaos uninstall` undoes what the record says setup did, one step at a time and again only on a yes, and removes the binary last. It only takes away what it can still recognise as its own:

- A JSON entry goes only when it is still exactly what setup wrote. Then an `mcpServers` that setup made goes too when it is empty, and a file that setup made when it is `{}`. Only the text of the entry is taken out, so a file you did not touch since is byte for byte as before setup. The `.bak` files stay.
- The Claude Code server goes, with `claude mcp remove --scope user chaos`, only when `claude mcp get chaos` still shows this binary. The plugin goes with `claude plugin uninstall chaos@aranea` when it is still installed. The marketplace stays, since other plugins may come from it, and uninstall prints the command that removes it.
- The folder setup added to `allowed_folders` goes, and the key too when setup made it and it is empty now. A settings file that setup made goes when nothing is left in it.
- The binary goes last, and only when no step is left to undo, the record names it, it is still a file in that place, and no package manager owns its folder. While a step is left, because you said no or its command failed, the binary stays so that a next `chaos uninstall` can finish. A step for Claude Code stays too when `claude` is not on your path. When `claude` fails to tell whether the server or the plugin is there, uninstall prints how to remove it by hand and asks whether to go on without it, which `--yes` answers with yes.

An entry that was changed by hand since, or a file that is no longer valid JSON, is left, and the answer says which and why. Without a record, uninstall removes only the entries that still match what setup writes for this binary, and leaves your settings, the plugin and the binary, with the command for each. A step you say no to stays in the record, for the next `chaos uninstall`.

The exit codes are those of setup: 2 when something you asked for was left, such as with `--yes` an entry that was changed by hand or a file that cannot be read. On a terminal it is 2 too when uninstall could not do a step and kept it, unless you said no to another. What is gone already counts as done. So does what uninstall always leaves: the marketplace, a binary that a package manager owns, and without a record your settings, the plugin and the binary.

## Use

A day with Chaos goes in four steps. `chaos triage` finds the files whose tests miss the most, `chaos audit` shows what the tests of one of them miss, `chaos verify` checks that the tests you then add catch it, and `chaos ignore` sets aside what no test needs to catch. Each has its section below, and the MCP server offers the same four as tools.

```text
chaos audit <file> [--lines 10-40] [--diff-base COMMIT] [--strings | --no-strings] [--max-survivors N] [--time-limit SECONDS] [--fresh] [--json]
chaos audit <file> --list [--lines 10-40] [--diff-base COMMIT] [--strings | --no-strings] [--json]
chaos verify <run> [--time-limit SECONDS] [--json]
chaos ignore <run> <number>... --reason TEXT
chaos ignore <run> <number>... --remove
chaos triage [<path>...] [--diff-base COMMIT] [--max-files N] [--time-limit SECONDS] [--strings | --no-strings] [--fresh] [--json]
chaos check [<folder>] [--json]
chaos tui [<folder>] [--light] [--ascii]
```

### `chaos tui`

`chaos tui` does all of this in one screen, in a terminal of at least 60 by 16. It opens on the score of the project, the file that needs a test most, and all files, the weakest first.

![The files of a project in chaos tui](docs/tui.png)

- `enter` opens a file: what its tests miss, in plain words and by function, with the code around it and the test that would catch it. `i` ignores one with a reason, and `v` tries what was missed again after you added a test.
- The screen uses the whole terminal. A wide one has more columns: how many mistakes were tried, how many were caught, and when the file was audited. When not all files fit, the top of the screen gets smaller and the title of the list says where you are, such as `41 to 80 of 3,214`.
- Where there is room, a panel tells more of the selected file: what its tests miss, the first of those mistakes in your code, and the test to write for it. It stands beside the list from about 180 columns, and below a short list in a tall terminal.
- `/` searches: `cart price` finds every file with both words in its folder or name. `tab` goes to the next folder. `f` shows only the files with weak spots (a mistake that is missed, code that no test runs, or a possible weak spot), then only those changed since their audit, then only those without an audit. `esc` shows all files again.
- `a` audits the file you are at, `o` does it with options, and `A` audits all files in the list, one after another. What it finds shows while it runs, and you can go on in the app meanwhile. `x` stops it, and nothing of a stopped file is saved.
- `s` shows the settings of the project and your own. A change is written only after you have seen the lines that change and pressed `y`. Your comments and the order of the file stay as they are, and a file that changed in the meantime is not overwritten.
- `m` shows what this machine can run and starts `chaos setup`, which shows each file and what it adds before it asks.
- `n` shows the notes about the files, `?` lists all keys, and `q` quits.

It uses the same runs, the same `.chaos/ignored.json` and the same settings as the commands, so you can switch between them at any time. `--light` is for a light background, `--ascii` for a terminal without the special signs. `NO_COLOR` turns the colours off.

### `chaos audit`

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

- `--lines 10-40` only changes code that starts on those lines. `--lines 12` is one line.
- `--diff-base main` only changes code on the lines that changed since that commit, so you can check your own change quickly. The file is compared as it is now, changes that are not committed included, with the commit where `HEAD` left the line of `main`, or with `main` itself when they have none in common. A change is tested when any of its lines changed, so a change on the second line of a statement also tests the operator on its first. Where lines were only deleted, the line before and the line after count as changed, so removing a guard tests the code around it. A renamed file counts by its own changes, and a file that git does not track counts whole. With `--lines` as well, a change has to start on those lines too. When nothing on them can be changed, the report has no score and says `Nothing to change on the changed lines.`, or with `--lines` that no change on the changed lines starts on the asked lines, and nothing is copied, run or saved. Such a run is never complete, so it does not tell which entries of `.chaos/ignored.json` match nothing any more. In the JSON, `lines` is what `--lines` asked for and absent without it, `diff_base` the base as you gave it, and `changed_lines` the lines that changed since then: empty when none changed, and absent when the file is new since then or without a base. The text names both limits in one line, with one line as `3` and more as `3-5`, and says when the file is new.
- `--strings` also changes string literals. They are left alone by default, because most of those changes are noise. `--no-strings` leaves them alone also when `chaos.toml` says `strings = true`.
- `--max-survivors N` shows at most N places with survivors. The rest are counted. For Rust it also shows at most N patterns with values that no test uses. Changes of one kind at one place that survived are one entry.
- `--time-limit SECONDS` sets the time for the whole audit, from the start.
- `--fresh` tests every change again, also those that an earlier audit of the same code and tests measured. See below.
- `--list` only prints the mutants an audit would test: line, kind of change, the original and what it becomes. Mutants that could not be switched into the file are left out and counted, as in an audit, and those that `.chaos/ignored.json` sets aside are listed apart with their reason. How many were left out because [another change covers them](#changes-that-another-one-covers) stands at the end. Nothing is copied and no test runs. It also reads TypeScript, JavaScript, PHP and Rust files, see below. With `--json` each mutant has the bytes of the file it replaces and what goes there, and each covered change is named with the one that covers it. That text is made to go into the file as it is: it has brackets around it where the code beside it would take a part of it, as in `a || (b ?? c)`, and in TypeScript without semicolons a `;` in front where the line above would go on with it. A change that takes something out of a pattern in Rust begins at what goes, so `start` can be another place there than `line` and `column`. Also, the places that were skipped or left out have their reason.
- `--json` prints the same numbers as structured output, with the changes of an entry in `replacements` and the number of each in `numbers`. It also lists the mutants that no test reaches (`not_reached_mutants`, with number, line, function, mutator and the change), which the text only counts.

Progress goes to stderr, and only on a terminal. The exit code is 0 when the audit ran and 1 when it could not, for example when every test fails without any change. When some tests fail and others work, the audit runs and the exit code is 0. A CI job that has to notice that reads the JSON: `failing_tests` is there when tests fail without any change, and `score_note` when [possible weak spots](#possible-weak-spots) are open. Ctrl-C, SIGTERM and SIGHUP stop the audit and delete the copy. When Chaos itself is killed, on Linux the pytest that waits for jobs ends with it; a test that is running at that moment can go on until it ends. On Linux a PHPUnit that is running ends with it too. The processes of vitest and jest end within a few seconds. On Linux a cargo that is building ends too, but a build script that runs at that moment, and what it has started, can go on until it ends. The copy, and the build folder of a Rust project, stay until the next audit.

Every audit is saved as a run. The first line of the report ends with its id, and `#17` behind a change is the number of that change in the run. The JSON has the id in `run`. A run keeps `lines`, `diff_base` and `changed_lines` of its audit, so a later command can tell which part of the file it was. The runs are in your cache folder, in `chaos/runs`: the newest of each file, and those of the last 200 audits. [Limits](#limits) says what else stays, and when one goes.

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
| could not be switched | Chaos cannot put the change in the file, see below for such places | not counted |
| ignored | Set aside with `chaos ignore`, with a reason | not counted |

The score is caught divided by caught plus missed, rounded down, so 100 means nothing was missed. It counts every change by itself, also where the report shows several as one entry, but not the ones that [another change covers](#changes-that-another-one-covers). Caught is killed plus timed out. Missed is survived plus not reached by any test. Mutants that could not be switched, were not measured, were not run or are ignored are not scored, and the report counts them. A file with nothing to score has no score, and neither has one of which no change could be tried because its tests could not be started. A file that no test loads scores 0 and the report says so. A project without any test file gets a message and no report, since nothing can be said about its tests. `--list` works there too.

#### Possible weak spots

A test that fails without any change to your code can say nothing about a change. Chaos leaves it out, warns about it by name, and goes on with the others. The same happens to one that Chaos cannot use for another reason, such as a test that only passes after another one. That one is tried once more with all tests of its file, or in Rust with its whole program, and when it passes there, what it says then counts. A test file that cannot load, or that ends the process, is left out in the same way, with the reason. The audit only stops when none of the tests that use the file works, or when the project itself cannot load. In Rust all tests of a package are built together, so there it also stops when one of them does not compile.

What such a test would have noticed, nobody knows. So a change that no other test notices is a possible weak spot when a test that was left out runs that code too, when only such a test does, or when such a test failed maybe before it got there. A test that fails only now and then counts as one that was left out from the moment that Chaos sees it: what it seemed to notice has to be noticed by another test. What a test that works notices stays caught.

A test that fails only now and then can, by chance, make a change look caught. Chaos does not always see that, and then nothing names the test. Repair such tests first.

Possible weak spots are not in the score, and the score never stands alone while there are any: `score 100, 7 possible weak spots open`. So the score can go up when a test breaks, which is no progress. `score_note` says what it would be with all of them missed, and triage puts the files in that order. Each is in a list of its own under the survivors, with its place, the change, and the tests to repair first. The JSON has them in `possible_weak_spots`, how many there are in `possible`, and a sentence about it in `score_note`. Tests that fail are in `failing_tests`. All of these are absent when there is nothing to tell.

Repair the tests, and run `chaos verify` with the id of the run. Each change then turns out to be caught or missed. `chaos ignore` refuses a possible weak spot until then. A test that passes in your project and fails in the audit needs something that the copy does not have, such as `.git`.

#### What the report claims

The report only claims what was measured. The line under a place says what no test notices, and not that nothing is checked there: the tests may well catch the other changes at that place. When some test files were not tried, it says how many instead of saying "not reached by any test". When the time limit stops the audit, the report is marked partial and the score covers only what ran.

A test that is skipped reaches nothing, so what only that test would catch counts as missed. When tests were skipped in the run without a change and that can have cost something, a note says how many of how many, and names up to three of them with the reason that the test runner gives: `63 of 120 tests were skipped in the run without a change, and changes that only they would reach count as not reached, so the score can be too low: test_pdf.py::test_page (needs poppler), ...`. When every change is reached and some only survived, the note is short and names one test: `2 of 72 tests were skipped here, which can be why a change survived: test_pdf.py::test_page (needs poppler) and 1 more.` And `triage` says it once for all files together, and its JSON has `skipped_tests` with the number for each file. Install what they need and audit again, with `--fresh` when it is not a package of the project, because Chaos does not see that something on the machine has changed. Tests marked as todo are not counted. A test that is always off, such as one with `#[ignore]`, `it.skip` or `@pytest.mark.skip`, only leads to the note when a change is not reached. A `skip` mark that a hook in `conftest.py` adds counts as depending on the machine. vitest and jest do not tell `skipIf` from `skip`, so there a `skipIf` gives no note either when every change is reached. jest gives no reason. Ignored doc tests of Rust are not in the count.

In Python and PHP a skipped test can also be in a file that does not seem to load your file, for example because it starts a program. Chaos cannot know what such a test would reach, so it says that in other words, and only when a change is not reached: `1 test that does not seem to load this file was skipped. If it would reach it in another way, such as by starting a program, those changes count as not reached, so the score can be too low: test_cli.py::test_page (needs poppler).` Such a test can also have nothing to do with your file, and then the sentence means nothing. A test that is always off is not told here. For TypeScript, Chaos does not run test files that do not import your file, so it cannot tell what is skipped in them.

The note goes with the results. An audit that uses earlier results again only repeats it when a missed change among them comes from a run in which tests were skipped.

#### Changes that another one covers

Chaos leaves out a change when another one on the same line covers it. Take `if a < 5`. Where "always false" gives another answer than your code, so does `a >= 5`, and it is the same answer. A test that asks this once and catches the first catches the second, so testing both tells you nothing new. If no test catches the first, that one is in the report and names the line. On files of my own projects this takes away about 21% of the changes in PHP, 20% in TypeScript, 12% in Python and 8% in Rust. I tested nearly all changes of those files, also the ones that go, and each line that had a survivor still has one.

The report and `--list` say how many changes were left out, and `--list --json` names each one with the change that covers it. They are not in the score, so the same tests can get another score than from a Chaos that still counted them. Mostly it is a little lower: in eight real files it stayed the same or fell by 1 to 3 points. `price.py` went from 86 to 87. The other changes keep their numbers.

These can go:

- **A comparison.** Of `a < 5`, "always false" covers `a == 5`, `a > 5` and `a >= 5`, and `a <= 5` covers "always true". A change of the number by one goes when a change of the comparison already tells the same: `a <= 5` covers `a < 5 + 1`, or `a < 6` in Rust. PHP does not have this.
- **A test that is turned around.** "Always true" or "always false" covers `not a`, or `!a` in the other languages.
- **`and` and `or`, `&&` and `||`.** What makes the whole row false covers what makes one side of an `and` false. In TypeScript, JavaScript, PHP and Rust "always true" for the last side also covers "always true" for the row.

When I was not sure, the change stays:

- In a loop, and in a function that is written out inside another one or in a call, a change that turns the test around stays: `!a`, `xor`, `!=` for `==`, and `>=` for `<`. In any other function it can be left out, also when a loop calls that function. With "a%", `==` in `text.bytes().filter(|c| *c == b'%').count()` can become `!=` and the count is still 1, while "always true" and "always false" are both caught.
- `===` and `==` never cover each other, and neither do `is` and `==` in Python. Only a value of another type or another object tells those apart, so they often survive good tests.
- "Always true" and "always false" cover nothing when the test calls something that may do more than answer. Chaos knows a short list of functions that only answer, such as `len`, `count` and `Array.isArray`. An assignment, `await` or `yield` counts as doing more, and so does `in` in Python, unless what it looks in is written out there.
- A comparison that can raise an error where your code does not covers nothing. In Python an order (`<`, `<=`, `>`, `>=`) only covers something next to a number, a text or `len()`, and next to `None` it covers nothing.
- In Python a comparison outside a test keeps all its forms, because a class can return anything there, as the columns of SQLAlchemy do. A test is an `if`, a `while`, an `assert`, a conditional expression or the `if` of a comprehension.
- A change that you ignored, switched off with `mutations_off`, or that cannot be switched covers nothing. What it covered is then tested again.
- In Rust what can panic counts as doing more than answer: `v[i]`, `unwrap()` and a calculation that can overflow. So do `?`, a macro other than `matches!`, a function that is given by name, as in `any(check)`, and `contains`, unless what it looks in is written out there. What `starts_with` and `ends_with` get could be such a function, so they count too, unless it is written out there or comes from `as_str()`. Changes in a pattern cover nothing and are never covered. When a change does not compile, what it covered is tested in the same audit.

In these cases a survivor can be missed, and then its line may not be in the report:

- **One test asks the comparison more than once and only looks at a total.** Two wrong answers can then cancel out. In a loop Chaos keeps the changes that turn a test around, but not every other pair: count what is under 5 in 3 and 7, and `a > 5` counts 1 as well. It is left out, because "always false" covers it, and that one is caught. In a function that is not written out inside another one or in a call, this goes for every change outside a loop, also `!=` for `==`. It happens when your test calls that function several times and adds up the answers. It also happens when your test calls your code once, and your code calls the function several times: from a loop, by its name as in `filter(is_six)`, or from the function itself.
- **The only test of a line expects an error** from working out the test there: a call, a calculation such as a division by zero, a comparison, or reading a property. Take `if int(text):` with only a test that `"x"` raises a `ValueError`. "Always true" and "always false" raise nothing, so that test catches both. `not int(text)` still raises the error and would survive, but it is left out. In Rust a call or a calculation that can panic covers nothing, so this does not happen with those.
- **Reading a key or a property does more than answer**, such as a `defaultdict` that adds the key, `__get` in PHP, a getter in TypeScript or your own `Deref` in Rust, and a test only looks at that effect. The same goes for a comparison of your own that has an effect.
- **A method of your own has a name that Chaos trusts**, such as `is_empty` or `len` in Rust, and does more than answer.
- **A type of your own answers in a way that makes no sense**, such as a Python class or mock, or a Rust type, for which `a < b` and `a == b` are both true, or a class with `>` but no `>=`.

### Reusing earlier results

An audit uses the results of earlier ones where nothing that could change them has changed: the file, every other file that goes into the copy except `.chaos/ignored.json`, for Rust that of every package of the workspace, the settings apart from `time_limit` and `max_survivors`, the interpreter, Node, PHP or Rust and its version, the runner and its version, the installed packages, Chaos itself, and the environment variables, apart from those that differ from one terminal to the next (`TERM`, `COLUMNS` and the like). A change that was caught is used from any such run. One that survived or that no test reached is used only from a run that left no test out, did not stop early, ran every test file that could load the file, and used every vitest config above the package that lists it. A run that ran out of time counts as one that stopped early, so a triage, which gives each file a share of its time, and a later audit with more time can use each other's results. A time-out, and whatever said nothing about the tests, is tested again. A run of `--lines` or `--diff-base` helps a later audit of the whole file this way, and ignoring a change costs the others nothing. Only what it [covered](#changes-that-another-one-covers) is tested then. When everything is known, nothing is copied and no test runs. The report says how many results come from an earlier audit, with the run that measured them, and the JSON has the number of each in `reused_from`. What that run said about the tests is said again in the notes, marked as from that run: a test file that broke while collecting, one missing from `tests`, test files left out or not tried, unreliable tests, a test that was still running, and which config ran the tests. When every result is reused, `no_test_loads_file` is what those runs found. The counts `test_files_used`, `test_files_left_out` and `test_files_not_tried`, and `unreliable_tests` and `still_running`, are those of this audit's own tests, so with every result reused they are 0 or empty. `verify` never uses earlier results. A run is used again only when the project was the same before the copy and after the tests: a file that changes during the audit makes it a run that nothing reuses.

With the test of `discount(100)` added and change #22 ignored, as the sections below show, an audit of `price.py` tests the 31 changes that are left. A second audit straight after it, with nothing changed, tests none of them:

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

#### What reuse cannot see

When there is no reuse for one of the reasons below, or a run is not saved for reuse because the project changed while its tests ran, a note says so and why. There is no reuse when the copy is over 2 GB, a file in it cannot be read, a link in it leads to a folder outside the project, or a folder or package that Python or Node loads code from lies outside the project and is no installed package with a version: an editable install of another folder, a `file:` dependency, `npm link`, or a workspace package outside the allowed folders. Some places the fingerprint does not see, so an edit there is not noticed: a folder outside the project that a `conftest.py` adds to `sys.path` while the tests run, the folders in `NODE_PATH` and the global Node folders, and the content of a single file in `site-packages`, such as `sitecustomize.py`, of which only the name counts. Of the files that PHP runs before and after every script by its settings, `auto_prepend_file` and `auto_append_file`, the content counts, but not that of what they load from outside the project. What PHPUnit remembers of its last run, in its `cacheDirectory` or `.phpunit.result.cache`, is left out, so running PHPUnit yourself between two audits costs no results. An installed package edited in place, or a `file:` dependency installed as a copy, is seen by its version only, so use `--fresh` after editing one. What counts for Rust, and what does not, is under [Rust](#what-reuse-looks-at). Nor can Chaos see what the tests reach outside the files: a database, a service, or the clock. When your tests depend on one of those, use `--fresh`.

### `chaos verify`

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

### `chaos ignore`

Some changes no test can or should notice, such as a limit that the caller never reaches. `chaos ignore 9390a4 22 --reason "Amounts above 100 come in steps of 10, so 101 never occurs."` sets change #22 of that run aside for good, here the limit of `101` that verify still missed. Only a change that survived or was not reached can be ignored. The reason is one line of at most 500 characters. With a number that the run does not have, or one that was caught, nothing is written. The same change again gets the new reason, and `--remove` brings it back. What the ignored change [covered](#changes-that-another-one-covers) is tested from then on, so the next audit can report a change on that line that it did not show before.

```text
$ chaos ignore 9390a4 22 --reason "Amounts above 100 come in steps of 10, so 101 never occurs."
Ignored, written to /home/you/shop/.chaos/ignored.json:
 line 6  discount   number   100  ->  100+1   #22
          Amounts above 100 come in steps of 10, so 101 never occurs.
```

The changes are written to `.chaos/ignored.json` in the project folder, the one with `chaos.toml`. It is meant to be committed, and Chaos writes it only through `ignore`, on the command line, over MCP or in [`chaos tui`](#chaos-tui). An entry names the file, the function, the statement without its layout, the kind of change, the change itself, which of equal changes in that function it is, and the reason:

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

### `chaos triage`

`chaos triage src` audits the source files below `src`, one after another, and lists them weakest first: the lowest score first, and with equal scores the file with the most changes missed. A file that no test loads scores 0, so it stands among the first. A file with [possible weak spots](#possible-weak-spots) says so right behind its score, with the worst of them. Files without a score stand last, unless they have such spots. Each file gets the same audit as `chaos audit` would give it, with its own run, so `verify` and `ignore` work with the run of each row. A row that uses results of an earlier audit says how many, as `N reused`, and the JSON has them in `reused`. Changes that could not be measured stand behind them as `N not measured`, and in the JSON in `not_measured`. On a project with that `price.py`, a `tax.py` that no test uses and a `broken.py` with a syntax error:

```text
$ chaos triage .
Triage, weakest first: 2 files audited in 2s
tax.py     score 0    14 mutants   0 survived   14 not reached   run 945b64
price.py   score 87   32 mutants   4 survived    0 not reached   run 9af7c3
           worst: line 6  discount   boundary   amount > 100  ->  amount >= 100

Could not be audited:
  broken.py: syntax error on line 1: Expected a parameter or the end of the parameter list

Not audited: 1 file skipped as a test, fixture, configuration or generated code. Skipped folders: tests. To audit a skipped fixture, configuration, generated or hidden file anyway, name it or its folder. Tests, packages, environments and what the project leaves out stay out.

Everything about tax.py: chaos audit tax.py. After adding tests: verify 945b64
```

- A folder gives its source files. It leaves out the tests and what only serves them: test files by their names, anything in a `tests`, `test`, `__tests__`, `__mocks__`, `__fixtures__`, `fixtures` or `migrations` folder, and what `tests` in `chaos.toml` names, but not for Rust, where that names packages. It also leaves out configuration and generated code: `setup.py`, `noxfile.py`, `docs/conf.py`, `*_pb2.py`, `*.config.*`, `*.stories.*`, `*.cy.*`, `*.min.js`, `vitest.setup.*`, `jest.setup.*` and `setupTests.*`, and `.d.ts` files. For PHP also what is in a `Tests`, `Fixtures`, `Migrations` or `stubs` folder, `*.blade.php`, `*.tpl.php`, `_ide_helper*`, `rector.php`, `ecs.php` and `scoper.inc.php`. For Rust also what is in a `benches` or `examples` folder, `build.rs`, `tests.rs`, `*_test.rs`, `*_tests.rs`, a file whose `mod` is behind `#[cfg(test)]`, and packages that `cargo vendor` has put in the project. Links, hidden files and folders, `node_modules`, the `vendor` of Composer, virtual environments, what `exclude` names and what git ignores stay out too. A repository inside the folder, untracked or a submodule, is listed from its own top, so what it ignores, such as its build output, stays out as well, also when the folder is not in git. Every file that is skipped this way is counted in the notes by kind, with the first five skipped folders by name, and a folder that cannot be listed is named there. Name a skipped fixture, configuration, generated or hidden file, or its folder, to audit it anyway; tests, packages, environments and what the project leaves out stay out. Below a folder you name, only the parts below it are judged, and a file you name goes to the audit as it is, which still refuses a test file. Files of more than one project can be in one triage.
- `--diff-base main` takes only the files below the paths that changed since `main`, and audits each on its changed lines, as `chaos audit --diff-base` does. Without a path it takes the folder Chaos runs in. With neither a path nor `--diff-base`, triage asks for one of them.
- `--max-files N` audits at most N files, 25 by default: those with the most changes. The files are audited in that order too, most changes first, so a cut by the time keeps the same files as this one. The others are named in `left_out`, and the text says how many.
- `--time-limit SECONDS` is for the whole triage, an hour by default. Each file gets an equal share of the time that is left, and at most the `time_limit` of its project. The first Rust file of a workspace gets up to half of the time that is left, because it waits for the build of all dependencies. What a file does not use goes to the files after it. Each file gets at least 10 seconds while that much is left, so a short limit audits the first files instead of none. When less than 10 seconds is left, the files that are left are not run. The files that are not reached are named in `not_run`, with the reason in `not_run_reason`, and the result is partial.
- A file that cannot be audited, such as one with a syntax error, one whose tests all fail without any change, or one that is deleted while the triage runs, is told with its reason, and the others go on. Files that failed for the same reason are told once. When every file failed, the exit code is 1. An error that concerns the whole project, such as a broken `.chaos/ignored.json` or a file outside the allowed folders, stops the triage with exit code 1. When it comes after the first file, the rows so far are still printed, the error is in `error`, the files that are left are in `not_run`, and the result is partial.
- Ctrl-C stops the audit that is running and deletes its copy, and the triage reports what it has, as partial, with exit code 0.
- After a triage of a whole project without `--diff-base`, in which no file was left out or not reached, the notes name the entries of `.chaos/ignored.json` for files that no longer exist. They stay in the file until you remove them.
- Progress counts the mutants of every chosen file: `file 3 of 12, 40 of 62 mutants done`. Over MCP the start of each file is a step of its own, so the number sent grows with each message, as MCP asks, and the next file is told as soon as it starts: the number is the mutants done plus the files started before, out of the mutants plus the files less one. Stopping also works while Chaos still looks for the files and counts their mutants.

## MCP server

`chaos mcp` offers the four commands and `check` as MCP tools over stdin and stdout, so an AI agent can run the same loop. `chaos setup` adds it to the clients it finds. To add it yourself, give the full path of the binary, or `chaos` when it is on the path your client runs with. In Claude Code:

```text
claude mcp add chaos -- chaos mcp
```

Other clients take the same command in their config:

```json
{ "mcpServers": { "chaos": { "command": "chaos", "args": ["mcp"] } } }
```

The server runs in the folder your client starts it in, and a relative `file` is resolved from there. The allowed folders are the same as for `chaos audit`: without `allowed_folders` in your settings file, only the git root of that folder, or the folder itself outside git.

There are five tools, `audit`, `verify`, `ignore`, `triage` and `check`. The inputs of `audit` use the same limits as the command line:

| Input | Meaning |
|---|---|
| `file` | The Python, TypeScript, JavaScript, PHP or Rust file to audit. Required. |
| `lines` | `{"start": 10, "end": 40}`. Both start at 1, and `end` is not before `start`. |
| `diffBase` | A commit, such as `"main"`: only the lines that changed since then, as `--diff-base`. |
| `strings` | Also change string literals. |
| `maxSurvivors` | Show at most this many places with survivors, and for Rust at most as many patterns with values that no test uses. |
| `timeLimit` | Seconds for the whole audit, 1 to 86400. |
| `fresh` | Test every change again, as `--fresh`. |

`verify` takes `runId`, the id from the first line of the audit, and optionally `timeLimit`.

`triage` takes `paths`, a list of files and folders, or `diffBase`, or both, and optionally `maxFiles` (25), `timeLimit` (3600 seconds for the whole triage), `strings` and `fresh`, as the command line does. Its result has `files`, the rows weakest first, each with its `run`, and `failed`, `not_run`, `not_run_reason`, `left_out`, `nothing_to_change` and `error`. With an error after the first file the call is a tool error that still carries this result.

`ignore` takes `runId`, the numbers of the changes in `mutants`, and either `reason` or `remove: true`. It waits for its turn like an audit, so an audit never reads `.chaos/ignored.json` while it is written.

`check` takes an optional `folder` and answers what `chaos check --json` prints. The machine is checked once, when the server starts, and the server writes the result to stderr. Every audit of that server goes by it, so restart the server after you install Python, Node, PHP or Rust.

Inputs that are left out come from the project's `chaos.toml`, else the defaults: no string changes, 20 places with survivors, 900 seconds. Unknown inputs are refused with a message that names them. The result is the same text as the command line, plus the same numbers as structured data. An audit that cannot run comes back as a tool error with its message.

- Calls run one after the other. A call that waits for another one does not use up its `timeLimit` while it waits.
- Progress is sent when the client asks for it with a progress token, at most four times a second.
- Cancelling a call stops the tests and deletes the copy. So do SIGINT, SIGTERM and SIGHUP, and then the server exits. When the client closes stdin, the call that runs stops at once, without waiting for an answer that nobody would read, and the server exits once its tests have ended and its copy is gone. So a script that talks to the server keeps stdin open until it has every answer it waits for: piping in the requests and closing stdin stops the call before it answers.
- stdout only carries MCP messages. Anything else goes to stderr.

## The Claude Code plugin

This repository is also a Claude Code plugin: `.claude-plugin/plugin.json`, `.mcp.json` and one skill in `skills/chaos`. The plugin registers the MCP server as `chaos mcp`, by name, since a plugin cannot know where the binary is. So Claude Code must find `chaos` on its path: `install.sh` puts it in `~/.local/bin`, and `chaos setup` says when that folder is not on your path.

The skill teaches an agent the loop of the tools: `triage` to find the weakest files, `audit` on one of them, tests for what survived or was not reached, `verify` on the run, `ignore` with a reason for what no test should catch, and an `audit` with `diffBase` on its own change before it says the work is done. It also says what not to do: weaken or delete tests to raise a score, ignore a change without a reason, or change the code under test when it was not wrong.

## What is stored where

| Where | What | Written by |
|---|---|---|
| `.chaos/ignored.json` in the project folder | The changes set aside, with their reasons. Meant to be committed. | `chaos ignore`, `chaos tui` |
| `chaos.toml` in the project root | The settings of the project, see below | you, or `chaos tui` after you say yes |
| `$XDG_CONFIG_HOME/chaos/config.toml`, else `~/.config/chaos/config.toml` | Your own settings: the allowed folders, project commands, Node, PHP and cargo, see [What is copied](#what-is-copied) | you, `chaos setup`, or `chaos tui` after you say yes |
| `chaos/runs` in `$XDG_CACHE_HOME`, else `~/.cache` | One file per run, readable only by you: the changes with their numbers and results, and the fingerprint that reuse compares. `verify` and `ignore` read them. The newest of each file and the last 200, or fewer when they take more than 2 GB together. `index-2.jsonl` has the start of each, so that they are found quickly. | every audit, unless its report says why it has no run |
| `chaos/sandboxes` in the same cache folder | The copies of the project in which the tests run, deleted at the end of each audit, or at the next audit after one was killed | every audit and `verify` |
| `chaos/builds` in the same cache folder | For Rust, what cargo builds: one folder for each command and workspace, readable only by you, deleted at the end of the command, or by the next audit after one was killed | every audit, `verify` and triage of a Rust file that builds |
| `chaos/locks` in the same cache folder | One empty lock file for each project, so that two `chaos ignore` at once do not overwrite each other | `chaos ignore` |
| `.chaos/.ignored.json.new` in the project folder | The new `ignored.json` for a moment, until it replaces the old one | `chaos ignore` |
| `chaos` in `~/.local/bin`, or the folder you chose | The binary | `install.sh`, `chaos self-update` |
| `installed.json` next to your settings file | What setup did, so uninstall can undo it | `chaos setup`, `chaos uninstall` |
| The client configurations and your settings file, with a `.bak` of each beside it | The entries described in [Setting up](#setting-up) | `chaos setup`, `chaos uninstall` |

Nothing else is written, apart from what the Claude Code commands of setup write themselves. Deleting `chaos/runs` loses the runs, so `verify` and `ignore` no longer know their ids, and the next audit tests everything again.

## Settings

Put a `chaos.toml` in the project root. Every key is optional.

| Key | Meaning | Default |
|---|---|---|
| `exclude` | Paths that are not copied and not used as tests | none |
| `tests` | Test files and folders to run, instead of choosing the test files that lead to the audited file. Patterns such as `tests/test_*.py` work for Python and PHP only. For Rust: test programs such as `tests/it.rs`, and folders of packages, see [Which tests of a Rust project run](#which-tests-of-a-rust-project-run) | chosen from imports; for Rust all that `cargo test` runs in the package |
| `strings` | Change string literals | `false` |
| `mutations_off` | Kinds of change to skip, such as `"number"` or `"call"` | none |
| `time_limit` | Seconds for the whole audit, 1 to 86400 | 900 |
| `workers` | Only for Rust: at most how many tests of one change run side by side, and how many compilers during the build. Chaos can use fewer, and then the report says why. For Python, TypeScript, JavaScript and PHP it does nothing, because changes are tested one at a time. When it is above 1 for such a file, the report gives that reason, and a triage gives it once | for Rust chosen from free memory, cores and what the tests need |
| `memory_limit` | Only for Rust: megabytes that all workers together may use, which limits how many there are. One test never gets more than this either | none |
| `max_survivors` | How many places with survivors are shown. For Rust also how many patterns with values that no test uses, which is a list of its own | 20 |
| `runner` | The test runner: `"pytest"`, `"phpunit"`, or `"vitest"` or `"jest"` for TypeScript and JavaScript. A name of another language is ignored | found in the project |
| `runner_config` | The config file of vitest, jest or PHPUnit, relative to `chaos.toml` and inside what is copied | the one of the `test` script or of the vitest workspace; for PHPUnit the one it finds itself |
| `features` | For Rust: a list of features to build with besides the default ones, such as `["serde"]`, or `"all"` | the default ones |
| `python` | The interpreter that runs the tests | see below |

The kinds of change are `condition`, `equality`, `boundary`, `logic`, `return`, `block`, `loop`, `exception`, `arithmetic`, `sign`, `call`, `decorator`, `assignment`, `branch`, `boolean`, `number`, `collection` and `string`. For TypeScript there are also `chain` and `regex`, and for PHP those and `cast`, `unwrap` and `match`. Rust has `unwrap` and `match` too, and no `exception`, `decorator` or `branch`.

`boundary` and `equality` put each of the other seven in the place of one of `<`, `<=`, `>`, `>=`, `==`, `!=`, `is` and `is not`, in a chained comparison one operator at a time. `boundary` does so for `<`, `<=`, `>` and `>=`, `equality` for the rest. These survive when no test uses the one value that tells them apart:

| Original | Becomes | Needs a test where |
|---|---|---|
| `a < b`, `a >= b` | `a <= b`, `a > b` | `a` is exactly `b` |
| `a < b`, `a >= b` | `a != b`, `a == b` | `a` is above `b` |
| `a <= b`, `a > b` | `a < b`, `a >= b` | `a` is exactly `b` |
| `a <= b`, `a > b` | `a == b`, `a != b` | `a` is below `b` |
| `a == b`, `a != b` | `a >= b`, `a < b` | `a` is above `b` |
| `a == b`, `a != b` | `a <= b`, `a > b` | `a` is below `b` |
| `a == b`, `a != b` | `a is b`, `a is not b` | `a` equals `b` and is another object |

In front of `None` there are three: `x is None` and `x == None` both become `x is not None`, `x != None` and `x < None`. `None` has no order, so `<` raises a `TypeError` that the code around may catch, unless the class of `x` has a `<` of its own. `x is None` does not become `x == None`, which is the same for nearly every `x`. Nothing becomes `is` in front of a number, where the answer is up to Python. Behind `None`, as in `None is x`, and in front of a `None` or a number in brackets, as in `x is (None)`, all seven are made. The last row can also survive in front of a short text, for the same reason: Python often keeps equal texts as one object, and then no test can tell. `equality` also turns `in` and `not in` into each other.

`condition` makes a test always true, always false, and turns it around with a `not` in front. The `not` goes where it would be typed, so `a and b` becomes `not a and b`. It is left out where another change does exactly the same: `equality` already turns `is` and `in` around, and `logic` takes a `not` away. In front of `a == b` it is made, because a class can have a `!=` that is not the opposite of its `==`. The test of a `while` is never made always true. A guard in a `match` only gets the `not`, also in front of a constant, because `branch` already makes its `case` never match.

`number` adds one to a number and takes one off it, two separate changes, so `0` becomes `1` and `-1`, wherever it is code that runs. Numbers in type annotations, in a `Literal[...]` and in the value of a `TypeAlias` are types and are left alone; numbers in a `match` pattern cannot be switched there and are listed as skipped. A number that is a statement by itself is left alone too. Where a number only counts as true or false, only a change that turns it is made: a `0` becomes `1`, a `1` becomes `0`, and any other number, such as the one in `not 4`, is left alone. When the other number would make the whole test of an `if` always true or always false, as in `if 1` or `if not 0`, it is left alone too, because `condition` already does that, unless `condition` is switched off. The test of a `while` is only made false by `condition`, so there a number that would make it always true is changed. A float so large that one more or one less is rounded away, such as `1e20`, is left alone as well. A number below 1 in front of `**` gets a third change: `0.5 ** n` also becomes `-0.5 ** n`, which is the power below zero.

`loop` makes a `for` loop run zero times, as if it went over `[]`. An `async for` cannot go over `[]`, so it gets two changes: `no items`, with which it runs zero times, and `[]` itself, which raises a `TypeError` that the code around may catch. Comprehensions and loops over an empty `[]` or `()` are left alone, except an `async for` over `()`, which gets `[]` because its `TypeError` names the other type.

`decorator` leaves out one decorator at a time, every one of them. Much can seem to depend on a decorator that no test notices: without `@staticmethod` a call on the class still works, without `@property` `if cart.empty` is always true, and `@functools.wraps` only keeps a name. `@override`, `@final` and `@overload` do nothing when the code runs, so those always survive where a test reaches them. Switch `decorator` off if that bothers you. Where the file no longer loads without a decorator, such as a `@property` that has a `.setter`, the change counts as caught.

`exception` makes an `except` stop catching its type: `except ValueError:` then catches only a private class of Chaos that nothing raises, so the handler never runs. In a tuple, one type at a time is taken out, and all of them when the tuple has brackets of its own around it, as in `except ((A, B))`. A bare `except:` is left alone, and so is a type in a tuple that another one there surely covers: anything next to `BaseException`, and a built-in type such as `ValueError` next to `Exception`. A name that the file binds itself, or that comes from another module, is not taken for a built-in.

`arithmetic` puts each of the other eleven in the place of one of `+`, `-`, `*`, `/`, `//`, `%`, `**`, `>>`, `<<`, `|`, `&` and `^`, as if it were typed over it. An operator that binds looser or tighter can then take other operands, as in `a + b * c` to `a + b - c`; one of the eleven is also made with the operands the original had, as in `a / b ** c` to `a / (b * c)`. After a text, `%` fills in values, and most of the eleven then raise a `TypeError` that the code around may catch. A `|` between built-in types and `None`, such as `int | None`, makes a type and is left alone. With any other name, as in `Text | None`, Chaos cannot tell and changes the `|`. `+=` and the like belong to `assignment`. A power can ask for more memory or time than there is, and is then stopped as any other mutant is.

`sign` turns each of `-x`, `+x` and `~x` into the other two, into `not x` and into `x`. Before a number it leaves out what `number` already does, such as `~5`, which is `-(5 + 1)`, and what changes nothing, such as `+5` to `5`. In front of other operators `not` also takes all that follows, as it does when it is typed there: `-a * b` becomes `(not a) * b` and `not a * b`. Behind `is` it gives another operator: `a is -b` becomes `a is not b`.

`collection` empties a list, a dict or a set. A dict made of one other dict, `{**a}`, also becomes `{*a}`, the set of its keys, and `{+a}` and `{-a}`, which raise a `TypeError` that the code around may catch.

Left out altogether:

- Annotations, `Literal[...]`, the value of a `TypeAlias` and what stands under `if TYPE_CHECKING:` are types, not code that runs. So are the `*` and `/` in a signature and a `|` between built-in types. The `if TYPE_CHECKING:` itself gets a `not`, because then other code runs.
- A `print`, a `warnings.warn` and a call on a logger are never left out by `call`, and their texts are never changed. What they work out is changed like any other code. The same holds for the names in `__all__`.
- Places that cannot hold a switch: `match` patterns, `{x=}` fields of f-strings, template strings, `break` and `continue` in a `finally` block, and code nested too deeply for Python. The report counts them as skipped. All changes share one copy of the file, so before any test runs Chaos has your Python compile that copy, and a change it does not take is skipped as well. That is a fault of Chaos, so the report names it: `its change is not valid Python here`.

`logic` also swaps `any` and `all`, and `min` and `max`, when they are the built-ins and not a name the file defines itself. In a chain of three or more it changes each `and` or `or` by itself and all of them at once. It does so as if typed, so `a and b or c` becomes `a or b or c`. `branch` also turns `continue` and `break` into each other, except in a `finally` block.

Every change that cosmic-ray 8.9 makes by default, Chaos makes too, except:

- the places above that are left out;
- changes that no program can notice, such as 5 to 6 in `if 5`, also for a class that gives operators a meaning of its own;
- changes in a test that [another change on the same line covers](#changes-that-another-one-covers).

VariableReplacer and VariableInserter are no part of that: they only run for a name that you configure. `bench/cosmic_ray_gaps.py` checks all this for any file and prints what is missing. A covered change only counts as such when the change that covers it is really made on that line.

### TypeScript and JavaScript

Chaos tests changes in TypeScript and JavaScript with the vitest 4 or 5 or the jest 30 in the `node_modules` of the project. A project with Yarn Plug'n'Play has no such folder and is refused. Chaos does not check types, so a change that the compiler would refuse is tested like any other. It reads `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs` and `.cjs`, and no `.d.ts` files, which hold only types. The project folder is the nearest one with a `package.json`, else as for Python. The kinds of change have the same names as for Python:

| Kind | Change |
|---|---|
| `arithmetic` | Each of `+`, `-`, `*`, `/`, `%` and `**` into the others, and each of `&`, `\|`, `^`, `<<`, `>>` and `>>>` into the others. The operands stay the same, with brackets where the new operator needs them. A `+` next to a text is left alone. |
| `assignment` | The same for `+=` and the like, `&&=`, `\|\|=` and `??=` into each other, and `++` into `--` and back. A `+=` of a text is left alone. |
| `boundary`, `equality` | Each of `<`, `<=`, `>`, `>=`, `==`, `!=`, `===` and `!==` into the others. Next to a number, a text or a boolean, comparing with and without the type mostly says the same, so only one of the two is made. Next to `null` and `undefined` nothing becomes an order. |
| `logic` | `&&`, `\|\|` and `??` into each other, one operator of a chain at a time, and `!a` into `a`. Methods into their counterpart: `some` and `every`, `min` and `max`, `startsWith` and `endsWith`, `trimStart` and `trimEnd`, the ones for upper and lower case, and pairs of `Date` setters. |
| `condition` | Every test, comparison and `&&`, `\|\|` or `??` into `true` and `false`. The test of a loop never becomes `true`, and `for (;;)` becomes `for (;false;)`. A `!` goes in front of a test, of `in` and `instanceof`, of a row of `&&` or `\|\|`, of each side of it and of all sides at once, but not where another change does the same, as `!==` does for `===`. Where nothing uses the value of a row, as in the statement `ready && start();`, no `!` goes in front of the whole row or of its last side. |
| `boolean`, `number` | As for Python. |
| `sign` | Each of `-a`, `+a` and `~a` into the other two and into `a`. |
| `return` | A returned value into `undefined`, also in `() => a`. Such a function with parameters or an `async` also becomes `() => undefined` as a whole. |
| `call` | A statement that is only a call, or `throw new A()`, goes away. Any other call becomes `undefined`, except `super()` and `import()`. `trim`, `slice`, `sort`, `reverse`, `filter`, `charAt`, `substr` and `substring` are also replaced by what they are called on. |
| `block` | Every block with code becomes `{}`, except a constructor that has to call `super` first. |
| `branch` | A `case` loses its statements, and `break` and `continue` into each other in a loop. |
| `collection` | `[a]` into `[]`, `{ a }` into `{}`, `[]` into an array with one text, and `Array(...)` with its arguments taken away or, without any, one put in. |
| `chain` | `a?.b`, `a?.[b]` and `a?.()` without the `?.`. `(a?.b)?.c` becomes both `(a?.b).c` and `a?.b.c`. |
| `regex` | In a literal and in the text given to `RegExp`: an anchor or a quantifier goes away (an anchor that is an alternative by itself also goes with its alternative), a class, `\d`, `\w`, `\s`, `\b`, `\v` or `\p{..}` is negated and back, and a look ahead or behind into its opposite. |
| `string` | A text or template into an empty one, and an empty one into a filled one, also when it names a method or an `accessor` of a class. Off by default, as for Python. |

Some changes are left out of a test run, each with its reason, because a build tool reads that code before it runs: the arguments of `import.meta.glob`, of `new URL(.., import.meta.url)` and of a worker made with one, and `vi.mock`, `vi.hoisted` and `jest.mock` with what is in them. The same goes for a `case` that only declares functions or classes, since nothing in it can be skipped, and for one with a class that runs code while it is made.

`bench/stryker_gaps.py` compares this with the changes that Stryker 10.2 makes to any file and prints what is missing. A change that [another one covers](#changes-that-another-one-covers) is not missing, as long as that other one is made. Where Chaos fills an empty text or array, it uses another text than Stryker of the same length and with the same spaces, which does not count as missing. `bench/random_typescript.py` writes files with odd code to try it on.

An emptied block or `case` still declares its names. So where the code after it uses a `var` from that block, it finds `undefined` and not an error, and a name from an emptied `case` hides one with the same name outside the `switch`. Such a change can survive where the same edit by hand would fail.

Types, imports, `declare`, overloads and the names of decorators are never changed, since they are no code that runs or only say what is used. Enums are left alone too, because TypeScript does not allow a value that is worked out later in every one of them. A text that is a key in an object or the name of a field, an attribute of a JSX element, a directive, or what `require` or `Symbol` is called with is left alone too.

How the tests for a file are found: the first run takes the test files whose imports lead to the changed file. The source does not always tell, for example when a test starts a program or asks a server. So test files that have something like that in their source run once too, and when at most 100 others are left, those do as well. Only test files that used the changed file are run again for the changes. With more than 100 others a note names the first ten that did not run. If one of them matters, name the test files in the `tests` setting: then exactly those run, all of them.

Changes are tested one at a time, whatever `workers` says. A change is caught as soon as one test fails. It survives only when every test passes of each file that has reached it.

With vitest and Node 22.10 or later, Chaos keeps what Node compiles of vitest and of your packages in its own temporary folder until the audit is over. You set nothing for this. When you have set such a folder yourself, or turned it off, Chaos leaves that alone. It also does not do this when a source file of the project has the text `CompileCache` or `COMPILE_CACHE`, because that code would find the cache on already. The same goes when a folder of the project other than `node_modules` has a link to a folder outside the project, or when there are too many files to look through quickly. Packages from elsewhere in `node_modules` are not looked at. A test of one that uses `module.getCompileCacheDir()` or `module.enableCompileCache()` in the process of the tests can see the folder of Chaos.

A test can start a program or a worker thread that loads the changed file itself. It learns from the environment which change is switched on. In these cases Chaos does not notice what happens there, so a change can look as if no test notices or reaches it:

- The test gives the program an environment of its own without `CHAOS_MUTANT` (so `env: {}`, and not `{ ...process.env, .. }`). It then runs the original code.
- The program may not read or write files in the cache folder, as with `node --permission`. Without reading it runs the original code, and without writing it cannot tell what it reached.
- The test reads the changed file and runs its text in a new context with `vm.runInNewContext` and the like. That runs the original code, unless the context gets `process`. A note names test files that look like it.

### PHP

Chaos audits a `.php` file with PHP 8.3 to 8.6 and the PHPUnit 12 or 13 that Composer has installed in the `vendor` folder of the project. PHPUnit 13 needs PHP 8.4 or newer. When there is no `vendor` yet, run `composer install` first. You install nothing else, in the project or in PHP: Chaos needs no Xdebug or PCOV. `chaos check` tells which PHP and, for a folder, which PHPUnit it finds, or why it finds none. Then an audit goes as for the other languages:

```text
chaos audit src/Price.php
```

A larger audit is often faster when your PHP has opcache. Chaos then keeps the compiled code of the project in its own temporary folder until the audit is over, but only when your tests do the same with it as without. Your own opcache and its settings are not used, and you set nothing for this.

A project with Pest or Codeception installed is refused, also when all of its own tests are plain PHPUnit, because PHPUnit alone would pass over the tests of the other two without a word. When your tests do not need the package, the message says how to remove it.

The settings in your PHPUnit config are kept: a change counts as caught when PHPUnit itself would not accept the run. So a change that only makes a test risky is caught with `failOnRisky` and survives without it. A deprecation or notice that is there without any change does not count, also when your config does not accept it, and a note names it.

The kinds of change have the same names as for Python and TypeScript:

| Kind | Change |
|---|---|
| `arithmetic` | Each of `+`, `-`, `*`, `/`, `%` and `**` into the others, and each of `&`, `\|`, `^`, `<<` and `>>` into the others, with brackets where the new operator needs them. A `+` next to an array is left alone. `round`, `floor` and `ceil` into each other. `bcadd` and the like into the same with plain numbers. |
| `assignment` | The same for `+=` and the like, which also become `=`. `??=` and `.=` into `=`, and `++` into `--` and back. |
| `boundary`, `equality` | Each of `<`, `<=`, `>`, `>=`, `==`, `!=`, `===` and `!==` into the others, with the same exceptions as for TypeScript. `$a <=> $b` into `$b <=> $a`, unless the result is only compared with 0 for being the same. `$a == 1` also becomes `$a = 1`. |
| `logic` | `&&`, `\|\|`, `and`, `or` and `xor` into each other, one operator of a chain at a time. `$a ?? $b` into `$a`, into `$b` and into `$b ?? $a`, the last one not where `$b` is a constant or never null. In an `empty` it does not become a variable, item or property alone, because PHP says nothing of a missing one there. `!$a` into `$a`. `array_any` and `array_all`, and `min` and `max`, into each other. |
| `condition` | Every test, comparison, `instanceof` and `&&`, `\|\|`, `and`, `or` or `xor` into `true` and `false`, and so do `array_any` and `array_all`. The test of a loop never becomes `true`. A `!` goes in front of a test, of `instanceof`, of a row of `&&` or `\|\|`, of each side of it and of all sides at once, but not where another change does the same, as `!==` does for `===`. `$a ?: $b` into `$a`, into `$b` and into `$a ? $b : $a`. What a call or an assignment in a condition does still happens. A row of `&&` or `\|\|` that is a statement, such as `$a->save() \|\| $b->fail();`, becomes its left side, or `false` when that side does nothing. |
| `boolean`, `number` | As for Python, and `1.0` into `0.0` and back. |
| `sign` | Each of `-$a`, `+$a` and `~$a` into the other two and into `$a`. A number that a function gives back is negated. |
| `return` | A returned value into `null` when the type of the function allows that or when there is none, else into `0`, `0.0`, `''`, `false` or `[]`. An `''` at the end of a function of type `string` becomes a filled text. A function that can only give back an object or never comes back gets no such change. A `return` also goes away where other code can run after it, as in a loop, and in a function with a type when its value has no other change and code follows in the source. What a returned value does besides that, such as a call in it, still happens. A generator that has its only `yield` in a returned value gets `yield from []`, which gives nothing. |
| `call` | A statement that is only a call or a `throw` goes away, also with `@` or `(void)` in front of it. A `throw` or `clone` elsewhere becomes what stands behind it. |
| `block` | The body of a function, method or closure becomes `{}` when its type allows that. |
| `loop` | `foreach` goes over `[]`, and `break` and `continue` into each other in a loop. |
| `branch` | A `case` and a `finally` lose their statements. What is in a `finally` also runs only when the `try` ends by itself. A `case` that shares its statements with another one never matches. |
| `exception` | A `catch` throws again what it caught, when its `try` has several. One with several types leaves each of them out. |
| `match` | A condition of an arm never matches, and the `default` arm throws an `\UnhandledMatchError`. |
| `collection` | An array into `[]` and into its first item only, and without its first and without its last one. `...$a` in an array goes away, becomes `$a`, or gives only its first item. `$a . $b` into `$a`, `$b` and `$b . $a`. `yield $k => $v` into `yield $v`. `=>` becomes `>` in a `yield`, and in an array when a property or a method is on one side of it. A variable that a function of type `array` gives back keeps only its first item. |
| `chain` | `$a?->b` and `$a?->b()` without the question mark. |
| `cast` | `(int) $a` and the other casts into `$a`. |
| `unwrap` | Functions such as `trim`, `strtolower`, `array_map` and `array_merge` become what they work on. `array_find`, `array_find_key`, `array_first` and `array_last` become `null`. `mb_strlen` and the like become the function that counts bytes. |
| `regex` | In a pattern that is written out in a call of a `preg_` function: the same changes as for TypeScript, and each flag goes away. `preg_quote($a)` into `$a`, and a `preg_match` that finds nothing. |
| `string` | A text into an empty one, and an empty one into a filled one. Off by default, as for Python. |

A function counts only when it is the one of PHP: written with a `\` in front, or without a namespace when the file does not declare or import another one with that name.

What is left alone:

- Constants, the default values of properties and parameters, the arguments of attributes, the cases of an enum and the first value of a `static` variable. PHP works them out before a change can be switched on. The list names those of parameters, attributes of functions and `static` variables as skipped.
- The visibility of methods, because a declaration cannot hold a switch. Each `public` or `protected` method that could be narrower is skipped and counted. Chaos reads one file, so that count can include a method that a parent class declares.

`bench/infection_gaps.py` compares this with the changes that Infection 0.35.8 makes to any file and prints what is missing. A change that [another one covers](#changes-that-another-one-covers) is not missing, as long as that other one is made. It loads the classes of the file as Infection does, so only run it on code that you trust.

#### Which tests run

The test files are those of the test suites in your PHPUnit config, which is the `phpunit.xml`, `phpunit.dist.xml` or `phpunit.xml.dist` in the folder where the tests run. To use another one, name it in `runner_config`. Without test suites every file whose name ends in `Test.php` or `.phpt` is one. Chaos reads all PHP files of the project for the names of the classes they declare and use, and for the paths in them, and runs the test files that lead to the audited file, the closest first. The others only run when there is a change that none of these reach, and the report says how many were not tried. With `tests` in `chaos.toml` exactly the files you name run. The attribute `groups` of a `<directory>` or `<file>` in that config counts only for groups that `<exclude>` names. With `<include>`, Chaos runs only the tests that name the group themselves. After that first run, each change gets a new PHPUnit process with the tests that reach it.

The project folder is the nearest one with a `composer.json`, and `chaos.toml` stands there. Without a `composer.json` a PHP file is refused, since Chaos needs one to find PHPUnit. In a repository with several packages, the tests run from the nearest folder above the file that has PHPUnit in its `vendor`, or that has a PHPUnit config of its own while a folder above it has PHPUnit. So a package with its own `phpunit.xml` is tested with its own tests only, and a package without one with the tests of the folder that has PHPUnit.

A package that Composer has linked into `vendor` from a folder in the same repository, as it does for a path repository, is audited in its own folder, and the tests use the copy of it. A package that is linked from outside what Chaos copies has to be copied too. So its folder must be in `allowed_folders`, or the project is refused with a message that gives the line to set. The report names what was copied that way.

#### When a change is not measured

A change is reported as not measured, and does not count for the score, when the tests that reach it give no answer that Chaos can rely on. The report counts these changes by their reason. In PHP it is mostly one of these:

- **A test needs others.** Chaos runs only the tests that reach a change. A test that passes only after another one, because that one has filled something or left it behind, is tried again with its whole file. When it still fails, or needs a test in another file, it cannot say anything about the change, and the report names it as unreliable. The change is then a [possible weak spot](#possible-weak-spots), unless another test notices it. Let the test make what it needs in `setUp`, or name the test it needs with `#[Depends]`, which Chaos follows.
- **A test does something else from run to run.** It skips itself now and then, or only sometimes reaches the change. The report names such a test. When it catches a change, that counts. When it does not, nobody knows whether it would have the next time. Give random input a fixed seed, and do not let the test depend on the clock, a server or a lock.
- **A test starts PHP with an environment of its own.** That process then does not know which change is switched on. Give it the variables of the test as well, such as `[...getenv(), 'APP_ENV' => 'test']`.

### Rust

Chaos audits a `.rs` file with the Rust that the project itself uses, from 1.94 on, in the editions 2018, 2021 and 2024. It follows `rust-toolchain.toml`, an override of rustup and `RUSTUP_TOOLCHAIN`. I test it with Rust 1.94.1 and 1.100.1, on Linux only. You install nothing else, in the project or in Rust, and Chaos adds nothing to `Cargo.toml` or `Cargo.lock`. An audit goes as for the other languages:

```text
chaos audit src/price.rs
```

Chaos never downloads anything here. When the toolchain of the project or a crate is not on this machine, it stops and says which one. Run `rustup toolchain install` or `cargo fetch` in the project, and start again. A toolchain that `rust-toolchain.toml` names by its `path` is a program that the project chose, so it needs `allow_project_commands = true` in your own settings file. A project that sets a `rustc-workspace-wrapper` is refused, because Chaos needs that place itself. A `rustc-wrapper` such as `sccache` is not used during an audit.

All changes go into one build, each behind a switch, and each run of a test turns one of them on. So every audit and every `verify` with something left to test starts with a build of the project and all of its dependencies, which can take minutes. What is built belongs to that one command and is removed at its end, and the build needs at least 1 GB of free disk space. After the build a change costs only the time of its tests. An audit that can reuse all of its results builds nothing. When changes keep the project from compiling, Chaos takes them out and builds again. The build may take half of the time limit. Only a triage shares something between files: it builds the dependencies once for all files of a workspace. Packages in the project itself are built again for each file, so a triage of a large workspace takes longer.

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

#### Which tests of a Rust project run

Chaos runs what `cargo test` runs for the package of the file: the unit tests of its library and its programs, the programs in `tests/`, the examples and benchmarks with `test = true`, and last the doc tests. What needs a feature that is off is passed over, as `cargo test` does, and a note names it. Tests with `#[ignore]` stay ignored. A test program with `harness = false` counts as one test. First each test runs once without a change, in a process of its own, which tells which changes it reaches. After that each change gets only the tests that reach it, the quickest first, up to the first one that notices it. That test has to fail a second time with the change, and pass without it. A test gets 3 times its usual time and 2 seconds, and on Linux 4 times the memory it uses, but at least 512 MB, or less when `memory_limit` says so.

Packages of the workspace that depend on this one do not run by themselves. A note names them. To run their tests too, name them in `tests`, by their folder. An entry can also be a single test program. The paths count from the folder of `chaos.toml`, or else from the top of the workspace, and only what you name runs, so name the own package as well:

```toml
tests = [".", "crates/shop"]
features = ["serde"]
```

`chaos.toml` stands next to the `Cargo.toml` of the package. One at the top of the workspace is not read for a package below it, and a note says so when the package has none. Without `features` the project is built with its default features. With a list those come on too, each in every package that has it, and with `"all"` every one of them. To turn one on in a single package, write it as `"shop/serde"`. A feature that none of the packages has stops the audit with a message. Code behind a feature that is off, or for another system, is not in the build, and its changes are not measured.

`workers` only does something for Rust. Here too, changes are tested one at a time, but the workers run different tests of that one change side by side: the tests of one test program at once, one program after the other, as `cargo test` does. So a test never runs beside itself or beside another change. More workers help where many tests reach a change, and hardly where the first one catches it. `workers` is a maximum, and Chaos may use fewer: when memory or cores are short, when no test program has that many tests, when tests fail beside each other, or when they change files in the project. The report says why.

Doc tests come last, and only for the changes that no other test has noticed. They are compiled once and then run like other tests, so a doc test that fails with a change catches it. Those with `ignore` are left out. Those with `no_run` or `compile_fail` never run a change, but they can use a `const fn` in a constant while they compile. When that is possible, a change in such a function that nothing else catches is a [possible weak spot](#possible-weak-spots). A doc test that also fails without a change is named in a note and decides nothing.

A file that no test has to notice is refused: `build.rs`, a benchmark, an example, a test file, and a module behind `#[cfg(test)]`.

#### When a change to Rust is not measured

These changes do not count for the score. The report counts them by their reason, and the JSON names those that the build left out in `not_compiled`. In the JSON a change that does not compile counts under `could_not_be_switched`. The others count under `not_measured`, or under `not_run` when time or memory ran out before there was an answer:

- **It does not compile.** Chaos only says so when the same edit by hand does not compile either, for example when a type has no `Default`. The report says how many there are and gives one of them. This also holds for what the compiler refuses by a lint, unless your project allows that lint: `b == 256` for a `u8`, a division by `0`, a shift by 32 for a `u32`, and `v[2]` for an array of two. Chaos does not see all of these. An index in something that is changed, borrowed, called or indexed again, as in `v[1] = 3`, `&v[1]` and the first one of `v[1][0]`, and a number that gets there by way of a variable, are judged like any other change. The same goes for a change that takes away what gave something its type. In `let a = text.parse()?; Ok((a, 1))` only the last line says what `a` is, so with `Ok((0, 0))` there the edit by hand does not compile. In the copy the old line is still beside it, and the change is judged. When a lint can refuse a change and there was no time to find out, the reason says that instead.
- **A switch does not compile there.** The edit by hand compiles, except where only one of those lints refuses it, or Chaos had no time left to find out. This is mostly the borrow checker, which looks at the old code and the new code together. The other case is the whole body of a function that gives an `impl Iterator` or another `impl`: all that it gives has to be of one type. cargo-mutants does try such a body.
- **It is in code that would be there too many times.** For a number in a table such as `&[1, 2, 3]`, and for a change in an `assert!`, the copy has all of that code once more for each change. Chaos writes at most 250 kB for one such place and 1 MB for a file, and leaves out the changes behind that.
- **It is not compiled here.** The code is for another system, or behind a feature that is off. Turn the feature on with `features`. When the whole file is not in the build, because no `mod` names it or for one of these reasons, Chaos refuses the audit and says so.
- **A test needs others.** A test that only passes after another one in the same program fails when it runs alone. It then decides nothing, the report names it as unreliable, and what it reaches is a [possible weak spot](#possible-weak-spots) unless another test notices it.
- **A test does something else from run to run**, or passes on your file and not on the one with the changes in it, for example because it reads the source. The report names such a test. The other way around Chaos cannot see: a test that fails on your file and passes on the one with the changes in it. In that copy something temporary, such as the guard of a lock, can go away a little earlier or later than in your file. So run `cargo test` first.
- **A test starts a program with an environment of its own.** That program does not know which change is switched on. Give it the variables of the test as well, so no `env_clear()`.
- **A doc test could have noticed it, and Chaos could not use that doc test.** It does not build or work with the changes in the file, it cannot be listed, or it shares its name with another one and only one of them works. Then the change is a possible weak spot too, and a note says which doc test it was.
- **There was no time for all tests or doc tests.** One of the others could have noticed the change, so it is not called survived. Raise `time_limit`.

#### What the JSON has for Rust

| Field | What it says |
|---|---|
| `tests_run` | How many tests ran before the changes were tried |
| `test_programs` | The test programs that were built and run, by the name of their target |
| `doc_tests` | How many doc tests ran |
| `phases_ms` | How many milliseconds each part took: `building` the project with all changes in it, the `first_run` of every test without a change, and the tests with the `changes` |

#### What reuse looks at

For Rust the results of an earlier audit also depend on the toolchain, the features, every config file that cargo reads, also above the project, and the runner and linker that such a file names. When one of those changes, everything is tested again. When all results can be reused, nothing is built. There is no reuse when a config file of cargo takes packages from a folder outside the project, or when `Cargo.lock` does not say which version of a dependency is used, and a note says so. The same goes when a build script of the project names a file outside the project with `cargo::rerun-if-changed`. When it reads one without naming it, Chaos does not see that, so use `--fresh` after you change such a file. A linker that is named in `rustflags`, and the one that Rust takes by itself, count by name only, so use `--fresh` after you update one.

The copy lies in your cache folder, so cargo also reads a config file above that folder. When the project itself does not get that file, a note names it.

### Compared with cargo-mutants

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

I ran both tools on three files of a Rust project with 523 tests, with 2 build jobs, on a machine that did other work too. cargo-mutants makes 747 changes there and took 39 minutes, 3.2 seconds for each. Chaos makes 2359 and took 18 minutes, 0.45 seconds for each, with its build and its first run counted in. That was before Chaos left out changes that another one covers. Every one of the 50 changes that survived cargo-mutants survived Chaos too. Two that Chaos let survive were caught by cargo-mutants. By hand both survive as well: that project has tests that fail now and then, also without a change. The report of Chaos names the changes that survived and not each one that was caught, so the caught ones cannot be put side by side one by one. I made 60 changes from the report of Chaos by hand, 30 caught and 30 not, and `cargo test` said the same for all of them. `bench/cargo_mutants_gaps.py` lists what cargo-mutants changes in any file and Chaos does not. A change that [another one covers](#changes-that-another-one-covers) does not count as missing, as long as that other one is made. `bench/compare_rust.py` makes the whole comparison for a project of yours.

### Compared with Infection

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

### Compared with Stryker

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

### The interpreter

Chaos uses a `.venv` or `venv` in the project if there is one, else the active `VIRTUAL_ENV`, else `python3` from your path. The `python` key only works when `allow_project_commands = true` is set in your own settings file.

### jest

Chaos follows the config of jest, with its `projects`, transforms, environments and setup files, and what the `test` script gives to jest: variables, flags for Node and arguments. Native modules work when the script has `--experimental-vm-modules`, as jest itself asks for. Each test file runs in a Node process of its own, so nothing that one change leaves behind reaches the next. A few things are different from running jest yourself:

- `ts-jest` does not check types, because the switches that Chaos puts in the file are not typed as your code is.
- A change that ends the process before the tests are done is caught, also when the exit code is 0. With one test file jest itself then ends without an error and without a result. Chaos counts this the same way with vitest.
- What a change leaves open, such as a timer or a server, counts as it does in jest. With one test file or `--runInBand` jest waits for it and never ends, so the change is caught as a timeout. With more test files jest stops its worker processes, and nobody notices.
- Test files never share a process, also with `--runInBand`, and `workerThreads` becomes processes. So when one test file looks at what another one has left behind, it does not see that, and a change that only shows there survives or counts as not reached.
- A project with a `testRunner` other than `jest-circus`, or a `runner` that is not built on the one of jest, is left out, with a note.
- The option `--filter` and the setting `testSequencer` are not followed, and the report says so.
- A function in the config, such as a plugin written inside the options of `babel-jest`, cannot be given to another process. Chaos stops and names the place. In a file of its own, such as `babel.config.js`, it works. This also stops a project with a function in `globals` or `testEnvironmentOptions`, which jest drops without a word when it uses workers.
- When your project lies in a folder with glob characters in its name, such as `[id]`, jest finds nothing with `<rootDir>` in the `testMatch` of `projects`. The copy has another name, so Chaos does run those files.

Patterns such as `testPathIgnorePatterns` and `transformIgnorePatterns` see each path as it is in your project, not where the copy is.

### The runner

For TypeScript and JavaScript, Chaos runs the tests with the vitest or jest in your `node_modules`. They run from the nearest package above the file that names one of the two in its `test` script or in a config file. When no package does, they run from the nearest one that depends on a runner, else from the nearest package. With a runner in every package, only the tests of the package of the file run, not those of other packages that use it.

#### Which config in a workspace

There is one exception to that, for a vitest workspace. When a vitest config in a folder above that package lists `projects`, and the package is one of them, the tests run from there. Then the tests of its other projects count too, as they do when you run vitest there yourself. This holds only when no test of the package itself is lost: every test file that its own config runs for this file has to run there too, its tests have to pass without a change, and they have to reach the same code. They also have to check as much: a setup file that the package gives them has to be there with the same text, and `dangerouslyIgnoreUnhandledErrors` must not be set only above. A test that fails with its own config too does not count for this. A package that has no tests of its own, or whose own config does not load or has a global setup that fails, has none to lose. The same goes when its config and global setup are not ready after two minutes, or after a quarter of the time that is left when that is less. Otherwise the tests run with the config of the package, and those of other packages do not count. To find out, Chaos lets vitest load each config above the package, the nearest first, in the copy. When one lists the package, Chaos runs the tests of the package once there and once with its own config, which takes extra time. A config that does not load, or that lists only other packages, changes nothing. The report says which config was used and why. To choose the config yourself, name it in `runner_config` in the `chaos.toml` next to the `package.json` of the package. Then Chaos does not look above, so with the config of the package itself only its own tests run. vitest 4 and 5 do not read `vitest.workspace` files any more, so Chaos does not either.

The config file is the one that the `test` script gives the runner, also when it starts the runner through another script, as with `npm run unit`. A config that only another script names is not used. When the script names none, it is the one that the runner finds by itself. Chaos reads only simple commands. When a script holds more, such as a variable in the name of the config, a `cd` or another `--root`, the runner's default config is used and the report says so. A config file that is named but does not exist is an error, and so are two commands that name different ones. With `runner_config` the scripts do not choose the config or the runner. For vitest the other options of the script, such as `--project` and `--dir`, are not used.

The tests get the variables that the script sets, in front of the runner, through `cross-env` or with `export`, and the flags for Node. Chaos does not follow a program that sets more, such as `dotenv` or `env-cmd`, or a file that the script reads with `source`. The report names it, and what it sets has to be there when you start Chaos. With a vitest config above the package, this is the script next to that config, as when you run `npm test` there. What only the script of the package sets is then not there.

`npm test` first runs a `pretest` script when there is one. Chaos does not. When that script makes files that the tests need, run it yourself before the audit: the files are copied with the rest of the project.

When the runner has no test file to run, or finds test files in a folder that Chaos does not copy, such as a build folder, there is no report but a message that names them. Put such a folder in `exclude` to do without its tests.

When no test file loads the audited file and one fails before it could, the changes are not measured, rather than not reached, and they do not count for the score. The report names that test file and its error.

Node is the first one on your path that is not in the project, in the workspace or repository around it, or in any `node_modules`. The `node` key in your own settings file names another.

### What is copied

Chaos copies the project into `~/.cache/chaos` for the length of an audit, and the tests run there. Everything below the copy root is copied, files that git ignores included, so a local `.env` or a fixture the tests read is there too. Only virtual environments, `node_modules`, caches and the paths in `exclude` are left out. A large ignored folder, such as a data dump or a build, is copied too and costs disk space, so list it in `exclude` when the tests do not need it.

The copy root is the project folder, or the git repository around it when git tracks the project there. Chaos asks git with your own git configuration, and switches off the file system monitor, the one setting of a repository that could make git run a command. For `--diff-base` git also compares files, and then every filter, external diff and text conversion is switched off as well, and submodules are left alone. A repository above the project's own folder (the one with its project file) is used only when it tracks that project file or the audited file; a stray `git init` higher up tracks nothing, so then only the project folder is copied. A monorepo whose project file is not committed yet therefore gets the narrower copy. Outside git, or when git is missing or fails, Chaos copies only the project folder and says so. An untracked repository inside the copy, such as a cloned dependency, is copied too and named in the report. Virtual environments are never copied: Chaos uses them where they are.

For TypeScript and JavaScript the copy gets its own `node_modules` folders. They hold a link to each installed package, so the packages are used where they are, and the packages of your own workspace are those of the copy. Own code in a `node_modules` folder, such as a fixture, is copied: what git tracks, or outside git what is in a `node_modules` without a `package.json` next to it. The caches `.cache`, `.vite`, `.vite-temp`, `.vitest`, `.vitest-cache` and `.experimental-vitest-cache` in it are left out, and so are the stores `.pnpm-store` and `.yarn/cache`. Outside git, a package of a workspace is copied with the whole workspace, as far as `allowed_folders` permits.

For PHP the `vendor` folder is copied with the rest, since Composer would load the original project through a link to it. A link in it to a package in the same repository leads to the copy of that package. Outside git, when only a folder above the project has PHPUnit, everything from that folder down is copied, as far as `allowed_folders` permits, and a note says so.

For Rust the folder that cargo builds in is not copied, whatever a setting calls it. The copy has to hold the whole workspace and every package that it takes from a folder. When one of those is outside the copy, or in `exclude`, the project is refused with a message that names it. Outside git the whole workspace is copied, as far as `allowed_folders` permits, and a note says so.

Six settings cannot be set in a project, because a project must not decide what Chaos may copy or run. They go in `$XDG_CONFIG_HOME/chaos/config.toml`, else `~/.config/chaos/config.toml`:

```toml
allowed_folders = ["~/code"]
allow_project_commands = false
node = "~/.nvm/versions/node/v22.20.0/bin/node"
php = "/usr/bin/php8.4"
cargo = "~/.cargo/bin/cargo"
languages_off = []
```

Without `allowed_folders`, Chaos only allows the git root of the folder you start it in, or that folder itself outside git. A link in a PHP project to a package in another folder does not change that.

Some folders hold far more than one project, so Chaos never copies everything below them and never allows them by default: `/`, your home folder and the folders above it (both `$HOME` and the home in the user database, when they differ), the system temporary folders (`/tmp`, `/var/tmp`, `$TMPDIR`) and folders of another user. A `.git` only counts when git itself accepts it as a repository. When the repository or the folder with the project file is one of those wide folders, Chaos copies only the folder of the audited file and says so in the report and on stderr.

## Limits

- Tests run as normal programs, so only audit code you trust. A project's own `.venv/bin/python` is started without asking. The copy keeps tests from changing your project by accident; it does not stop a test that means harm. For code you do not trust, run Chaos in a container or a virtual machine.
- A virtual environment in the project is used where it is, not copied, and so are the packages in `node_modules`. A test that writes into either changes the original. New files next to those packages, such as a cache, stay in the copy.
- Links inside an installed package are not looked for, since that would mean reading all packages. When one leads into your project, a test that goes through it reaches the original. That holds for a link to your source in a package (`node_modules/x/src`), for one in a `node_modules` below a subfolder of a package, and for a package outside the project that links back to your source. An installed package that imports a package of your workspace gets the original too.
- A link in the project that leads outside the copy still points at the real place. A test that writes through it changes what is there. For PHP, when the tests load the original of the audited file through such a link instead of the copy, the audit stops and says so.
- With vitest on Linux, a test that writes to a file of the project through a hard link outside the project can give a wrong "survived", because Chaos does not see that change and can use what was compiled before it.
- Within one audit, two changes are never tested at the same time. So a test cannot get its answer from a server that a test of another change is running at that moment, and tests that use a fixed port or a fixed file outside of the project need no setting in Python, TypeScript, JavaScript and PHP.
- For Rust, tests of the same change run side by side, each in a process of its own. Two tests that use the same fixed port, or the same fixed file outside of the project, can then get in each other's way. A lock inside the test program, such as a `Mutex`, does not keep them apart, though it does with `cargo test`. When Chaos may use more than one worker, it first runs the tests side by side without a change. When a test fails there and passes alone, one worker does the whole audit, and the report says so. The tests can also pass then and fail later. A test that fails beside others runs again with nothing beside it, and the change is only caught when it fails there too. When it passes there, the change can end as not measured. Set `workers = 1` for such tests.
- The tests see the paths of the copy. A test that expects the full path of your project fails without any change, so it is left out. For TypeScript and JavaScript a transformer, resolver or plugin of your own that looks at full paths gets those of the copy.
- A TypeScript or JavaScript project with a global setup can take several times longer to audit, because each change then gets a new session of the runner.
- In a vitest workspace, tests are compared by name to choose the config. A test whose name is another one each time, with a random part or a full path, counts as lost there, and then the config of the package is used. Of two cases of `test.each` whose names only differ in digits, one can stand in for another that is lost. The same test on random data can make the choice differ between two audits. When the system stops the process that loads the config above, that config is not used, and the report says so. Set `runner_config` in such a project.
- The copies live in `$XDG_CACHE_HOME/chaos/sandboxes`, else `~/.cache/chaos/sandboxes`, and are deleted at the end. Each audit has one copy, however many workers there are. So a 1 GB project needs about 1 GB there, and less on a file system that can share blocks between a file and its copy.
- Runs are saved in `chaos/runs` in the same cache folder, readable only by you. They hold pieces of the audited code and the names of tests. The newest run of each file is kept, with the last one of the whole file and the last ones that a later audit can use again when those are others, and the newest 200 of all. Together they take at most 2 GB, or 500 MB when the disk has less than 2 GB left. Over that the oldest go first, and the newest of a file last. When a file is not there any more, its newest run goes too once that audit is half a year old, or sooner when there is too much. When a run cannot be saved, or when the time is up before Chaos has looked at the whole file, the report has no id and says why. A file without anything to change has no run either.
- A Unix socket path is limited to about 100 bytes, and the sockets live in that cache folder. When its path is too long, Chaos says so: set `XDG_CACHE_HOME` to a shorter folder.
- A mutant that takes far longer than usual counts as timed out. On Linux, time in which other programs kept it from running does not count, up to 60 seconds. On macOS it does count, so leave the machine some room there.
- On macOS, some processes that tests start can escape being stopped.
- An `exclude` entry matches consecutive path parts anywhere, so `data` also leaves out `src/data`.
- An editable install plus a test that starts Python with an empty environment loads the original file, and Chaos does not notice.
- Source files that pytest collects through `--doctest-modules` are not used as tests.
- A test that fails at random can give a false kill.
- For PHP, the tests that reach a change are tried with it first. When none of them catches it, all tests in their files run with it as well, so a test that uses what an earlier one in the same file left behind can still catch it. When the audited file has a static property or a static variable, all test files that reach that file run together then, so a value that is kept there is also seen by a later test file. What a test file leaves behind in another place, such as a static property of another class, a file or a container, is not followed from one test file to the next: a change that only shows there can wrongly be reported as not caught. The same goes for a test file that has a test that cannot be used, or that only passes after another file. When Chaos cannot run whole test files, or cannot confirm what they caught, the change counts as not caught, the report is partial and a note says why.
- For PHP, the test files that use the audited file are found by the names of classes and by `require`. A test that gets there in another way, such as through a container or a class name that is put together while it runs, is only tried when there is a change that no other test reaches. The report says how many test files were not tried. A web server that was already running before the tests uses the original file, so what a test does through it is not seen.
- For PHP, a test that skips itself at random can do so in both runs with a change and not in the run without it that is made in between. The change is then reported as survived, though nothing was tested. Another program that holds what the test waits for, such as a lock or a port, can do the same.
- For PHP, an error from a `match` or an array that is written over several lines can name another line of it than in your file. A test that expects the exact line of such an error can fail on the copy, and so can a test that reads the source of the audited file. The audit then stops and names the test.
- The config that PHPUnit 13.5 writes makes PHPUnit fail its own run when `memory_limit` in PHP is not -1, as in the official Docker images. The audit then stops with that message. Set `memory_limit` to -1, or take `warnWhenPhpIsNotConfiguredForDevelopment` out of the config.
- For Rust, the build takes disk space for as long as a command runs: about 300 MB for a small project, and more with many dependencies. Chaos does not start a build with less than 1 GB free.
- For Rust on macOS the system does not keep a memory limit for a test, so Chaos does. It looks every 50 ms and when the test ends, and a test can go over the limit for a moment before it is stopped. On macOS the limit counts the memory that the test program has used, and on Linux the memory that it has asked for, so a change that takes much memory can get another result than on Linux. When a program that the test has started goes over the limit, the change is not measured.
- For Rust, each test runs in a process of its own. When the audited file has a `static` that can change, or changes the environment or the current folder, each survivor is also tried once with all tests of its programs in one process, because a test can see what another has left behind. When only another file keeps something that way, Chaos does not do that, since it can take longer than the rest of the audit. A note then names the file and how many survivors `cargo test` may still notice.
- For Rust, what an expression makes on the way and does not give back, such as the guard of a lock, can go away a little earlier in the copy than in your code: at the end of the expression with a change in it, and not at the end of the statement. Before edition 2024, what the head of a `match` or an `if let` at the end of a function makes can go away at another moment too. A test that fails because of that is named and decides nothing.
- For Rust, some config files of cargo work in the project and not in its copy. A `runner` with a relative path that leads out of the project does not start, and a `[source]` with such a `directory` is not found. Two config files above the project that include the same file can stop the build with cargo 1.100. Each stops the audit with a message.
- For Rust, a script of a version manager that stands in front of a rustup older than 1.28 hides that version from Chaos. Such a rustup can then download a toolchain that is missing.
- For TypeScript and JavaScript only the tests of the nearest package run, unless a vitest config above it lists the package as a project and runs all of its tests too. Otherwise the tests of other packages in a workspace do not run, and the report says so. Tests that run in a browser or only check types are left out too.
- Tests that fail without any change are left out, and the report names them. A change that only they would notice is a [possible weak spot](#possible-weak-spots), as far as Chaos can see what they run. A test that stops early can hide that it would have got to a change which another test runs without noticing it, and then that change counts as survived.
- The copy of the project has no `.git`. A vitest test that asks git for the history or the status of the project fails there without any change, so it is not used, and the report names the file. The same goes for a test in another language. A `build.rs` that needs git stops the audit.
- With vitest and jest, the tests of a change get three times what they usually take and 2 seconds more, or one and a half times and 5 seconds more when that is longer. After that the change counts as timed out.
- When a process that runs the tests is stopped from outside, as the system does when memory runs out, the tests run again, and the report says how often that happened. If it keeps happening, the change is not measured, and the report names the signal.
- A process of the tests that crashes leaves no core dump, because a change can crash one many times.
- A vitest snapshot that is not stored yet is written as vitest does it, so a test passes with it, also with a change in the code. In CI it fails. Nothing is written in your own project.
- Chaos keeps what vitest has compiled for the length of one audit. It does not do that in a project with other plugins than those of Vite and vitest themselves, since their output can differ each time. Such an audit is slower.
- It uses a compiled file again only while nothing has changed in the copy of the project. After a test has written something in there, the files that are asked for next are compiled again, so an audit with such tests takes longer. What a plugin reads outside the project is not looked at, and neither is what a plugin remembers itself.
- A vitest or jest project with a global setup gets a new session for every change, since a test can leave something behind in there.
- Results can be wrong when tests keep state outside the project, such as a cache or a database.
- A process in its own session with an emptied environment escapes if its test kills pytest itself.
- A test file or `conftest.py` cannot be audited. Audit the code it tests instead.

## Making a release

This is how I make a release. The signing key never enters this repository, a workflow or a GitHub secret: GitHub builds the binaries, and the signature is made on the machine that holds the key. How to make and keep the key is in `release/README.md`.

1. Set the version in `Cargo.toml`, commit, and tag it: `git tag vX.Y.Z`.
2. Push the tag. The release workflow builds the four binaries, writes `SHA256SUMS` and leaves them in a draft release. It signs nothing.
3. Run `scripts/release.sh vX.Y.Z` (or with `--key PATH` when the key is not `~/.minisign/chaos.key`). It checks the version and the tag, downloads the draft's `SHA256SUMS`, signs it under the trusted comment `chaos vX.Y.Z`, checks that signature against `release/minisign.pub`, and uploads `SHA256SUMS.minisig` and a copy of `install.sh` with the release key filled in. A key inside the repository is refused.
4. Type the version again when the script asks. Only then is the draft published. Anything else leaves it a draft, with its signature, and you can run the script again.
