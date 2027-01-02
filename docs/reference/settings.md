# Settings

Put a `chaos.toml` in the project root. Every key is optional.

| Key | Meaning | Default |
|---|---|---|
| `exclude` | Paths that are not copied and not used as tests | none |
| `tests` | Test files and folders to run, instead of choosing the test files that lead to the audited file. Patterns such as `tests/test_*.py` work for Python and PHP only. For Rust: test programs such as `tests/it.rs`, and folders of packages, see [Which tests of a Rust project run](../languages/rust-tests.md) | chosen from imports; for Rust all that `cargo test` runs in the package |
| `strings` | Change string literals | `false` |
| `mutations_off` | Kinds of change to skip, such as `"number"` or `"call"` | none |
| `time_limit` | Seconds for the whole audit, 1 to 86400 | 900 |
| `workers` | Only for Rust: at most how many tests of one change run side by side, and how many compilers during the build. Chaos can use fewer, and then the report says why. For Python, TypeScript, JavaScript and PHP it does nothing, because changes are tested one at a time. When it is above 1 for such a file, the report gives that reason, and a triage gives it once | for Rust chosen from free memory, cores and what the tests need |
| `memory_limit` | Only for Rust: megabytes that all workers together may use, which limits how many there are. One test never gets more than this either | none |
| `max_survivors` | How many places with survivors are shown. For Rust also how many patterns with values that no test uses, which is a list of its own | 20 |
| `runner` | The test runner: `"pytest"`, `"phpunit"`, or `"vitest"` or `"jest"` for TypeScript and JavaScript. A name of another language is ignored | found in the project |
| `runner_config` | The config file of vitest, jest or PHPUnit, relative to `chaos.toml` and inside what is copied | the one of the `test` script or of the vitest workspace; for PHPUnit the one it finds itself |
| `features` | For Rust: a list of features to build with besides the default ones, such as `["serde"]`, or `"all"` | the default ones |
| `python` | The interpreter that runs the tests | see [The interpreter](../languages/python.md#the-interpreter) |

The kinds of change are `condition`, `equality`, `boundary`, `logic`, `return`, `block`, `loop`, `exception`, `arithmetic`, `sign`, `call`, `decorator`, `assignment`, `branch`, `boolean`, `number`, `collection` and `string`. For TypeScript there are also `chain` and `regex`, and for PHP those and `cast`, `unwrap` and `match`. Rust has `unwrap` and `match` too, and no `exception`, `decorator` or `branch`.

What each kind changes is on the page of the language: [Python](../languages/python.md), [TypeScript and JavaScript](../languages/typescript.md), [PHP](../languages/php.md) and [Rust](../languages/rust.md).

## Your own settings file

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

What Chaos copies, and which folders it never copies whole, is on [The copy your tests run in](../concepts/copy.md). `languages_off` is explained on [Languages on this machine](languages-on-this-machine.md).
