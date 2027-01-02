# Contributing

## Setup

You need the Rust version in `rust-toolchain.toml`, which rustup installs by itself, and what the tests you run need:

- Python 3.11 or newer with pytest 9, pytest-asyncio, pytest-cov, pytest-randomly and pytest-xdist. Name that interpreter in `CHAOS_TEST_PYTHON`.
- PHP 8.3 or newer with mbstring and pcntl, and Composer, for the tests of PHP.
- Node 22 or newer, for the tests of TypeScript and JavaScript.

`.github/workflows/ci.yml` shows which versions the checks use.

```sh
git clone https://github.com/AraneaDev/chaos.git
cd chaos
cargo build
```

| Folder | Contents |
|---|---|
| `src/` | The program |
| `tests/` | The tests, with the sample projects in `tests/projects/` |
| `bench/` | The comparisons with other tools |
| `skills/`, `.claude-plugin/` | The Claude Code plugin |
| `docs/` | The pages of [chaos.aranea.dev](https://chaos.aranea.dev), in Markdown |
| `website/` | The settings that turn `docs/` into that site |
| `release/`, `scripts/` | The public release key, and the scripts for a release |

## Before you open a pull request

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --no-fail-fast
node scripts/check-doc-kit.mjs
```

Changing behaviour means changing its page in `docs/` in the same pull request. To see the site:

```sh
npm --prefix website ci
npm --prefix website run dev
```

A new page goes in `docs/README.md` too, or the site does not build. The banner, the marked parts of `README.md` and `website/kit/` are made elsewhere, so do not edit them here.

## Titles

A pull request becomes one commit with its title as the subject. Write it as `fix(php): keep the error of a broken config`, with one of these types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `bench`, `ci`, `style`, `chore`, `build` or `revert`. A `!` before the colon marks a breaking change.

Releases are made as [Make a release](docs/contribute/releasing.md) describes.
