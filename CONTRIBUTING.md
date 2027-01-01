# Contributing to `devacp`

Thank you for contributing to `devacp`.

Before opening a pull request, please read:

- **[AGENTS.md](AGENTS.md)** — mandatory repository rules: code/test separation (`tests/unit/`), `#![forbid(unsafe_code)]`, untrusted-agent threat model, SPDX headers (`GPL-2.0-or-later`), lint policy, theme/config sync, and Linux-kernel-style commit messages with mandatory DCO 1.1 `Signed-off-by` trailers (`git commit -s`).
- **[docs/contributing.md](docs/contributing.md)** — workspace layout, local setup (`make setup`), doc generation (`python3 contrib/gen-docs.py`), verification commands (`make check`, `make test`), and CI gates.
- **[SECURITY.md](SECURITY.md)** — how to report security vulnerabilities privately.
