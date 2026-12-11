# devacp

A security-focused **Ratatui TUI cockpit** for **Agent Client Protocol (ACP)**
coding agents, combining isolated agent runtimes, an embedded git-aware **Model
Context Protocol (MCP)** server (`devacp-repo`), and clean build environments.

## Features

- **Topology-2 isolation:** Run host tools (`vim`, `git diff`, GPG/SSH keys) on the host while ACP agents (`agy`, `opencode`, `gemini`, `claude-acp`, `codex-acp`) run locally or inside project-agnostic Podman containers / SSH hosts connected over Streamable HTTP MCP (or `devacp mcp-serve` stdio on the host) without mounting your source tree.
- **Repo-first TUI cockpit:** Launching `devacp` inside a git repository opens its active workspace directly (resuming the latest session or starting a new one); switch to the mutt-style **Sessions & Memories Index** anytime via `Ctrl+B` or `--index`.
- **Reproducible build environments (`[envs.*]`):** Route optional `env_exec` build/test commands into separate `podman` (`--network=none`), `ssh`, or `local` environments, with automatic per-`git worktree` `build_dir` isolation and `devacp ws new/list`.
- **Read-only reference repositories (`[refs.*]` / `--ref`):** Expose secondary source trees (e.g. Linux kernel headers alongside `strace`) strictly read-only through `repo_refs_list` and the `repo` selector across MCP search/navigation tools.
- **Controlled edits & git checkpoints:** Default `readonly` MCP mode allows inspection only; `--mcp-access edit` unlocks approval-gated `repo_write_file`, `repo_edit`, `repo_apply_patch`, and `env_exec` with automatic `git write-tree` working-tree checkpoints and conflict-aware rollback (`Ctrl+Z` / `/rollback`).
- **Seamless agent handoff:** Switch agents mid-task (`Ctrl+G` / `/agent`) with a compact structured handoff brief while keeping the running `[envs.*]`, `refs`, checkpoints, and compatible embedded HTTP MCP server alive.
- **Untrusted-agent threat model:** Path/symlink containment, `.git/` isolation, argument-injection defense, stateful terminal escape/BiDi sanitization, bounded I/O, no auto-approved permissions, and `#![forbid(unsafe_code)]`.

## Quick Start

```bash
# Build
cargo build --release --locked

# Verify ACP handshake, MCP attachment, refs, and optional build environment
./target/release/devacp check --agent opencode --repo . --ref linux=/usr/src/linux

# Open the repo-first TUI cockpit (inside a git repo)
./target/release/devacp
./target/release/devacp --repo /path/to/repo --env linux-clang --mcp-access edit

# Open the mutt-style Sessions & Memories Index explicitly (or toggle via Ctrl+B)
./target/release/devacp --index

# Start a fresh chat session or resume a specific session ID
./target/release/devacp new --agent opencode --repo /path/to/repo
./target/release/devacp --resume

# Manage linked git worktrees for parallel patchsets
./target/release/devacp ws new feat/fix-1
./target/release/devacp ws list

# Non-interactive CLI session & memory inspection
./target/release/devacp sessions --query "~b io_uring"
./target/release/devacp memory set task-brief --title "Task Brief" --content "Track syscall decoding." --tag brief
./target/release/devacp memory list
```

## Documentation

| Guide | Contents |
|---|---|
| [Configuration & CLI](docs/configuration.md) | Layered config merging, `[agents.*]`, `[envs.*]`, `[refs.*]`, `[mcp]`, Podman/SSH/HTTP MCP, CLI & MCP tools |
| [Keybindings & Commands](docs/keybindings.md) | `[keybindings]`, `$PAGER` diff / checkpoint rollback / Task Brief editor, slash commands |
| [Theme & Colors](docs/theme.md) | `[theme]`, ANSI/`#RRGGBB`/`256`-color formats, all customizable color keys |
| [Status Bar Format](docs/status-bar.md) | `[status_bar]` cockpit variables (`git_status`, `env`, `refs`, `access`, `checkpoints`), conditionals, `%=` alignment |
| [Contributing & Architecture](docs/contributing.md) | `tests/unit/` layout, `#![forbid(unsafe_code)]`, security model, checks |
| [devacp.toml.example](devacp.toml.example) | Full annotated example configuration file |

## License

Licensed under the **GNU General Public License v2.0 or later**
(`GPL-2.0-or-later`). See [`LICENSE`](LICENSE).
