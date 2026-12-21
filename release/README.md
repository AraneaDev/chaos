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

Sign the exact bytes of the listing, next to the binaries:

```sh
sha256sum chaos-x86_64-linux chaos-aarch64-linux chaos-aarch64-macos chaos-x86_64-macos > SHA256SUMS
minisign -S -s ~/.minisign/chaos.key -m SHA256SUMS
```

That writes `SHA256SUMS.minisig`. Upload the binaries, `SHA256SUMS` and `SHA256SUMS.minisig`.
Chaos accepts prehashed signatures, which is what `minisign -S` writes, and refuses the legacy
unhashed form.
