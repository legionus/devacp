# Contributing & Architecture Rules

Mandatory repository rules are codified in [`AGENTS.md`](../AGENTS.md). Please
follow these engineering constraints for all pull requests and patches.

## Repository Layout

```text
src/            Application and library modules (no inline test bodies)
tests/unit/     Unit test modules linked from src/ via #[path = "..."]
tests/          Optional black-box integration tests
docs/           User and contributor documentation
```

The per-module responsibility table lives in [Module Map](module-map.md); the
runtime topology and isolation model in [Architecture](architecture.md).

### Code & Test Separation

- Do not place inline `#[cfg(test)] mod tests { ... }` blocks inside `src/`.
- Place unit tests in `tests/unit/<module>.rs` (or `tests/unit/<pkg>_<module>.rs`
  for nested modules) and link them from the corresponding source file:

```rust
#[cfg(test)]
#[path = "../tests/unit/<module>.rs"]
mod tests;
```

## Safety & Security Model

- **`#![forbid(unsafe_code)]`** is enforced both at the crate root
  (`src/main.rs`) and in `Cargo.toml`. Do not introduce `unsafe` without prior
  discussion and explicit approval from the maintainer.
- **Untrusted agent threat model:** Every ACP/MCP agent connected to `devacp`
  must be treated as untrusted:
  - **Path & symlink containment:** Canonicalize user/agent paths (or nearest
    existing ancestor) against `repo.root` and block access to `.git/`
    internals.
  - **Command & argument injection defense:** Never spawn external tools via
    `sh -c`; validate git revisions against leading `-`, control characters,
    whitespace, and `:` object syntax; separate positional paths with `--` and
    pass `--no-ext-diff --no-textconv`.
  - **Terminal sanitization:** Strip CSI, OSC, DCS, SOS, PM, APC, 8-bit C1,
    control characters, and Unicode BiDi override characters across streaming
    boundaries via `TerminalSanitizer` / `sanitize_single_line`.
  - **HTTP MCP hardening:** Protect the embedded `/mcp` endpoint with an
    ephemeral 256-bit Bearer token (constant-time check), `Origin` rejection
    (`403`), `Host` allowlist (`403`), and `4 MiB` request body limit. Never
    log Bearer tokens.
  - **Bounded I/O:** Enforce line/file/match/diff limits on JSON-RPC streams,
    `stderr`, and MCP tool outputs.
  - **Least privilege:** Keep host ACP `fs` and `terminal` capabilities disabled
    and never auto-approve `session/request_permission`.
  - **Clean `stdout` in `mcp-serve`:** Reserve `stdout` exclusively for
    JSON-RPC 2.0 frames; direct all logging to `stderr` or `--log-file`.

## No Code Duplication (DRY & Shared Modules)

- Do not copy-paste non-trivial logic, parsers, validators, bounded I/O helpers,
  CLI option groups, or TUI modal/widget logic across files.
- Extract shared utilities into dedicated modules (`src/util.rs`, `src/io_util.rs`,
  `src/sanitize.rs`) or shared package helpers, and audit modified code for
  duplication before committing.
- Keep abstractions pragmatic: avoid forcing unrelated trivial one-liners
  (such as distinct `serde` field defaults) into artificial wrappers.

## Running Checks & E2E Tests

Run the repository rule checks (SPDX headers, test placement, forbidden
lint suppressions, theme key sync, markdown links) before submitting:

```bash
python3 contrib/check-rules.py
```

Optionally, install the pre-commit hook that runs the same checks
automatically before every commit:

```bash
pip install pre-commit && pre-commit install
```

Run the unit suite, strict linter, and debug build before submitting changes:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build
```

For manual or ignored E2E ACP checks, use **`--agent opencode`**
(`opencode acp`) rather than `agy acp` so Antigravity quota is not spent:

```bash
./target/debug/devacp check --config config/devacprc --agent opencode --repo .
cargo test http_mcp_e2e_opencode -- --ignored --nocapture
```

## Licensing & Commit Style

- The project is licensed under **`GPL-2.0-or-later`** (see [`LICENSE`](../LICENSE)).
- Every Rust file in `src/` and `tests/` must begin with:

```rust
// SPDX-License-Identifier: GPL-2.0-or-later
```

- Write commit messages in English, Linux kernel style (`<scope>: <summary>`
  subject, blank line, body wrapped at ~72 characters explaining *why* the
  change is needed).
- Sign off every commit per the Developer Certificate of Origin (DCO 1.1)
  using `git commit -s` (`Signed-off-by: Full Name <email>`).
