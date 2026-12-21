#!/bin/sh
# Signs and publishes a release that the release workflow left as a draft. It runs on the
# machine that holds the secret key, which never enters this repository.
#
#   scripts/release.sh vX.Y.Z [--key PATH]
#
# It downloads the draft's SHA256SUMS, signs it with minisign under the trusted comment
# "chaos vX.Y.Z", checks the signature against release/minisign.pub, and uploads
# SHA256SUMS.minisig with the install.sh of the tag, with the release key filled in. Only after
# you type the version again does it publish the draft. The key is ~/.minisign/chaos.key unless
# --key names another, and a key inside this repository is refused.

set -eu

root=$(cd "$(dirname "$0")/.." && pwd -P)
# Every gh call names it, so none depends on the folder this runs in or on its git remotes.
repo="AraneaDev/chaos"
work=""

cleanup() {
    if [ -n "$work" ]; then
        rm -rf "$work"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

fail() {
    printf 'release: %s\n' "$1" >&2
    exit 1
}

usage() {
    printf 'usage: scripts/release.sh vX.Y.Z [--key PATH]\n' >&2
    exit 2
}

version=""
key="${HOME:?HOME is not set}/.minisign/chaos.key"
while [ $# -gt 0 ]; do
    case "$1" in
        --key)
            [ $# -ge 2 ] || usage
            key=$2
            shift
            ;;
        --key=*) key=${1#--key=} ;;
        -h | --help) usage ;;
        -*) usage ;;
        *)
            [ -z "$version" ] || usage
            version=$1
            ;;
    esac
    shift
done
[ -n "$version" ] || usage

public="$root/release/minisign.pub"
[ -f "$public" ] ||
    fail "release/minisign.pub is missing. Make the key first, as release/README.md says."

printf '%s\n' "$version" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ||
    fail "'$version' is not a version in the form vX.Y.Z."
crate=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
[ "v$crate" = "$version" ] ||
    fail "$version is not the version in Cargo.toml, which is v$crate."
git -C "$root" rev-parse -q --verify "refs/tags/$version" >/dev/null ||
    fail "there is no tag $version in this repository."

# The secret key, with every link followed, must lie outside the repository.
[ -f "$key" ] || fail "there is no secret key at $key. Name it with --key PATH."
case "$key" in
    /*) ;;
    *) key="$(pwd -P)/$key" ;;
esac
resolved=$(cd "$(dirname "$key")" && pwd -P)/$(basename "$key")
if real=$(readlink -f "$key" 2>/dev/null) && [ -n "$real" ]; then
    :
else
    real=$resolved
fi
for path in "$resolved" "$real"; do
    case "$path" in
        "$root"/*) fail "the secret key $key is inside the repository. Keep it outside, such as in ~/.minisign." ;;
    esac
done

command -v minisign >/dev/null 2>&1 || fail "minisign is not on the PATH."
command -v gh >/dev/null 2>&1 || fail "gh is not on the PATH."

pubkey=$(sed -n 2p "$public")
printf '%s\n' "$pubkey" | grep -Eq '^[A-Za-z0-9+/]+={0,2}$' ||
    fail "the second line of release/minisign.pub is not a minisign public key."
# The installer is taken from the tag, never from the working tree, which may be on another
# branch or have edits: install.sh is the one release file the signature does not cover.
tagged_installer() {
    git -C "$root" show "refs/tags/$version:install.sh"
}
tagged_installer >/dev/null 2>&1 || fail "the tag $version has no install.sh."
[ "$(tagged_installer | grep -c '^RELEASE_KEY=""$')" = 1 ] ||
    fail "install.sh at the tag $version does not have exactly one empty RELEASE_KEY line."

draft=$(gh release view "$version" -R "$repo" --json isDraft --jq .isDraft) ||
    fail "there is no release $version in $repo on GitHub. Push the tag and wait for the release workflow."
[ "$draft" = true ] || fail "the release $version is no draft any more, so it is not signed again."

work=$(mktemp -d "${TMPDIR:-/tmp}/chaos-release.XXXXXX")
gh release download "$version" -R "$repo" --pattern SHA256SUMS --dir "$work" ||
    fail "could not download SHA256SUMS of the draft $version."
for asset in chaos-x86_64-linux chaos-aarch64-linux chaos-aarch64-macos chaos-x86_64-macos; do
    awk -v name="$asset" 'substr($0, 67) == name { found = 1 } END { exit !found }' \
        "$work/SHA256SUMS" || fail "SHA256SUMS of the draft does not list $asset."
done
printf 'SHA256SUMS of the draft %s:\n' "$version"
cat "$work/SHA256SUMS"

comment="chaos $version"
minisign -S -s "$key" -m "$work/SHA256SUMS" -t "$comment" ||
    fail "minisign could not sign SHA256SUMS."
signature="$work/SHA256SUMS.minisig"
if ! minisign -Vm "$work/SHA256SUMS" -x "$signature" -p "$public"; then
    fail "the new signature does not hold under release/minisign.pub. Nothing was uploaded."
fi
[ "$(sed -n 3p "$signature")" = "trusted comment: $comment" ] ||
    fail "the signature does not carry the trusted comment '$comment'. Nothing was uploaded."
case "$(sed -n 2p "$signature")" in
    RU*) ;;
    *) fail "minisign wrote a legacy signature, which Chaos refuses. Use minisign 0.10 or newer." ;;
esac

# The installer for this release: the copy at the tag with only the key line filled in.
tagged_installer >"$work/install.tagged" || fail "could not read install.sh at the tag $version."
awk -v line="RELEASE_KEY=\"$pubkey\"" '$0 == "RELEASE_KEY=\"\"" { print line; next } { print }' \
    "$work/install.tagged" >"$work/install.sh"

gh release upload "$version" -R "$repo" "$signature" "$work/install.sh" --clobber ||
    fail "could not upload the signature and install.sh to the draft $version."

printf 'The draft %s now has its signature and installer.\n' "$version"
printf 'Type the version again to publish it: '
answer=""
read -r answer || true
if [ "$answer" != "$version" ]; then
    fail "not published: you typed '$answer', not $version. The draft keeps its signature; run this again to publish."
fi
gh release edit "$version" -R "$repo" --draft=false || fail "could not publish the draft $version."
printf 'Published %s.\n' "$version"
