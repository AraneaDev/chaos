#!/bin/sh
# Stands in for rustup and for the toolchains behind it. Tests link to it as `bin/cargo` and
# `bin/rustc`, and then it chooses a toolchain by the folder it is started in, as rustup does: the
# name in the nearest `rust-toolchain`, else the one in the file `default` beside `bin`. As
# `toolchains/<version>/bin/rustc` it is that version. Each start adds a line to the file `starts`.
bin=$(dirname "$0")
home=$(dirname "$bin")
echo "$(basename "$0") $*|$PWD|install=$RUSTUP_AUTO_INSTALL|toolchain=$RUSTUP_TOOLCHAIN" >> "$home/starts"
case "$home" in
*/toolchains/*)
    version=$(basename "$home")
    ;;
*)
    version=$(cat "$home/default" 2> /dev/null)
    folder="$PWD"
    while [ "$folder" != / ]; do
        if [ -f "$folder/rust-toolchain" ]; then
            version=$(cat "$folder/rust-toolchain")
            break
        fi
        folder=$(dirname "$folder")
    done
    if [ -z "$version" ]; then
        echo "error: rustup could not choose a version of $(basename "$0") to run, because one wasn't specified explicitly, and no default is configured." >&2
        echo "help: run 'rustup default stable' to download the latest stable release of Rust and set it as your default toolchain." >&2
        exit 1
    fi
    if [ ! -d "$home/toolchains/$version" ]; then
        echo "error: toolchain '$version' is not installed" >&2
        echo "help: run \`rustup toolchain install\` to install it" >&2
        exit 1
    fi
    ;;
esac
case "$*" in
"--print sysroot") echo "$home/toolchains/$version" ;;
"-vV") printf 'rustc %s (0 2026-01-01)\nbinary: rustc\nhost: x86_64-unknown-linux-gnu\nrelease: %s\n' "$version" "$version" ;;
"--version") echo "$(basename "$0") $version (0 2026-01-01)" ;;
esac
