#!/bin/sh
# Installs Chaos, the mutation testing tool, for the user who runs it. It never asks for root.
#
#   curl -fsSL https://github.com/AraneaDev/chaos/releases/latest/download/install.sh | sh
#   sh install.sh [--dir DIR] [--version vX.Y.Z] [--from-source [--source URL]] [--yes]
#                 [--code-folder DIR]
#
# It downloads the binary for this machine with SHA256SUMS and SHA256SUMS.minisig, and places
# the binary only when the minisign signature over SHA256SUMS holds under the key below and the
# binary matches its line in SHA256SUMS. The signature is checked with minisign when it is on
# the PATH, else with OpenSSL 3. With --from-source it builds Chaos with cargo instead, from
# the newest release tag (or --version) of the repository or folder that --source names, else
# of GitHub; a local folder without a release tag is built from its HEAD. Then it runs `chaos check`
# and hands over to `chaos setup`, which asks before every change.
#
# CHAOS_RELEASE_URL, when set, is the folder the three files are fetched from.

# The release public key, the second line of release/minisign.pub. The release script fills it
# in; with it empty, every download is refused.
RELEASE_KEY=""

set -eu

DEFAULT_URL="https://github.com/AraneaDev/chaos/releases/latest/download"
TAG_URL="https://github.com/AraneaDev/chaos/releases/download"
SOURCE_URL="https://github.com/AraneaDev/chaos"

tmp=""
partial=""

cleanup() {
    if [ -n "$partial" ]; then
        rm -f "$partial"
    fi
    if [ -n "$tmp" ]; then
        rm -rf "$tmp"
    fi
}

say() {
    printf '%s\n' "$*"
}

fail() {
    printf 'chaos install: %s\n' "$*" >&2
    exit 1
}

usage() {
    say "Usage: install.sh [--dir DIR] [--version vX.Y.Z] [--from-source [--source URL]] [--yes] [--code-folder DIR]"
    say ""
    say "  --dir DIR          install chaos into DIR (default: ~/.local/bin)"
    say "  --version vX.Y.Z   install that release instead of the newest"
    say "  --from-source      build Chaos with cargo instead of downloading the binary"
    say "  --source URL       with --from-source: the git repository or local folder to build"
    say "                     (default: $SOURCE_URL)"
    say "  --yes              answer yes to every setup step"
    say "  --code-folder DIR  the folder that holds your code, passed on to chaos setup"
}

from_source_hint() {
    say "To build Chaos from source instead, run the installer again with --from-source (it needs Rust)."
}

# One release version: vX.Y.Z with no leading zeros and nothing after it.
valid_version() {
    printf '%s\n' "$1" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
}

# The release asset for this machine, or nothing. Apple Silicon running this shell under
# Rosetta reports x86_64, so the arm64 binary is taken when the shell is translated.
pick_asset() {
    os=$(uname -s)
    arch=$(uname -m)
    if [ "$os" = Darwin ] && [ "$arch" = x86_64 ] &&
        [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        arch=arm64
    fi
    case "$os:$arch" in
        Linux:x86_64) asset=chaos-x86_64-linux ;;
        Linux:aarch64 | Linux:arm64) asset=chaos-aarch64-linux ;;
        Darwin:arm64) asset=chaos-aarch64-macos ;;
        Darwin:x86_64) asset=chaos-x86_64-macos ;;
        *) asset="" ;;
    esac
}

# Whether $1 is plain http to this machine itself: 127.0.0.1, localhost or [::1], with an
# optional port and nothing else in the authority, so no user name can hide another host.
loopback_http() {
    case "$1" in
        http://*) ;;
        *) return 1 ;;
    esac
    rest=${1#http://}
    authority=${rest%%/*}
    [ "$authority" != "$rest" ] || return 1
    case "$authority" in
        *@*) return 1 ;;
    esac
    host=$authority
    case "$authority" in
        \[::1\]:*) port=${authority#\[::1\]:} host="[::1]" ;;
        \[::1\]) port="" ;;
        *:*) port=${authority#*:} host=${authority%%:*} ;;
        *) port="" ;;
    esac
    case "$host" in
        127.0.0.1 | localhost | "[::1]") ;;
        *) return 1 ;;
    esac
    case "$port" in
        *[!0-9]*) return 1 ;;
    esac
    case "$authority" in
        *:) return 1 ;;
    esac
    return 0
}

# curl with HTTPS only, redirects included. Plain http only to this machine itself, which the
# tests use, and then without following any redirect.
fetch() {
    if loopback_http "$1"; then
        curl -fsS --proto '=http' "$1" -o "$2"
        return
    fi
    case "$1" in
        https://*) ;;
        *) fail "refusing to download from $1: only https, or plain http to 127.0.0.1, localhost or [::1]." ;;
    esac
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 "$1" -o "$2"
}

size_of() {
    wc -c <"$1" | tr -d ' '
}

hex_of() {
    od -An -tx1 "$1" | tr -d ' \n'
}

# Bytes $2 to $2+$3 of file $1 into file $4.
cut_bytes() {
    dd if="$1" of="$4" bs=1 skip="$2" count="$3" 2>/dev/null
}

b64_decode() {
    printf '%s' "$1" | openssl base64 -d -A >"$2" 2>/dev/null
}

# Checks with OpenSSL what `minisign -V` checks for a prehashed signature: the key id, the
# Ed25519 signature over the BLAKE2b-512 hash of the file, and the global signature over the
# signature bytes and the trusted comment.
verify_with_openssl() {
    file=$1
    sigline=$2
    comment=$3
    globalsig=$4
    v="$tmp/verify"
    mkdir "$v"
    b64_decode "$RELEASE_KEY" "$v/key" || fail "the release key in this script cannot be read."
    [ "$(size_of "$v/key")" = 42 ] || fail "the release key in this script cannot be read."
    b64_decode "$sigline" "$v/sig" || fail "the signature cannot be read."
    [ "$(size_of "$v/sig")" = 74 ] || fail "the signature cannot be read."
    b64_decode "$globalsig" "$v/global" || fail "the signature cannot be read."
    [ "$(size_of "$v/global")" = 64 ] || fail "the signature cannot be read."

    cut_bytes "$v/key" 0 2 "$v/key.alg"
    cut_bytes "$v/key" 2 8 "$v/key.id"
    cut_bytes "$v/key" 10 32 "$v/key.raw"
    cut_bytes "$v/sig" 0 2 "$v/sig.alg"
    cut_bytes "$v/sig" 2 8 "$v/sig.id"
    cut_bytes "$v/sig" 10 64 "$v/sig.raw"
    # "Ed" and "ED" as bytes.
    [ "$(hex_of "$v/key.alg")" = 4564 ] || fail "the release key in this script is not an Ed25519 minisign key."
    [ "$(hex_of "$v/sig.alg")" = 4544 ] ||
        fail "SHA256SUMS.minisig is not a prehashed minisign signature (a legacy one is refused)."
    [ "$(hex_of "$v/sig.id")" = "$(hex_of "$v/key.id")" ] ||
        fail "SHA256SUMS.minisig was made with another key: its key id is not the one in this script."

    # An Ed25519 public key in DER: the SubjectPublicKeyInfo prefix, then the 32 key bytes.
    {
        printf '\060\052\060\005\006\003\053\145\160\003\041\000'
        cat "$v/key.raw"
    } >"$v/key.der"

    openssl dgst -blake2b512 -binary "$file" >"$v/hash" 2>/dev/null ||
        fail "this openssl cannot compute BLAKE2b-512, so the signature cannot be checked."
    openssl pkeyutl -verify -pubin -keyform DER -inkey "$v/key.der" -rawin \
        -in "$v/hash" -sigfile "$v/sig.raw" >/dev/null 2>&1 ||
        fail "the signature over SHA256SUMS does not hold. Nothing was installed."
    {
        cat "$v/sig.raw"
        printf '%s' "$comment"
    } >"$v/signed-comment"
    openssl pkeyutl -verify -pubin -keyform DER -inkey "$v/key.der" -rawin \
        -in "$v/signed-comment" -sigfile "$v/global" >/dev/null 2>&1 ||
        fail "the signature over the trusted comment does not hold. Nothing was installed."
}

# Sets $checker to minisign or openssl, or refuses before anything is downloaded.
pick_checker() {
    if command -v minisign >/dev/null 2>&1; then
        checker=minisign
        return
    fi
    openssl_found=""
    if command -v openssl >/dev/null 2>&1; then
        openssl_found=$(openssl version 2>/dev/null || true)
        case "$openssl_found" in
            "OpenSSL 3."* | "OpenSSL "[4-9].*)
                checker=openssl
                return
                ;;
        esac
    fi
    say "chaos install: checking the download needs minisign, or OpenSSL 3, and this machine has neither on its PATH." >&2
    if [ -n "$openssl_found" ]; then
        say "The openssl on your PATH is '$openssl_found', which does not count." >&2
    fi
    if [ "$(uname -s)" = Darwin ]; then
        say "Install minisign with 'brew install minisign' and run the installer again." >&2
    else
        say "Install minisign (https://jedisct1.github.io/minisign/, or 'brew install minisign'," >&2
        say "or your package manager's minisign package) and run the installer again." >&2
    fi
    from_source_hint >&2
    exit 1
}

pick_hasher() {
    if command -v sha256sum >/dev/null 2>&1; then
        hasher="sha256sum"
    elif command -v shasum >/dev/null 2>&1; then
        hasher="shasum -a 256"
    else
        fail "checking the download needs sha256sum or shasum, and neither is on your PATH."
    fi
}

sha256_of() {
    $hasher "$1" | cut -d ' ' -f 1
}

download() {
    if [ -n "${CHAOS_RELEASE_URL:-}" ]; then
        base=${CHAOS_RELEASE_URL%/}
    elif [ -n "$version" ]; then
        base="$TAG_URL/$version"
    else
        base=$DEFAULT_URL
    fi
    for name in SHA256SUMS SHA256SUMS.minisig "$asset"; do
        fetch "$base/$name" "$tmp/$name" || fail "could not download $name from $base."
    done

    sigfile="$tmp/SHA256SUMS.minisig"
    sigline=$(sed -n 2p "$sigfile")
    commentline=$(sed -n 3p "$sigfile")
    globalsig=$(sed -n 4p "$sigfile")
    case "$commentline" in
        "trusted comment: "*) comment=${commentline#"trusted comment: "} ;;
        *) fail "SHA256SUMS.minisig has no trusted comment." ;;
    esac
    # Prehashed signatures start with the bytes "ED", which base64 writes as "RU"; the legacy
    # form ("Ed") is refused here as well as in the full check below.
    case "$sigline" in
        RU*) ;;
        *) fail "SHA256SUMS.minisig is not a prehashed minisign signature (a legacy one is refused)." ;;
    esac

    if [ "$checker" = minisign ]; then
        minisign -Vm "$tmp/SHA256SUMS" -x "$sigfile" -P "$RELEASE_KEY" -q >/dev/null ||
            fail "minisign refused the signature over SHA256SUMS. Nothing was installed."
    else
        verify_with_openssl "$tmp/SHA256SUMS" "$sigline" "$comment" "$globalsig"
    fi

    # The comment is signed, so from here on it says which release this is.
    signed=${comment#"chaos "}
    if [ "chaos $signed" != "$comment" ] || ! valid_version "$signed"; then
        fail "the release is signed as '$comment', not as 'chaos vX.Y.Z'. Nothing was installed."
    fi
    if [ -n "$version" ] && [ "$signed" != "$version" ]; then
        fail "you asked for $version, but the release is signed as $signed. Nothing was installed."
    fi

    if grep -Evq '^[0-9a-f]{64}  [^ ]' "$tmp/SHA256SUMS"; then
        fail "SHA256SUMS has a line that is not a checksum and a name. Nothing was installed."
    fi
    expected=$(awk -v name="$asset" 'substr($0, 67) == name { print substr($0, 1, 64) }' "$tmp/SHA256SUMS")
    case "$expected" in
        "") fail "SHA256SUMS does not list $asset. Nothing was installed." ;;
        *"
"*) fail "SHA256SUMS lists $asset more than once. Nothing was installed." ;;
    esac
    [ "$(sha256_of "$tmp/$asset")" = "$expected" ] ||
        fail "the checksum of $asset does not match SHA256SUMS. Nothing was installed."

    say "Checked the signature and checksum of $asset ($signed)."
    place "$tmp/$asset"
}

# Puts $1 at $dir/chaos by a temporary file in the same folder and a rename, so a running
# chaos keeps working and a half-written file never carries the name.
place() {
    partial="$dir/.chaos.install.$$"
    cp "$1" "$partial"
    chmod 0755 "$partial"
    mv -f "$partial" "$dir/chaos"
    partial=""
}

# The newest release tag in the output of `git ls-remote --tags` on stdin. Peeled lines
# (`^{}`) and pre-releases such as v1.2.0-rc1 are left out.
newest_tag() {
    sed -n 's#^[0-9a-f]*[[:space:]][[:space:]]*refs/tags/\(v[0-9.]*\)$#\1#p' |
        grep -E '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' |
        sort -t . -k 1.2,1n -k 2,2n -k 3,3n | tail -n 1 || true
}

build_from_source() {
    if ! command -v cargo >/dev/null 2>&1; then
        say "chaos install: building from source needs Rust, and cargo is not on your PATH." >&2
        say "Get Rust from https://rustup.rs, then run the installer again." >&2
        exit 1
    fi
    command -v git >/dev/null 2>&1 ||
        fail "building from source needs git, and git is not on your PATH."
    tag=$version
    if [ -z "$tag" ]; then
        git ls-remote --tags -- "$source" 'refs/tags/v*' >"$tmp/tags" ||
            fail "could not list the release tags of $source."
        tag=$(newest_tag <"$tmp/tags")
    fi
    if [ -n "$tag" ]; then
        say "Fetching the source of Chaos $tag."
        git clone --quiet --depth 1 --branch "$tag" -- "$source" "$tmp/src" ||
            fail "could not fetch the source of Chaos $tag from $source."
    elif [ "$local_source" = 1 ]; then
        say "The folder $source has no release tag vX.Y.Z, so Chaos is built from its HEAD."
        git clone --quiet --depth 1 -- "$source" "$tmp/src" ||
            fail "could not fetch the source of Chaos from $source."
    else
        fail "$source has no release tag vX.Y.Z to build. Name a tag with --version, or give a local folder with --source."
    fi
    say "Building Chaos. This takes a few minutes."
    # Built into the temporary folder and then placed, so cargo writes nothing beside $dir.
    (cd "$tmp/src" && cargo install --locked --quiet --path . --root "$tmp/root") ||
        fail "the build failed. Nothing was installed."
    place "$tmp/root/bin/chaos"
}

# Only for when setup does not run: setup gives the same advice itself.
path_advice() {
    case ":${PATH:-}:" in
        *":$dir:"*) ;;
        *)
            say ""
            say "$dir is not on your PATH. Add this line to your shell's startup file (~/.profile, ~/.bashrc or ~/.zshrc):"
            say ""
            say "    export PATH=\"$dir:\$PATH\""
            say ""
            return
            ;;
    esac
    found=$(command -v chaos 2>/dev/null || true)
    if [ -n "$found" ] && [ "$found" != "$dir/chaos" ]; then
        say ""
        say "Another chaos comes first on your PATH: $found. Typing chaos runs that one, not $dir/chaos."
        say "Remove it, or put $dir earlier on your PATH."
        say ""
    fi
}

hand_over() {
    "$dir/chaos" check </dev/null || say "chaos check did not finish; see above."
    if [ "$yes" = 1 ]; then
        set -- setup --yes
    else
        set -- setup
    fi
    if [ -n "$code_folder" ]; then
        set -- "$@" --code-folder "$code_folder"
    fi
    code=0
    if (: </dev/tty) 2>/dev/null; then
        "$dir/chaos" "$@" </dev/tty || code=$?
    elif [ "$yes" = 1 ]; then
        "$dir/chaos" "$@" </dev/null || code=$?
    else
        path_advice
        later="$dir/chaos setup"
        if [ -n "$code_folder" ]; then
            later="$later --code-folder \"$code_folder\""
        fi
        say ""
        say "There is no terminal to ask you the setup questions. To set up Chaos, run:"
        say ""
        say "    $later"
        say ""
    fi
    # With 2 setup has left something, and said what. Chaos is installed then.
    [ "$code" = 2 ] || return "$code"
}

main() {
    dir=""
    version=""
    from_source=0
    yes=0
    code_folder=""
    source=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --dir)
                [ $# -ge 2 ] || fail "--dir needs a folder."
                dir=$2
                shift 2
                ;;
            --version)
                [ $# -ge 2 ] || fail "--version needs a version, such as v1.2.3."
                version=$2
                shift 2
                ;;
            --code-folder)
                [ $# -ge 2 ] || fail "--code-folder needs a folder."
                code_folder=$2
                shift 2
                ;;
            --source)
                [ $# -ge 2 ] || fail "--source needs a git repository or a folder."
                source=$2
                shift 2
                ;;
            --from-source)
                from_source=1
                shift
                ;;
            --yes)
                yes=1
                shift
                ;;
            -h | --help)
                usage
                exit 0
                ;;
            *)
                usage >&2
                fail "unknown option: $1"
                ;;
        esac
    done
    if [ -n "$source" ] && [ "$from_source" = 0 ]; then
        fail "--source only goes with --from-source."
    fi
    local_source=0
    if [ -z "$source" ]; then
        source=$SOURCE_URL
    elif [ -d "$source" ]; then
        # git clones a local path without --depth unless it is a file:// URL.
        source="file://$(CDPATH="" cd -- "$source" && pwd -P)" || fail "cannot open the folder $source."
        local_source=1
    fi
    if [ -n "$version" ] && ! valid_version "$version"; then
        fail "--version takes a release version such as v1.2.3, not '$version'."
    fi
    if [ -z "$dir" ]; then
        [ -n "${HOME:-}" ] || fail "HOME is not set; choose a folder with --dir."
        dir="$HOME/.local/bin"
    fi

    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    if [ "$from_source" = 0 ]; then
        pick_asset
        if [ -z "$asset" ]; then
            say "chaos install: there is no ready-made Chaos binary for $os on $arch." >&2
            from_source_hint >&2
            exit 1
        fi
        if [ -z "$RELEASE_KEY" ]; then
            say "chaos install: this copy of install.sh has no release key, so it cannot check a download and refuses every one." >&2
            say "Use the install.sh attached to a release, or build Chaos from source with --from-source." >&2
            exit 1
        fi
        command -v curl >/dev/null 2>&1 || fail "downloading Chaos needs curl, and curl is not on your PATH."
        pick_checker
        pick_hasher
    fi

    mkdir -p "$dir" || fail "cannot make the folder $dir."
    dir=$(CDPATH="" cd -- "$dir" && pwd) || fail "cannot open the folder $dir."
    [ -w "$dir" ] || fail "you cannot write to $dir. Choose a folder of your own with --dir."
    [ ! -d "$dir/chaos" ] || fail "$dir/chaos is a folder; move it out of the way first."
    tmp=$(mktemp -d) || fail "cannot make a temporary folder."

    if [ "$from_source" = 1 ]; then
        build_from_source
    else
        download
    fi
    say "Installed $dir/chaos."
    hand_over
}

main "$@"
