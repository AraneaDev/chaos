# What is stored where

| Where | What | Written by |
|---|---|---|
| `.chaos/ignored.json` in the project folder | The changes set aside, with their reasons. Meant to be committed. | `chaos ignore`, `chaos tui` |
| `chaos.toml` in the project root | The [settings](settings.md) of the project | you, or `chaos tui` after you say yes |
| `$XDG_CONFIG_HOME/chaos/config.toml`, else `~/.config/chaos/config.toml` | Your own settings: the allowed folders, project commands, Node, PHP and cargo, see [What is copied](settings.md#your-own-settings-file) | you, `chaos setup`, or `chaos tui` after you say yes |
| `chaos/runs` in `$XDG_CACHE_HOME`, else `~/.cache` | One file per run, readable only by you: the changes with their numbers and results, and the fingerprint that reuse compares. `verify` and `ignore` read them. The newest of each file and the last 200, or fewer when they take more than 2 GB together. `index-2.jsonl` has the start of each, so that they are found quickly. [Limits](limits.md) says when a run goes. | every audit, unless its report says why it has no run |
| `chaos/sandboxes` in the same cache folder | The copies of the project in which the tests run, deleted at the end of each audit, or at the next audit after one was killed | every audit and `verify` |
| `chaos/builds` in the same cache folder | For Rust, what cargo builds: one folder for each command and workspace, readable only by you, deleted at the end of the command, or by the next audit after one was killed | every audit, `verify` and triage of a Rust file that builds |
| `chaos/locks` in the same cache folder | One empty lock file for each project, so that two `chaos ignore` at once do not overwrite each other | `chaos ignore` |
| `.chaos/.ignored.json.new` in the project folder | The new `ignored.json` for a moment, until it replaces the old one | `chaos ignore` |
| `chaos` in `~/.local/bin`, or the folder you chose | The binary | `install.sh`, `chaos self-update` |
| `installed.json` next to your settings file | What setup did, so uninstall can undo it | `chaos setup`, `chaos uninstall` |
| The client configurations and your settings file, with a `.bak` of each beside it | The entries described in [Setting up](../get-started/setup.md) | `chaos setup`, `chaos uninstall` |

Nothing else is written, apart from what the Claude Code commands of setup write themselves. Deleting `chaos/runs` loses the runs, so `verify` and `ignore` no longer know their ids, and the next audit tests everything again.
