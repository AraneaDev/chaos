# Chaos documentation

Chaos changes your code in small ways and runs your tests against each change. Each page here answers one question about it. The [project README](../README.md) is the short version.

## Get started

- [Install Chaos](get-started/installation.md): the installer and its options, the supported versions, building from source, and what the release key protects
- [Your first audit](get-started/first-audit.md): from a small file with weak tests to a score of 100
- [Connect your clients](get-started/setup.md): what `chaos setup` offers for Claude Code, Claude Desktop, Cursor and your settings
- [Update and uninstall](get-started/updating.md): what `chaos self-update` checks, and what `chaos uninstall` takes away

## Guides

- [Find the weakest files](guides/triage.md): audit several files with `chaos triage` and see where to start
- [Audit a file](guides/audit.md): the report of `chaos audit`, its options, and how to audit only your own change
- [Check your new tests](guides/verify.md): what `chaos verify` tests again, and what its lists mean
- [Ignore a change](guides/ignore.md): set aside what no test needs to catch, with a reason
- [The terminal app](guides/terminal-app.md): all of it in one screen, and its keys

## Agents

- [The Claude Code plugin](agents/claude-code.md): what the plugin registers, and what its skill teaches an agent
- [MCP server](agents/mcp-server.md): connect any MCP client, and the inputs of the five tools

## Concepts

- [Outcomes and score](concepts/outcomes.md): what killed, survived and the others mean, and how the score is counted
- [Changes that another one covers](concepts/covered-changes.md): which changes are left out, and when that can hide a survivor
- [Reusing earlier results](concepts/reuse.md): when an audit takes results of an earlier one, and what it cannot see
- [The copy your tests run in](concepts/copy.md): what is copied, and what stays out

## Languages

- [Python](languages/python.md): the interpreter, every kind of change, what is left out, and the limits
- [TypeScript and JavaScript](languages/typescript.md): every kind of change, and how the tests for a file are found
- [vitest and jest](languages/vitest-and-jest.md): which config and which package the tests run with, and the limits
- [PHP](languages/php.md): every kind of change, which tests run, and the limits
- [Rust](languages/rust.md): the toolchain, the build, and every kind of change
- [Rust: the tests](languages/rust-tests.md): which tests run, when a change is not measured, and the limits

## Reference

- [Commands](reference/commands.md): every command with its options
- [Settings](reference/settings.md): every key of `chaos.toml` and of your own settings file
- [Languages on this machine](reference/languages-on-this-machine.md): what `chaos check` shows, and how to turn a language off
- [What is stored where](reference/files.md): every file that Chaos writes, and which command writes it
- [Limits](reference/limits.md): what Chaos cannot see or do, in any language
- [Compared with other tools](reference/comparisons.md): next to cargo-mutants, Infection and Stryker

## Contribute

- [Make a release](contribute/releasing.md): from the version to the signature
