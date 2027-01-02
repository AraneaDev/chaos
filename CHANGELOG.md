# Changelog

## 0.0.1 (2027-01-02)

The first public release. Chaos makes small mistakes in your code and shows which of them your tests miss.

- Audits for Python with pytest, TypeScript and JavaScript with vitest or jest, PHP with PHPUnit, and Rust with `cargo test`. One file at a time, in a copy of your project.
- `chaos triage` finds the files to start with, `chaos audit` tries the mistakes, `chaos verify` tries the missed ones again after you added a test, and `chaos ignore` sets one aside with a reason.
- `chaos tui` does all of that in one screen, which uses the whole terminal.
- `chaos mcp` gives an agent the same as MCP tools. A Claude Code plugin with a skill is in the repository, and comes to the Aranea marketplace right after this release.
- `chaos check` shows what this machine can run.
- The newest audit of every file is kept, so a large project keeps its results.
- Binaries for Linux and macOS, on x86-64 and ARM, with a signed installer. `chaos setup`, `chaos self-update` and `chaos uninstall` do the rest.
