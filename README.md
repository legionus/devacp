# devacp

A security-focused **Ratatui TUI cockpit** for **Agent Client Protocol (ACP)**
coding agents, pairing isolated agent runtimes with an embedded git-aware **MCP**
server and reproducible build sandboxes.

```text
  ┌────────────────────────────────────────────────────────────┐
  │ devacp (host TUI cockpit — approvals, checkpoints, SQLite) │
  └─┬────────────┬──────────────────────────┬──────────────────┘
    │            │ ACP (stdio)              │ NDJSON stdio
    │            │ MCP (HTTP + token)       │ (fail-closed)
    │            ▼                          ▼
    │          ┌──────────────────────────┐ ┌──────────────────┐
    │          │ Isolated Agent           │ │ MCP Workers      │
    │          │ (podman / ssh / ollama)  │ │ (Podman)         │
    │          │ • Auth dirs only         │ │ • RO: repo_*,    │
    │          │ • No source tree mount   │ │   skill          │
    │          │                          │ │ • RW: repo_edit  │
    │          │                          │ │ • net=none       │
    │          └──────────────────────────┘ └──────────────────┘
    │
    │ podman / qemu / ssh (edit mode)
    ▼
  ┌────────────────────────────────────────────────────────────┐
  │ Build Sandbox                                              │
  │ • Clean toolchain, /work + optional /refs:ro & /skills:ro  │
  │ • network=none by default, no agent auth tokens            │
  └────────────────────────────────────────────────────────────┘
```

See [docs/architecture.md](docs/architecture.md) for the full isolation model, privilege matrix, and request flows.

## Features

- **Zero-config startup & agent runtimes:** Launch without a pre-existing config; inspect built-in ACP recipes, build isolated Podman agent images on demand, or run agents over SSH or via native Ollama.
- **Repo-first TUI cockpit:** Opening `devacp` inside a git repository jumps straight into that workspace, backed by persistent SQLite history, full-text search, and repo-scoped memory notes.
- **Reproducible build sandboxes:** Run build and test commands inside isolated Podman containers, Linux/FreeBSD cross-arch QEMU VMs, or SSH hosts, with per-worktree build directory isolation and live status tracking.
- **Read-only reference trees & curated skills:** Attach secondary repositories (e.g. kernel headers) strictly read-only and expose reusable skill directories to both the agent and sandboxes.
- **Controlled edits & git checkpoints:** Default mode is read-only inspection; edit mode unlocks approval-gated changes with automatic working-tree checkpoints and conflict-aware rollback.
- **Mandatory isolated MCP workers (Podman):** Unattended read-only tools (`repo_*`, `skill`) always run fail-closed inside a hardened `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL` Podman container. In `edit` mode, `repo_edit` runs in a separate hardened Podman edit worker with `/work/.git` masked and no `/tmp`, while approvals, git checkpoints, `git_commit`, and sandbox execution stay behind per-action TUI gates.
- **Mid-task agent switching:** Switch coding agents without tearing down active sandboxes, checkpoints, reference trees, or session history, carrying over a compact handoff summary.
- **Untrusted-agent threat model:** Path and symlink containment, `.git/` isolation, argument-injection defense, terminal escape/BiDi sanitization, bounded I/O, no auto-approved permissions, and `#![forbid(unsafe_code)]`.

## Requirements

| Category | Requirement |
| --- | --- |
| Build | Rust 1.96+ (MSRV), GNU Make, `musl-tools` + `<arch>-unknown-linux-musl` target (for static `devacp-mcp-worker`) |
| Required runtime | Podman (mandatory isolated MCP read-only and edit workers; default agent & sandbox runtime) |
| Optional runtimes | QEMU + `virtiofsd` (Linux/FreeBSD VMs), OpenSSH (remote hosts & VM access), Ollama (local provider binary) |
| System SQLite | `libsqlite3-dev` only when building with `--no-default-features` (bundled by default) |

## Installation

### Prebuilt binaries

Download a release archive from [GitHub Releases](https://github.com/legionus/devacp/releases), place `devacp` (plus `devacp-provider-ollama` if using the native Ollama runtime) in a directory on `$PATH` (for example `/usr/local/bin` or `~/.local/bin`), and place the static `devacp-mcp-worker` binary either next to `devacp`, in `/usr/libexec/devacp/`, or on `$PATH`.

### From source (Makefile / Cargo)

```bash
# One-time rustup target & component setup (musl target, rustfmt, clippy)
make setup

# Build host binaries (devacp, devacp-provider-ollama) and static musl devacp-mcp-worker
make release

# Install into PREFIX (default /usr/local; supports DESTDIR and LIBEXECDIR)
sudo make install

# Minimal devacp build without bundled SQLite (requires libsqlite3-dev)
make worker-release
cargo build --release --locked -p devacp --no-default-features
```

`devacp` locates `devacp-mcp-worker` via `DEVACP_MCP_WORKER_BIN`, next to the `devacp` binary, under the configured `LIBEXECDIR/devacp`, `/usr/libexec/devacp`, `/usr/lib/devacp`, or `$PATH`. When using the native `ollama` runtime, keep `devacp-provider-ollama` on `$PATH` or in the same directory as `devacp`.

### Configuration (optional)

`devacp` works zero-config out of the box. To start from the stock presets (`agents/`, `sandboxes/`, `theme.rc`), copy [config/](config/) to `${XDG_CONFIG_HOME:-~/.config}/devacp/` (or `/usr/share/devacp/`).

## Quick Start

```bash
# Open the TUI cockpit inside a git repository
devacp

# Inspect built-in ACP recipes and optionally build a Podman agent image
devacp agent list
devacp agent build opencode

# Verify ACP handshake, MCP attachment, and optional sandbox
devacp check --agent opencode --repo .
```

## Documentation

Full guides and reference documentation live in **[docs/README.md](docs/README.md)**.

See [config/devacprc](config/devacprc) for a ready-to-run example configuration and [AGENTS.md](AGENTS.md) for mandatory contributor rules.

## License

Licensed under the **GNU General Public License v2.0 or later** (`GPL-2.0-or-later`). See [`LICENSE`](LICENSE).
