# devacp

A security-focused **Ratatui TUI client** for **Agent Client Protocol (ACP)**
coding agents with an embedded, git-aware, read-only **Model Context Protocol
(MCP)** server (`devacp-repo`) for repository navigation and context search.

## Features

- **Universal ACP v1 client:** Works with `agy acp`, `opencode acp`, `gemini --acp`, `claude-acp`, `codex-acp`, or any custom `--agent-cmd`, without touching agent OAuth tokens.
- **Terminal-first mutt-style TUI:** Starts in a repository-grouped Sessions Index with threaded branches (`parent_session_id`), FTS5 body filtering, lazy per-repo agent lifecycle, borderless chat transcripts, colored 1-column left status gutters, and configurable `[keybindings]`, `[theme]`, and tmux-style `[status_bar]`.
- **Embedded `devacp-repo` MCP (`http` & `stdio`):** Serves read-only AST/ripgrep/git tools directly over Streamable HTTP MCP (enabling `podman` and `ssh -R` setups) or falls back cleanly to `stdio`.
- **Untrusted-agent threat model:** Path/symlink containment, `.git/` isolation, argument-injection defense, stateful terminal escape/BiDi sanitization, bounded I/O, and `#![forbid(unsafe_code)]`.

## Quick Start

```bash
# Build
cargo build --release

# Verify ACP handshake and embedded MCP attachment
./target/release/devacp check --agent opencode --repo .

# Launch TUI in the mutt-style Sessions Index (or filtered to --repo)
./target/release/devacp
./target/release/devacp --repo /path/to/repo

# Jump directly into a new chat session
./target/release/devacp new --agent opencode --repo /path/to/repo
./target/release/devacp new --agent-cmd "gemini --acp" --repo /path/to/repo

# Non-interactive CLI session & memory listing
./target/release/devacp sessions --query "~b io_uring"
./target/release/devacp memory set build-quirks --title "Build notes" --content "Uses bundled SQLite." --tag build
./target/release/devacp memory list
```

## Documentation

| Guide | Contents |
|---|---|
| [Configuration & CLI](docs/configuration.md) | Config discovery order, agent presets, `[mcp]`, CLI flags, `podman`/`ssh`, MCP tools |
| [Keybindings & Commands](docs/keybindings.md) | `[keybindings]`, supported modifiers/keys, `Shift+Enter`, slash commands |
| [Theme & Colors](docs/theme.md) | `[theme]`, ANSI/`#RRGGBB`/`256`-color formats, all 36 customizable color keys |
| [Status Bar Format](docs/status-bar.md) | `[status_bar]` tmux-style `chat_format` and `index_format`, variables, conditionals, `%=` alignment |
| [Contributing & Architecture](docs/contributing.md) | `tests/unit/` layout, `#![forbid(unsafe_code)]`, security model, checks |
| [devacp.toml.example](devacp.toml.example) | Full annotated example configuration file |

## License

Licensed under the **GNU General Public License v2.0 or later**
(`GPL-2.0-or-later`). See [`LICENSE`](LICENSE).
