# Configuration & CLI

`devacp` merges user settings on top of built-in defaults so partial config
files only need to specify the keys you want to override.

See [`devacp.toml.example`](../devacp.toml.example) for a complete reference
file, and the dedicated guides for TUI customization:

- [Keybindings](keybindings.md) (`[keybindings]`)
- [Theme & Colors](theme.md) (`[theme]`)
- [Status Bar Format](status-bar.md) (`[status_bar]`)

## Config Discovery Order

`devacp` checks for a configuration file in this order:

1. `--config <PATH>` (fails immediately if unreadable or invalid)
2. `./devacp.toml` in the current working directory
3. `$XDG_CONFIG_HOME/devacp/config.toml` (or `~/.config/devacp/config.toml`)
4. Built-in defaults

## Agent Presets

Set the default preset with `default_agent = "<name>"` (defaults to `"agy"`).
Missing built-in presets (`agy`, `gemini`, `opencode`, `claude`, `codex`) are
preserved even when a config file defines only custom `[agents.<name>]`
sections:

```toml
default_agent = "opencode"

[agents.custom]
command = "my-agent"
args = ["--acp"]
env = { LOG_LEVEL = "warn" }
```

You can also override presets per run with `--agent <NAME>` or pass an ad-hoc
command string via `--agent-cmd "<CMD>"`.

## Embedded MCP Server (`[mcp]`)

`devacp` includes an embedded read-only MCP server (`devacp-repo`) scoped to the
repository root:

```toml
[mcp]
enabled = true
transport = "auto" # "auto", "http", or "stdio"
bind = "127.0.0.1:0"
# advertise_url = "http://host.containers.internal:{port}/mcp"
max_search_matches = 50
max_tree_entries = 200
```

- `transport = "auto"` uses **Streamable HTTP MCP** inside the `devacp` process
  whenever the ACP agent advertises `mcpCapabilities.http == true` (for example
  `opencode acp`), avoiding spawning `devacp mcp-serve` subprocesses. Agents
  without HTTP MCP support (for example `agy acp`) fall back to `stdio`.
- `bind` sets the TCP bind address for HTTP MCP (`127.0.0.1:0` picks an
  ephemeral localhost port).
- `advertise_url` overrides the URL passed to the ACP agent when connecting
  across a container boundary or SSH tunnel; `{port}` expands to the bound
  port.
- `max_search_matches` and `max_tree_entries` cap default MCP search/tree limits.

## CLI Options & Subcommands

TUI flags:

- `--repo <PATH>` — Repository or workspace directory (defaults to CWD; resolves git toplevel).
- `--agent <NAME>` — Agent preset name from config (`agy`, `opencode`, `gemini`, `claude`, `codex`, or custom).
- `--agent-cmd <CMD>` — Ad-hoc ACP command string (e.g. `"opencode acp"`).
- `--config <PATH>` — Explicit TOML config file path.
- `--mode <MODE>` — Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`).
- `--no-mcp` — Disable attaching the embedded `devacp-repo` MCP server.
- `--mcp-transport <auto|http|stdio>` — Override `[mcp].transport`.
- `--mcp-bind <ADDR>` — Override `[mcp].bind`.
- `--mcp-advertise-url <URL>` — Override `[mcp].advertise_url` (supports `{port}`).
- `--resume [ID]` — Resume a previous `devacp` session (latest for repo if `ID` omitted).
- `--log-file <PATH>` — Write diagnostic logs to a file instead of `stderr`.

Subcommands:

- `devacp mcp-serve --repo <PATH> [--log-file <PATH>]` — Run the standalone `stdio` JSON-RPC 2.0 MCP server.
- `devacp check ...` — Non-interactive ACP handshake and MCP attachment check.
- `devacp sessions [--repo <PATH>] [--config <PATH>]` — List saved `devacp` sessions for a repository.

## Session Logs & Cleanup (`[sessions]`)

`devacp` keeps its own canonical JSONL transcript for each session (created
with `0600` permissions in `$XDG_DATA_HOME/devacp/sessions` or
`~/.local/share/devacp/sessions`), independent of whether the ACP agent runs
in a disposable container or supports `loadSession`.

```toml
[sessions]
enabled = true
# dir = "/path/to/sessions"
delete_agent_session_on_exit = true
max_replay_bytes = 16384
```

- `delete_agent_session_on_exit = true` (default) sends ACP `session/delete` on
  exit when the agent advertises `sessionCapabilities.delete` (such as
  `opencode acp`), avoiding duplicate session logs on the agent side.
- When resuming (`--resume [ID]`):
  - If `delete_agent_session_on_exit = false`, the same agent is used, and it
    supports `loadSession`, `devacp` attempts native `session/load`.
  - Otherwise, `devacp` opens a fresh `session/new` and prepends a bounded
    `<previous_session_context>` replay (up to `max_replay_bytes`) to the first
    prompt.

## Isolated / Remote Agents (`podman` & `ssh`)

Because the embedded HTTP MCP server runs inside `devacp`, the ACP agent can
run inside a container or on a remote machine without having `devacp` installed
alongside the agent:

```bash
# Agent inside a Podman container talking to host devacp HTTP MCP.
# `--tmpfs "$PWD:..."` lets Podman/crun auto-create a matching empty directory
# inside the container for ACP `session/new` without bind-mounting host files
# (unlike `-w`, which fails if the directory does not exist in the image).
devacp \
  --mcp-transport http \
  --mcp-bind 0.0.0.0:9100 \
  --mcp-advertise-url http://host.containers.internal:9100/mcp \
  --agent-cmd "podman run -i --rm --tmpfs '$PWD:rw,noexec,nosuid,size=16m,mode=1777' ghcr.io/anomalyco/opencode:2.0.0 acp"

# Remote agent over SSH reverse port forwarding
devacp \
  --mcp-transport http \
  --mcp-bind 127.0.0.1:9100 \
  --agent-cmd "ssh -R 127.0.0.1:9100:127.0.0.1:9100 devbox opencode acp"
```

## Embedded `devacp-repo` MCP Tools

All built-in MCP tools are read-only and restricted to the repository root
(`.git/` internals are blocked):

| Tool | Purpose |
|---|---|
| `repo_overview` | Git root, branch, HEAD, dirty count, extension breakdown, key manifests, and depth-2 tree |
| `repo_tree` | `.gitignore`-aware directory listing with depth, glob, and entry limits |
| `repo_search` | Ripgrep search (`grep-searcher`) with regex, case, glob, context, and `files_only` options |
| `repo_symbols` | `tree-sitter` AST symbol outline (Rust, Python, Go, JS/TS/TSX, C/C++) + regex fallback (Markdown, TOML, YAML, Shell, Java/Kotlin, Ruby) |
| `repo_read_context` | Targeted line-range or symbol-name file reader with 1-based line numbers |
| `repo_git_status` | Branch tracking summary, staged/unstaged/untracked lists, and diff stat |
| `repo_git_diff` | Unified diff (`--no-ext-diff --no-textconv`) with validated base revision and path filter |
| `repo_git_show` | Specific commit metadata, `--stat`, and unified diff (`--no-ext-diff --no-textconv`, including root commits) |
| `repo_git_log` | Recent commits with optional path, `--grep`, and `--stat` filters |
| `repo_related_files` | Local imports/`mod` references, reverse repo mentions, and git co-change history |
