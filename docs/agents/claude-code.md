# The Claude Code plugin

`chaos setup` offers to install the plugin, see [Connect your clients](../get-started/setup.md). It can be installed as soon as Chaos is listed in the Aranea marketplace, which comes right after the first release. Until then `chaos setup` connects Claude Code without the plugin. By hand:

```sh
claude plugin marketplace add https://github.com/AraneaDev/aranea-marketplace
claude plugin install chaos@aranea
```

This repository is also a Claude Code plugin: `.claude-plugin/plugin.json`, `.mcp.json` and one skill in `skills/chaos`. The plugin registers the MCP server as `chaos mcp`, by name, since a plugin cannot know where the binary is. So Claude Code must find `chaos` on its path: `install.sh` puts it in `~/.local/bin`, and `chaos setup` says when that folder is not on your path.

The skill teaches an agent the loop of the tools: `triage` to find the weakest files, `audit` on one of them, tests for what survived or was not reached, `verify` on the run, `ignore` with a reason for what no test should catch, and an `audit` with `diffBase` on its own change before it says the work is done. It also says what not to do: weaken or delete tests to raise a score, ignore a change without a reason, or change the code under test when it was not wrong.

The tools and their inputs are on [MCP server](mcp-server.md).
