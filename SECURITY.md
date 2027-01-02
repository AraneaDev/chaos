# Security

Please do not open a public issue for a security problem. Use [**Report a vulnerability**](https://github.com/AraneaDev/chaos/security/advisories/new) on the Security tab of the repository, and include the output of `chaos --version` and the steps to reproduce it.

Only the latest release gets fixes.

## What Chaos does not protect against

- Chaos runs the tests of a project as normal programs, in a copy of it. The copy does not stop a test that means harm. For code you do not trust, run Chaos in a container or a virtual machine.
- A project decides which tests run, but not which folders Chaos may copy or which interpreter it starts from outside the project. Those are in your own settings file. A way around that is a security problem, so please report it.
- What the signature on a release protects, and what it does not, is in [the release key](docs/get-started/installation.md#the-release-key).
