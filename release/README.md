# Release key

Chaos accepts a download only when its minisign signature over `SHA256SUMS` holds and its
checksum matches. The public key for that check is `release/minisign.pub`, and `build.rs` reads
it into the binary at build time.

## Make the key

Make the key pair once, with the secret key outside this repository:

```sh
minisign -G -p release/minisign.pub -s ~/.minisign/chaos.key
```

Then commit `release/minisign.pub`. The secret key never enters the repository, not in a
fixture, not in a workflow, not as a secret value in a file. It stays on the machine that signs
releases.

## Without the file

A build without `release/minisign.pub` has no release key and refuses every download, with a
message that names the file. Add the file and build again: `build.rs` reruns when the file
appears or changes.

## Sign a release

`scripts/release.sh vX.Y.Z` does this for a draft that the release workflow made: it downloads
`SHA256SUMS`, signs it with the key, checks the signature against `release/minisign.pub`, uploads
`SHA256SUMS.minisig` and an `install.sh` with the key filled in, and publishes the draft once you
type the version again. It takes the key from `~/.minisign/chaos.key`, or from `--key PATH`, and
refuses a key inside this repository.

By hand, it signs the exact bytes of the listing, under the version as trusted comment:

```sh
minisign -S -s ~/.minisign/chaos.key -m SHA256SUMS -t "chaos vX.Y.Z"
```

That writes `SHA256SUMS.minisig`. Chaos and `install.sh` read the version of a release from that
trusted comment, so it is exactly `chaos vX.Y.Z`. Chaos accepts prehashed signatures, which is
what `minisign -S` writes from version 0.10 on, and refuses the legacy unhashed form.

## Keep the key

Keep `~/.minisign/chaos.key` and its password out of every repository, sync folder and CI
secret. Back it up offline. Without it, no further release can be signed under this public key,
and a new key means a new `release/minisign.pub` that older binaries do not know.
