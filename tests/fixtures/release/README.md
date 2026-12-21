# Test fixtures for release checking

Everything here is for tests only. None of it is a real release key or a real release.

- `test.pub` is a throwaway public key, and `other.pub` a second one, for the case of a
  signature by another key.
- `SHA256SUMS` lists `chaos-x86_64-linux` (the fixture asset next to it) and a second, made-up
  name. `SHA256SUMS.minisig` is its signature by the key in `test.pub`.
- `other.minisig` is a signature over the same `SHA256SUMS` by the key in `other.pub`.

Both key pairs were generated once with the `minisign` crate in a throwaway program outside the
repository, and the secret keys were never written to disk. Only the public keys and the signatures
are committed. To change a fixture, make new keys and sign again the same way.

`update/` is the release that `tests/update.rs` serves, with its own throwaway key pair made the
same way. `update.pub` is the key, `chaos-x86_64-linux` the asset and `SHA256SUMS` lists it.
`SHA256SUMS.minisig` signs that listing with the trusted comment `chaos v2.0.0`, and
`odd.minisig` signs the same listing with `chaos v2.0.0-rc.1`, a version in a form Chaos refuses.

`install/` is the release that `tests/install.rs` serves to `install.sh`, with its own throwaway
key pair made the same way. `install.pub` is the key, and the tests put its second line into a
copy of the script. `chaos-x86_64-linux` is a stand-in shell script that records how it was called.
`SHA256SUMS.minisig` signs the listing with `chaos v3.0.0`, `odd.minisig` with `chaos v3.0.0-rc.1`,
and `other.minisig` signs it with `chaos v3.0.0` under a second key whose public half was never
kept, for a signature by a key the script does not trust.
