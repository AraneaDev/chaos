# Languages on this machine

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
