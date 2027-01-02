# Make a release

This is how I make a release. The signing key never enters this repository, a workflow or a GitHub secret: GitHub builds the binaries, and the signature is made on the machine that holds the key. How to make and keep the key is in [`release/README.md`](../../release/README.md).

1. Set the version in `Cargo.toml`, `Cargo.lock` and `.claude-plugin/plugin.json`, and write what changed in `CHANGELOG.md`. That goes to `main` through a pull request.
2. Wait until the checks on `main` are green for the merged commit. Then tag it with `git tag vX.Y.Z COMMIT` and push the tag with `git push origin vX.Y.Z`. That starts the release workflow. It refuses a commit that is not on `main` or not green there, and tests nothing again. It checks that the tag is the version in `Cargo.toml`, builds the four binaries, writes `SHA256SUMS` and leaves them in a draft release. It signs nothing.
3. On `main`, with the tag, run `scripts/release.sh vX.Y.Z` (or with `--key PATH` when the key is not `~/.minisign/chaos.key`). It checks the version and the tag, downloads the draft's `SHA256SUMS`, signs it under the trusted comment `chaos vX.Y.Z`, checks that signature against `release/minisign.pub`, and uploads `SHA256SUMS.minisig` and a copy of `install.sh` with the release key filled in. A key inside the repository is refused.
4. Type the version again when the script asks. Only then is the draft published. Anything else leaves it a draft, with its signature, and you can run the script again.

Until 1.0.0 every release raises only the last number: 0.0.1, 0.0.2 and so on. The site goes online after every change to `docs/` or `website/` on `main`, without a release.

When there is no draft, run the failed jobs of the workflow `release` again.
