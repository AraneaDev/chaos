<!-- aranea-top:start -->
<div align="center">

<h1><picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/banner-light.svg">
  <img src="docs/images/banner.svg" alt="Chaos: Which bugs would your tests miss?" width="100%">
</picture></h1>

[Install](#install) · [Documentation](https://chaos.aranea.dev) · [All tools](https://aranea.dev/tools)

[![Release](https://img.shields.io/github/v/release/AraneaDev/chaos?label=release&labelColor=191d26&color=00744a)](https://github.com/AraneaDev/chaos/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/AraneaDev/chaos/ci.yml?branch=main&label=CI&labelColor=191d26)](https://github.com/AraneaDev/chaos/actions/workflows/ci.yml)
[![Tested on Linux, macOS](https://img.shields.io/badge/tested%20on-Linux%20%7C%20macOS-5b3fe0?labelColor=191d26)](https://github.com/AraneaDev/chaos/actions/workflows/ci.yml)
[![License](https://img.shields.io/github/license/AraneaDev/chaos?label=license&labelColor=191d26&color=5b3fe0)](LICENSE)

</div>
<!-- aranea-top:end -->

Chaos is a mutation testing tool for Python, TypeScript, JavaScript, PHP and Rust, written in Rust. It changes one source file in small ways, for example `>` to `>=`, and runs your tests against each change. A change that no test notices is a place where your tests are weak.

It audits one file at a time, also when `chaos triage` goes through several, and runs the tests in a copy. The only files it writes in your project are `.chaos/ignored.json`, through `chaos ignore` or the same key in `chaos tui`, and `chaos.toml`, when you change your settings in `chaos tui` and say yes. Each goes through a temporary file beside it.

![The files of a project in chaos tui: the score, the file to test next and all files, the weakest first](docs/images/tui.png)

## Install

```sh
curl -fsSL https://github.com/AraneaDev/chaos/releases/latest/download/install.sh | sh
```

That runs a script you have not read. I recommend [downloading it first and reading it](https://chaos.aranea.dev/get-started/installation.html).

The installer never asks for root. It puts the binary in `~/.local/bin` only when its signature and checksum both hold, and then `chaos setup` offers to connect Chaos to Claude Code, Claude Desktop and Cursor. It asks before each change.

Chaos supports Linux and macOS, Python 3.11 to 3.15 with pytest 9, TypeScript and JavaScript with vitest 4 or 5 or jest 30 on Node 22 or newer, PHP 8.3 to 8.6 with PHPUnit 12 or 13, and Rust 1.94 or newer with `cargo test`. Its tests run on Linux (x86-64) and on macOS (Apple silicon). There are binaries for Linux on ARM and for Macs with an Intel chip too, but the tests do not run there.

`chaos setup` is the way to connect that works now. The Claude Code plugin adds a skill to that, and it can be installed as soon as Chaos is listed in the Aranea marketplace, which comes right after the first release. With the binary on your path:

<!-- aranea-install:start -->
Install from the Aranea marketplace:

```sh
claude plugin marketplace add https://github.com/AraneaDev/aranea-marketplace
claude plugin install chaos@aranea
```
<!-- aranea-install:end -->

## Find what your tests miss

On a small project, a `price.py` whose tests never use an amount of exactly 100:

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

Add a test for `discount(100)`, and `chaos verify 9390a4` checks that it catches the change. `chaos triage src` finds the files whose tests miss the most, and `chaos ignore` sets aside what no test needs to catch. `chaos tui` does all of this in one screen, and [an agent can do it](https://chaos.aranea.dev/agents/claude-code.html) through MCP.

Tests run as normal programs, so only audit code you trust. The copy keeps them from changing your project by accident; it does not stop a test that means harm.

## Read on

- [Do your first audit](https://chaos.aranea.dev/get-started/first-audit.html), from this example to a score of 100
- [What the outcomes and the score mean](https://chaos.aranea.dev/concepts/outcomes.html)
- [Settings](https://chaos.aranea.dev/reference/settings.html) and [commands](https://chaos.aranea.dev/reference/commands.html)
- What is changed in [Python](https://chaos.aranea.dev/languages/python.html), [TypeScript and JavaScript](https://chaos.aranea.dev/languages/typescript.html), [PHP](https://chaos.aranea.dev/languages/php.html) and [Rust](https://chaos.aranea.dev/languages/rust.html)
- [Limits](https://chaos.aranea.dev/reference/limits.html), and a [comparison with cargo-mutants, Infection and Stryker](https://chaos.aranea.dev/reference/comparisons.html)

<!-- aranea-end:start -->

---

[Documentation](https://chaos.aranea.dev) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [License](LICENSE)

See the other [Aranea tools](https://aranea.dev/tools).

<!-- aranea-end:end -->
