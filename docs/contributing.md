# Contributing

All mandatory engineering, security, licensing, lint, and commit rules are defined in **[AGENTS.md](../AGENTS.md)**. This guide covers the repository layout and local verification workflow.

## Layout

```text
src/                           Host application and library modules (no inline test bodies)
crates/devacp-common/          Shared pure-Rust sanitization, validation, bounded I/O, and utils
crates/devacp-mcp-worker/      Standalone static MCP worker crate & binary (no inline test bodies)
crates/devacp-provider-ollama/ Standalone native Ollama ACP v1 provider binary (no inline test bodies)
tests/unit/                    Unit tests linked from src/ and crates/*/src/ via #[path = "..."]
tests/                         Black-box integration tests (e2e_cli.rs)
contrib/                       Doc generators (gen-docs.py, gen-keybindings-doc.py) and check-rules.py
docs/                          User and contributor guides (see docs/README.md)
fuzz/                          Out-of-tree cargo-fuzz targets
Makefile                       Builds host binaries + static musl devacp-mcp-worker
```

Key security invariants enforced across the codebase (full checklist in [AGENTS.md](../AGENTS.md)):

- `#![forbid(unsafe_code)]` in `src/lib.rs`, `src/main.rs`, `crates/devacp-common/src/lib.rs`, `crates/devacp-mcp-worker/src/lib.rs`, `crates/devacp-mcp-worker/src/main.rs`, `crates/devacp-provider-ollama/src/main.rs`, and `Cargo.toml`.
- HTTP `/mcp` uses an ephemeral UUID v4 (`122`-bit entropy) Bearer token with constant-time comparison, `Origin` rejection (`403`), `Host` allowlist (`403`), and `4 MiB` body cap.

## Regenerating Docs

After changing `src/rc/default.rc`, `src/rc/commands.rs`, `src/agents/recipes.rs`, or `src/mcp/tools/mod.rs`:

```bash
python3 contrib/gen-docs.py
```

`contrib/gen-keybindings-doc.py` also works standalone for keybindings only.

## Checks & CI Gates

Matches `.github/workflows/ci.yml` and [AGENTS.md](../AGENTS.md):

| Check | Command | Notes |
| --- | --- | --- |
| Toolchain setup | `make setup` | Installs `<arch>-unknown-linux-musl` target, `rustfmt`, and `clippy` via `rustup`; checks `musl-gcc` |
| Build (with static worker) | `make build` / `make release` | Builds host binaries + static `musl` `devacp-mcp-worker` into `target/<profile>/` |
| Rules & doc sync | `python3 contrib/check-rules.py` | SPDX, test layout, lints, theme/config/block/status-bar/preset/docs sync, generated blocks |
| Formatting | `cargo fmt --all -- --check` | Must be clean |
| Clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Zero warnings |
| Unit + integration tests | `cargo test --workspace --locked` | Default features (`bundled-sqlite`) |
| System SQLite build | `cargo test --workspace --locked --no-default-features` | Requires `libsqlite3-dev` |
| MSRV check | `cargo +1.96 check --workspace --locked --all-targets` | Minimum supported Rust `1.96` |
| Supply chain | `cargo deny --locked check` | Advisories, licenses, bans, sources (`deny.toml`) |
| Coverage gate | `cargo llvm-cov report --summary-only --fail-under-lines 80` | CI ratchet floor (`80%` lines, incl. Podman E2E) |
| Infra lint | `hadolint contrib/agents/Containerfile.*` / `actionlint` | Containerfiles & workflows |
| Fuzz smoke | `cargo +nightly fuzz run <target>` (in `fuzz/`) | CI runs 30s per target |

Optional local pre-commit hook:

```bash
pip install pre-commit && pre-commit install
```

## Ignored E2E Tests

Use **`--agent opencode`** (never `agy acp` unless explicitly requested):

```bash
./target/debug/devacp check --config config/devacprc --agent opencode --repo .
cargo test --locked http_mcp_e2e_opencode -- --ignored --nocapture
cargo test --locked --lib podman_sandbox_e2e_prepare_exec_refs_isolation_and_recovery -- --ignored --nocapture
cargo test --locked --test e2e_cli podman_opencode_http_e2e_check -- --ignored --nocapture
```
