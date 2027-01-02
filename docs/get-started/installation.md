# Install Chaos

```text
curl -fsSL https://github.com/AraneaDev/chaos/releases/latest/download/install.sh | sh
```

That runs a script you have not read. I recommend downloading it first and reading it: it is one POSIX shell file of about 500 lines.

```text
curl -fsSLO https://github.com/AraneaDev/chaos/releases/latest/download/install.sh
less install.sh
sh install.sh
```

The installer never asks for root. It downloads the binary for your machine with `SHA256SUMS` and `SHA256SUMS.minisig`, and puts it in `~/.local/bin` only when the signature and the checksum both hold (see [The release key](#the-release-key)). Checking needs `minisign` or OpenSSL 3 on your path. Then it runs `chaos check` and hands over to `chaos setup`, which asks on your terminal before each change. Without a terminal and without `--yes`, setup changes nothing, and the installer prints the command to run it later. When setup leaves something (see [Setting up](setup.md)), it says so and the installer still ends with 0, because Chaos is installed. Any other failure of setup is the exit code of the installer.

| Option | Meaning |
|---|---|
| `--dir DIR` | Install into `DIR` instead of `~/.local/bin` |
| `--version vX.Y.Z` | Install that release instead of the newest |
| `--yes` | Answer yes to every setup step |
| `--code-folder DIR` | The folder that holds your code, for setup's settings step |
| `--from-source` | Build Chaos with cargo instead of downloading the binary: the newest release tag `vX.Y.Z` of the source, or the one `--version` names. A local folder without a release tag is built from its HEAD, and the installer says so |
| `--source URL` | With `--from-source`: the git repository or local folder to build, instead of `https://github.com/AraneaDev/chaos` |

With `curl | sh`, options go after `sh -s --`, as in `sh -s -- --dir ~/bin`.

## Supported versions

Chaos supports Linux and macOS, Python 3.11 to 3.15 with pytest 9, TypeScript and JavaScript with vitest 4 or 5 or jest 30 on Node 22 or newer, PHP 8.3 to 8.6 with PHPUnit 12 or 13, and Rust 1.94 or newer with `cargo test`. Other versions are refused with a message. There are binaries for Linux on x86-64 and ARM and for macOS on Apple and Intel chips; on any other machine, build from source. Its tests run on Linux (x86-64) and on macOS (Apple silicon), and not on Linux on ARM or on a Mac with an Intel chip.

`chaos check` shows what your machine can run. See [Languages on this machine](../reference/languages-on-this-machine.md).

## From source

`--from-source` needs git and the Rust version in `rust-toolchain.toml`. To build a checkout yourself:

```text
cargo build --release
```

The binary is `target/release/chaos`. Put it on your path, for example with `cargo install --locked --path .`, and run `chaos setup`. A build has the release key only when `release/minisign.pub` is in the checkout. Without it, `chaos self-update` refuses to run, so update by building again.

## The release key

I sign every release on my own machine, with a key that never goes to GitHub. GitHub builds the binaries but cannot sign them. The public half is `release/minisign.pub`, and the same key is in the `install.sh` of each release and built into each binary.

So a binary or `SHA256SUMS` that was changed after I signed it, on GitHub, on a mirror or on the way to you, is refused, and so is a signature by any other key. The version comes from the signed comment, so an old release cannot be passed off as a new one, and `chaos self-update` only ever takes a newer one.

What the key does not protect against:

- A machine of mine that is broken into. Whoever has the key can sign anything, and Chaos accepts it.
- A first `install.sh` that is not mine. It comes from the same release as the binary, and the key it checks with is in the script itself. Compare its `RELEASE_KEY` line with `release/minisign.pub` in the repository before you run it. From then on the key built into the binary checks every update.
- A build from source. It checks no signature: you trust the repository and the crates that cargo downloads.
