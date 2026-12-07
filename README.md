# devacp

A security-focused **Ratatui TUI client** for **Agent Client Protocol (ACP)**
coding agents with an embedded, git-aware **Model Context Protocol (MCP)**
server (`devacp-repo`) for fast repository navigation and context search.

## Features

- **Universal ACP v1 Client:** Works with any ACP-compatible agent binary (`agy
  acp`, `opencode acp`, `gemini --acp`, `claude-acp`, `codex-acp`, or any custom
  `--agent-cmd`). Uses each agent's official CLI and authentication without
  touching or proxying OAuth tokens.
- **Minimalist Terminal-First TUI:**
  - Borderless transcript and prompt framed by subtle top/bottom horizontal
    rules (`─`) and a single bottom status line.
  - 1-column colored left status gutter: green for prompt/user messages, cyan
    for agent replies, gray for thinking blocks (with normal readable text),
    yellow/green/red for tool calls, blue for plans.
  - Interactive modals for permission requests (`1..9` / `Enter` / `Esc`), modes
    (`Ctrl+M`), models (`Ctrl+O`), and a mutt-style `F1` keybindings & help
    popup.
- **Embedded `devacp-repo` MCP Server (`http` & `stdio`):**
  - Automatically negotiates **Streamable HTTP MCP** inside the `devacp` process
    when the agent advertises `mcpCapabilities.http == true` (e.g. `opencode
    acp`), avoiding extra `mcp-serve` child processes and enabling isolated
    `podman` or `ssh -R` setups.
  - Transparently falls back to `devacp mcp-serve` over `stdio` for agents
    without HTTP MCP support (e.g. `agy acp`).
- **Security-First Design (Untrusted Agent Threat Model):** Treats every
  connected ACP/MCP agent as an untrusted client.

## Quick Start

### Build

```bash
cargo build --release
```

The binary is built at `target/release/devacp` (or `target/debug/devacp` for
debug builds).

### Verify Connectivity

```bash
# Verify repository discovery, ACP handshake, and embedded MCP attachment
./target/debug/devacp check --agent opencode --repo .
```

### Launch TUI

```bash
# Default preset (agy) in the current git repository
./target/debug/devacp

# With OpenCode in an explicit repository
./target/debug/devacp --agent opencode --repo /path/to/repo

# With an ad-hoc ACP command
./target/debug/devacp --agent-cmd "gemini --acp" --repo /path/to/repo
```

## Configuration

`devacp` searches for configuration in this order:
1. `--config <PATH>`
2. `./devacp.toml`
3. `$XDG_CONFIG_HOME/devacp/config.toml` (or `~/.config/devacp/config.toml`)
4. Built-in defaults (`default_agent = "agy"`, plus presets for `gemini`,
   `opencode`, `claude`, `codex`)

See [`devacp.toml.example`](devacp.toml.example) for a complete example:

```toml
default_agent = "agy"

[mcp]
enabled = true
transport = "auto" # "auto", "http", or "stdio"
bind = "127.0.0.1:0"
# advertise_url = "http://host.containers.internal:{port}/mcp"
max_search_matches = 50
max_tree_entries = 200

[keybindings]
quit_or_cancel = "Ctrl+C"
cancel = "Esc"
help = "F1"
submit = "Enter"
newline = ["Shift+Enter", "Alt+Enter", "Ctrl+J"]
scroll_up = "PgUp"
scroll_down = "PgDn"
history_prev = "Up"
history_next = "Down"
mode_picker = "Ctrl+M"
model_picker = "Ctrl+O"
toggle_thoughts = "Ctrl+T"

# Optional color overrides (ANSI names, #RRGGBB/#RGB hex, 0..255 index, or "reset")
[theme]
prompt_gutter = "green"
agent_gutter = "cyan"
thinking_gutter = "dark_gray"
markdown_code = "yellow"

# Optional tmux-style status bar format (#{var}, #{?var,then,else}, %=)
[status_bar]
format = " #{status} #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}) | #{mcp}#{?ctx, | #{ctx},}%= #{help}"
```

See [`devacp.toml.example`](devacp.toml.example) for the complete list of
`[keybindings]`, `[theme]`, and `[status_bar]` options.

### CLI Options

- `--repo <PATH>` — Repository or workspace directory (defaults to CWD; resolves git toplevel).
- `--agent <NAME>` — Agent preset name from config (`agy`, `opencode`, `gemini`, `claude`, `codex`).
- `--agent-cmd <CMD>` — Ad-hoc ACP command string (e.g. `"opencode acp"`).
- `--config <PATH>` — Explicit TOML config file path.
- `--mode <MODE>` — Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`).
- `--no-mcp` — Disable attaching the embedded `devacp-repo` MCP server.
- `--mcp-transport <auto|http|stdio>` — Override MCP transport selection.
- `--mcp-bind <ADDR>` — Bind address for the embedded HTTP MCP server (default `127.0.0.1:0`).
- `--mcp-advertise-url <URL>` — Advertised URL template passed to the agent (supports `{port}`).
- `--log-file <PATH>` — Write diagnostic logs to a file instead of `stderr`.

Subcommands:
- `devacp mcp-serve --repo <PATH>` — Run the standalone `stdio` JSON-RPC 2.0 MCP server.
- `devacp check ...` — Non-interactive handshake and MCP diagnostics.

## Isolated / Remote Agents (`podman` & `ssh`)

Because the embedded HTTP MCP server runs inside `devacp`, the ACP agent itself
can run inside a container or on a remote host without having the `devacp`
binary installed alongside the agent:

```bash
# Agent inside a Podman container talking to host devacp HTTP MCP
devacp \
  --mcp-transport http \
  --mcp-bind 0.0.0.0:9100 \
  --mcp-advertise-url http://host.containers.internal:9100/mcp \
  --agent-cmd "podman run -i --rm my-opencode-image opencode acp"

# Remote agent over SSH reverse port forwarding
devacp \
  --mcp-transport http \
  --mcp-bind 127.0.0.1:9100 \
  --agent-cmd "ssh -R 127.0.0.1:9100:127.0.0.1:9100 devbox opencode acp"
```

## Embedded `devacp-repo` MCP Tools

All built-in MCP tools are strictly **read-only** and scoped to the repository root:

| Tool | Purpose |
|---|---|
| `repo_overview` | Git root, branch, HEAD, dirty count, extension breakdown, key manifests, and depth-2 tree |
| `repo_tree` | `.gitignore`-aware directory listing with depth, glob, and entry limits |
| `repo_search` | Fast ripgrep search (`grep-searcher`) with regex, case, glob, context, and `files_only` options |
| `repo_symbols` | `tree-sitter` AST symbol outline (Rust, Python, Go, JS/TS/TSX, C/C++) + regex fallback (Markdown, TOML, YAML, Shell, Java/Kotlin, Ruby) |
| `repo_read_context` | Targeted line-range or symbol-name file reader with 1-based line numbers |
| `repo_git_status` | Branch tracking summary, staged/unstaged/untracked lists, and diff stat |
| `repo_git_diff` | Unified diff (`--no-ext-diff --no-textconv`) with validated base revision and path filter |
| `repo_git_show` | Show a specific commit's metadata, `--stat`, and unified diff (`--no-ext-diff --no-textconv`, including root commits) |
| `repo_git_log` | Recent commits with optional path, `--grep`, and `--stat` filters |
| `repo_related_files` | Local imports/`mod` references, reverse repo mentions, and git co-change history |

## TUI Keybindings & Commands

All TUI shortcuts can be customized in the `[keybindings]` section of
`devacp.toml` or `~/.config/devacp/config.toml` (single key string, list of
keys, or `[]` to unbind). Press **`F1`** (default, or `/help`) inside `devacp`
to open the full keybindings & commands popup:

- `F1` — Toggle help popup
- `Enter` — Send prompt
- `Shift+Enter` / `Alt+Enter` / `Ctrl+J` — Insert newline (`Shift+Enter` uses Kitty keyboard protocol where supported; `Ctrl+J` works in all terminals)
- `Esc` — Cancel active generation / close popup
- `Ctrl+C` — Cancel generation, or quit when idle
- `Up` / `Down` — Prompt input history
- `PgUp` / `PgDn` / Mouse wheel — Scroll transcript
- `Ctrl+M` — Mode picker
- `Ctrl+O` — Model picker
- `Ctrl+T` — Toggle thinking block visibility
- `1..9` / `Enter` — Select permission option

Local slash commands: `/help`, `/mode [id]`, `/model [id]`, `/thoughts`,
`/repo`, `/clear`, `/quit` (`/exit`). Any other `/command` (e.g. `/plan`,
`/compact`) is forwarded to the ACP agent.

## Security Model

- `#![forbid(unsafe_code)]` enforced at both crate root (`src/main.rs`) and
  `Cargo.toml`.
- **Path & symlink containment:** All MCP file paths are normalized and
  canonicalized (including nearest existing ancestors for non-existent paths)
  against `repo.root`; `.git/` internals are blocked.
- **Argument injection defense:** External git commands never use a shell,
  validate revisions against leading `-` / whitespace / control chars, and pass
  `--no-ext-diff --no-textconv --`.
- **Stateful terminal sanitization:** `TerminalSanitizer` strips CSI, OSC, DCS,
  SOS, PM, APC, 8-bit C1 sequences, control characters, and Unicode BiDi
  overrides across streaming chunk boundaries; single-line UI/CLI fields also
  strip newlines.
- **HTTP MCP hardening:** Ephemeral 256-bit Bearer token with constant-time
  comparison (`subtle`), `Origin` rejection (`403`), `Host` allowlist (`403`),
  and `4 MiB` request body limit.
- **Bounded I/O:** JSON-RPC streams are capped at `4 MiB` per line, ACP `stderr`
  at `64 KiB`, and MCP file reads at `2 MiB`.
- **Least privilege:** Host `fs` and `terminal` ACP capabilities are disabled;
  `session/request_permission` always requires explicit user selection.

## Development & Testing

Repository rules are documented in [`AGENTS.md`](AGENTS.md):
- Unit tests live in `tests/unit/` (linked via `#[path = "..."]`) rather than
  inline in `src/`.
- Integration tests against ACP during development use `--agent opencode`
  (`opencode acp`) to avoid consuming Antigravity subscription quota.

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

## License

This project is licensed under the **GNU General Public License v2.0 or later**
(`GPL-2.0-or-later`). See [`LICENSE`](LICENSE) for the full license text.
