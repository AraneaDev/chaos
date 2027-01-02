# Commands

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

| Command | What it does | More |
|---|---|---|
| `chaos audit` | Changes one source file in small ways and shows what the tests miss | [Audit a file](../guides/audit.md) |
| `chaos verify` | Tests again what an earlier audit had missed | [Check your new tests](../guides/verify.md) |
| `chaos ignore` | Sets changes of a run aside for good, with a reason | [Ignore a change](../guides/ignore.md) |
| `chaos triage` | Audits several files and shows the weakest first | [Find the weakest files](../guides/triage.md) |
| `chaos check` | Shows which languages this machine can run | [Languages on this machine](languages-on-this-machine.md) |
| `chaos tui` | Does all of it in the terminal | [The terminal app](../guides/terminal-app.md) |
| `chaos mcp` | Serves the same as MCP tools | [MCP server](../agents/mcp-server.md) |
| `chaos setup [--yes] [--code-folder DIR]` | Connects Chaos to your clients and settings | [Connect your clients](../get-started/setup.md) |
| `chaos self-update [--check]` | Replaces this binary with the newest signed release | [Update](../get-started/updating.md#update) |
| `chaos uninstall [--yes]` | Undoes what setup did and removes the binary | [Uninstall](../get-started/updating.md#uninstall) |

`chaos <command> --help` prints the options of a command.
