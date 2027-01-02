# Update and uninstall

## Update

```text
chaos self-update [--check]
```

Chaos never goes online by itself. `chaos self-update` is the one command that does, and only when you run it. It fetches `SHA256SUMS` and its minisign signature from the newest release on GitHub, checks the signature against [the release key](installation.md#the-release-key) built into Chaos, and reads the version from the signed comment. Only when that version is newer than yours does it download the binary for your machine, check it against the signed checksum, write it next to the old one and rename it into place. An older or equal release changes nothing, and so does any failed check: the old binary stays as it was. A `chaos mcp` that is running keeps the old binary until it is started again.

`--check` only says whether there is a newer release. A binary that a package manager installed (in `/usr/bin`, a Homebrew folder, the Nix store or a snap) is left alone: update it with that package manager. `CHAOS_RELEASE_URL` points Chaos at another folder of release files, such as a mirror. It has to be https, or http on this machine only. A build without `release/minisign.pub` has no release key, and refuses to update at all.

## Uninstall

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
