#!/bin/sh
# Stands in for rustup and for the toolchains behind it. Tests link to it as `bin/rustup`,
# `bin/cargo` and `bin/rustc`, and then it chooses a toolchain by the folder it is started in, as
# rustup does: the name or path in the nearest `rust-toolchain`, else the name in the file `default`
# beside `bin`. As `toolchains/<version>/bin/rustc` it is that version. Each start adds a line to the
# file `starts`. The file `rustup-version` makes it another rustup than 1.29.3. One before 1.28
# installs a toolchain that is missing, and adds its name to the file `downloads`.
me=$(basename "$0")
self="$0"
# A link from another folder leads to the rustup, and the link to this file does not count.
while [ -L "$self" ]; do
    next=$(readlink "$self")
    case "$next" in
    */fake_rustup.sh) break ;;
    esac
    self="$next"
done
bin=$(dirname "$self")
home=$(dirname "$bin")
echo "$me $*|$PWD|install=$RUSTUP_AUTO_INSTALL|toolchain=$RUSTUP_TOOLCHAIN" >> "$home/starts"
case "$home" in
*/toolchains/*)
    version=$(basename "$home")
    ;;
*)
    rustup=$(cat "$home/rustup-version" 2> /dev/null || echo 1.29.3)
    [ "$me $*" = "rustup --version" ] && echo "rustup $rustup (0 2026-01-01)"
    version=$(cat "$home/default" 2> /dev/null)
    folder="$PWD"
    while [ "$folder" != / ]; do
        if [ -f "$folder/rust-toolchain" ]; then
            version=$(cat "$folder/rust-toolchain")
            break
        fi
        folder=$(dirname "$folder")
    done
    # Tests run with the variable of the real rustup, so only a path counts.
    case "$RUSTUP_TOOLCHAIN" in
    /*) version="$RUSTUP_TOOLCHAIN" ;;
    esac
    if [ -z "$version" ]; then
        echo "error: rustup could not choose a version of $me to run, because one wasn't specified explicitly, and no default is configured." >&2
        echo "help: run 'rustup default stable' to download the latest stable release of Rust and set it as your default toolchain." >&2
        exit 1
    fi
    case "$version" in
    /*) toolchain="$version" ;;
    *)
        toolchain="$home/toolchains/$version"
        case "$rustup" in
        1.2[0-7].*)
            if [ ! -d "$toolchain" ]; then
                echo "$version" >> "$home/downloads"
                mkdir -p "$toolchain"
            fi
            ;;
        esac
        ;;
    esac
    if [ ! -d "$toolchain" ]; then
        echo "error: toolchain '$version' is not installed" >&2
        echo "help: run \`rustup toolchain install\` to install it" >&2
        exit 1
    fi
    ;;
esac
case "$*" in
"--print sysroot") echo "$toolchain" ;;
"-vV") printf 'rustc %s (0 2026-01-01)\nbinary: rustc\nhost: x86_64-unknown-linux-gnu\nrelease: %s\n' "$version" "$version" ;;
"--version") [ "$me" = rustup ] || echo "$me $version (0 2026-01-01)" ;;
"show active-toolchain") echo "$version (overridden by '$folder/rust-toolchain')" ;;
esac
