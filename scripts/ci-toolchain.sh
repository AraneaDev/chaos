#!/bin/sh
# Installs the toolchain of rust-toolchain.toml on a runner.
set -eu
cd "$(dirname "$0")/.."

rustup show active-toolchain || rustup toolchain install || {
	# A runner can come with half of it, and that has to go first.
	rustup toolchain uninstall "$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
	rustup toolchain install
}
