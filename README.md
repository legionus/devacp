# devacp

A security-focused **Ratatui TUI cockpit** for **Agent Client Protocol (ACP)**
coding agents, pairing isolated agent runtimes with an embedded git-aware **MCP**
server and reproducible build sandboxes.

```text
  Host (editor, git diff, GPG/SSH keys)
  ┌─────────────────────────────────────────────────────────┐
  │  devacp (foreground TUI, SQLite history, checkpoints)   │
  └───────────────┬─────────────────────────┬───────────────┘
                  │ ACP                     │ podman / qemu / ssh / local
                  ▼                         ▼
  ┌───────────────────────────┐   ┌───────────────────────────┐
  │  Isolated Agent Runtime   │   │  Build Sandbox            │
  │  (host/podman/ssh/ollama) │   │  (repo + optional refs    │
  │  • No source tree mount   │   │   and skills mounted)     │
  │  • No host keys           │   │  • Network off by default │
  │  • Repo via MCP only      │   │  • No agent auth tokens   │
  └───────────────────────────┘   └───────────────────────────┘
```

## Features

- **Zero-config startup & agent runtimes:** Launch without a pre-existing config; inspect built-in ACP recipes, build isolated Podman agent images on demand, or run agents locally, over SSH, or via native Ollama.
- **Repo-first TUI cockpit:** Opening `devacp` inside a git repository jumps straight into that workspace, backed by persistent SQLite history, full-text search, and repo-scoped memory notes.
- **Reproducible build sandboxes:** Run build and test commands inside isolated Podman containers, Linux/FreeBSD cross-arch QEMU VMs, SSH hosts, or locally, with per-worktree build directory isolation and live status tracking.
- **Read-only reference trees & curated skills:** Attach secondary repositories (e.g. kernel headers) strictly read-only and expose reusable skill directories to both the agent and sandboxes.
- **Controlled edits & git checkpoints:** Default mode is read-only inspection; edit mode unlocks approval-gated changes with automatic working-tree checkpoints and conflict-aware rollback.
- **Mid-task agent switching:** Switch coding agents without tearing down active sandboxes, checkpoints, reference trees, or session history, carrying over a compact handoff summary.
- **Untrusted-agent threat model:** Path and symlink containment, `.git/` isolation, argument-injection defense, terminal escape/BiDi sanitization, bounded I/O, no auto-approved permissions, and `#![forbid(unsafe_code)]`.

## Requirements

| Category | Requirement |
| --- | --- |
| Build | Rust 1.96+ (MSRV) |
| Optional runtimes | Podman (agent/sandbox containers), QEMU + `virtiofsd` (Linux/FreeBSD VMs), OpenSSH (remote hosts & VM access) |
| System SQLite | `libsqlite3-dev` only when building with `--no-default-features` (bundled by default) |

## Quick Start

```bash
# Build
cargo build --release --locked

# Open the TUI cockpit inside a git repository
./target/release/devacp

# Inspect built-in ACP recipes and optionally build a Podman agent image
./target/release/devacp agent list
./target/release/devacp agent build opencode

# Verify ACP handshake, MCP attachment, and optional sandbox
./target/release/devacp check --agent opencode --repo .
```

## Documentation

Full guides and reference documentation live in **[docs/README.md](docs/README.md)**.

See [config/devacprc](config/devacprc) for a ready-to-run example configuration and [AGENTS.md](AGENTS.md) for mandatory contributor rules.

## License

Licensed under the **GNU General Public License v2.0 or later** (`GPL-2.0-or-later`). See [`LICENSE`](LICENSE).
