# devacp

A security-focused **Ratatui TUI cockpit** for **Agent Client Protocol (ACP)**
coding agents, combining isolated agent runtimes, an embedded git-aware **Model
Context Protocol (MCP)** server (`devacp-repo`), and clean build environments.

## Features

- **Zero-config startup & container provisioning:** Start `devacp` without a pre-existing config — the Agent Picker (`Ctrl+G` / `:agent-popup`) shows configured presets alongside built-in ACP recipes with `available`/`missing` status, builds isolated Ubuntu-based Podman agent images on demand, and persists `<name>-<runtime>.rc` presets without overwriting user edits.
- **Isolation:** ACP agents (`opencode`, `agy`, `claude`, `codex`, `gemini`, `goose`, `qwen`, `kimi`, `copilot`, `vibe`) run locally or inside project-agnostic Podman containers / SSH hosts and reach the repository only through the embedded MCP server — your source tree is never mounted into the agent runtime, while host tools (`vim`, `git diff`, GPG/SSH keys) stay on the host where agents cannot touch them.
- **Repo-first TUI cockpit:** Launching `devacp` inside a git repository opens its active workspace directly (resuming the latest session or starting a new one); browse and search all past sessions and memory notes in the built-in Sessions & Memories Index (`Ctrl+B` or `--index`).
- **Reproducible build sandboxes (`sandbox { ... }`):** Route optional `sandbox_exec` build/test commands into separate `podman` (`--network=none`), `qemu`, `ssh`, or `local` sandboxes as background jobs with `sandbox_job(op="status")` polling, live status-bar state, automatic dead-container recovery, per-`git worktree` `build_dir` isolation, and `devacp ws new/list`.
- **Read-only reference repositories (`ref add` / `--ref`):** Expose secondary source trees (e.g. Linux kernel headers alongside `strace`) strictly read-only, listed in `repo_inspect(op="overview")` and selectable via the `repo` argument across MCP search/navigation tools.
- **Controlled edits & git checkpoints:** Default `readonly` MCP mode allows inspection only; `--mcp-access edit` unlocks approval-gated `repo_edit` (`edit`/`write`/`delete`/`move`), `git_commit`, and `sandbox_exec`/`sandbox_job` with automatic `git write-tree` working-tree checkpoints and conflict-aware rollback (`Ctrl+x Ctrl+z` / `/rollback`).
- **Seamless agent handoff:** Switch agents mid-task (`Ctrl+G` / `:agent-popup`) with a compact structured handoff brief while keeping the running sandbox, `refs`, checkpoints, and compatible embedded HTTP MCP server alive.
- **Untrusted-agent threat model:** Path/symlink containment, `.git/` isolation, argument-injection defense, stateful terminal escape/BiDi sanitization, bounded I/O, no auto-approved permissions, and `#![forbid(unsafe_code)]`.

## Quick Start

```bash
# Build
cargo build --release --locked

# Inspect built-in ACP recipes and optionally build a Podman agent image
./target/release/devacp agent list
./target/release/devacp agent build opencode

# Verify ACP handshake, MCP attachment, refs, and optional build environment
./target/release/devacp check --agent opencode --repo . --ref linux=/usr/src/linux

# Open the repo-first TUI cockpit (inside a git repo)
./target/release/devacp
./target/release/devacp --repo /path/to/repo --sandbox linux-clang --mcp-access edit

# Browse all past sessions and memory notes (or toggle via Ctrl+B)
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
./target/release/devacp memory list --format '{key}\t{last_update}'

# Inspect disk usage and prune stale logs, containers, and optional VM/image caches
./target/release/devacp system df
./target/release/devacp system prune --dry-run
```

## Documentation

| Guide | Contents |
|---|---|
| [Architecture](docs/architecture.md) | Isolation model (repo × env × agent), MCP transports, module map |
| [Configuration & CLI](docs/configuration.md) | Unified `devacprc` syntax, `agent`/`sandbox`/`project` blocks, glob `source`, Podman/SSH/HTTP MCP, CLI & MCP tools |
| [Keybindings & Commands](docs/keybindings.md) | Context-aware `bind`, `command <name>`, `:` command minibuffer, `%`-commands, dynamic `F1` help |
| [Theme & Colors](docs/theme.md) | `color` directives, `source "theme.rc"`, ANSI/`#RRGGBB`/`256`-color formats, all 64 color keys |
| [Status Bar Format](docs/status-bar.md) | `chat_format` / `index_format` cockpit variables, conditionals, `%=` alignment |
| [Contributing & Architecture](docs/contributing.md) | `tests/unit/` layout, `#![forbid(unsafe_code)]`, security model, checks |
| [config/devacprc](config/devacprc) | Ready-to-run example configuration loading `agents/*.rc`, `sandboxes/*.rc`, and `theme.rc` |

## License

Licensed under the **GNU General Public License v2.0 or later**
(`GPL-2.0-or-later`). See [`LICENSE`](LICENSE).
