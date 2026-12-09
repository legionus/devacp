# Configuration & CLI

`devacp` merges user settings on top of built-in defaults so partial config
files only need to specify the keys you want to override.

See [`devacp.toml.example`](../devacp.toml.example) for a complete reference
file, and the dedicated guides for TUI customization:

- [Keybindings](keybindings.md) (`[keybindings]`)
- [Theme & Colors](theme.md) (`[theme]` / `theme_file`, see also [`theme.toml.example`](../theme.toml.example))
- [Status Bar Format](status-bar.md) (`[status_bar]`)

## Config Discovery Order

`devacp` checks for a configuration file in this order:

1. `--config <PATH>` (fails immediately if unreadable or invalid)
2. `./devacp.toml` in the current working directory
3. `$XDG_CONFIG_HOME/devacp/config.toml` (or `~/.config/devacp/config.toml`)
4. Built-in defaults

The TUI theme can additionally be loaded from a separate `theme.toml` file
(see [Theme & Colors](theme.md#separate-theme-file-theme_file)).

## Agent Presets

Set the default preset with `default_agent = "<name>"` (defaults to `"agy"`).
Missing built-in presets (`agy`, `gemini`, `opencode`, `claude`, `codex`) are
preserved even when a config file defines only custom `[agents.<name>]`
sections:

```toml
default_agent = "opencode"
message_format = "markdown" # "markdown" (GFM) or "raw"
# Optional system clipboard helper (string or array; auto-detects when omitted):
# clipboard_command = "wl-copy" # or ["xclip", "-selection", "clipboard"]

[agents.custom]
command = "my-agent"
args = ["--acp"]
env = { LOG_LEVEL = "warn" }
# Optional per-agent override ("markdown" or "raw"):
# message_format = "raw"
```

You can also switch message rendering at runtime in Chat with
`/message_format raw` or `/message_format markdown`. Set `clipboard_command`
(string or argument array) to override which system clipboard utility receives
copied text from `y` / `/copy`; when omitted, `devacp` auto-detects `wl-copy`,
`xclip`, `xsel`, or `pbcopy` (and also emits OSC 52).

You can override presets per run with `--agent <NAME>` or pass an ad-hoc
command string via `--agent-cmd "<CMD>"`, or switch between configured presets at
runtime from the TUI (`a` or `Ctrl+G` in the Sessions Index; `/agent [name]` or
`Ctrl+G` in Chat, continuing the current conversation via context replay). When
opening a saved session from the Index (or with `--resume` when `--agent` /
`--agent-cmd` is not passed), `devacp` automatically switches to that session's
recorded `last_agent` if the preset exists in the config.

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

TUI flags (apply to `devacp` and `devacp new`):

- `--repo <PATH>` — Filter the Sessions Index to this repository and connect ACP+MCP for it (for `devacp new`, defaults to CWD).
- `--agent <NAME>` — Agent preset name from config (`agy`, `opencode`, `gemini`, `claude`, `codex`, or custom).
- `--agent-cmd <CMD>` — Ad-hoc ACP command string (e.g. `"opencode acp"`).
- `--config <PATH>` — Explicit TOML config file path.
- `--mode <MODE>` — Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`).
- `--no-mcp` — Disable attaching the embedded `devacp-repo` MCP server.
- `--mcp-transport <auto|http|stdio>` — Override `[mcp].transport`.
- `--mcp-bind <ADDR>` — Override `[mcp].bind`.
- `--mcp-advertise-url <URL>` — Override `[mcp].advertise_url` (supports `{port}`).
- `--resume [ID]` — Resume a saved `devacp` session directly (latest matching session if `ID` omitted).
- `--log-file <PATH>` — Write diagnostic logs to a file instead of `stderr`.

Subcommands:

- `devacp new [TUI_ARGS]` — Skip the Sessions Index and start a new interactive chat session directly.
- `devacp mcp-serve --repo <PATH> [--config <PATH>] [--log-file <PATH>]` — Run the standalone `stdio` JSON-RPC 2.0 MCP server.
- `devacp check ...` — Non-interactive ACP handshake and MCP attachment check.
- `devacp sessions [--repo <PATH>] [--all] [--query <QUERY>] [--export <ID>] [--config <PATH>]` — Print the non-interactive threaded session table, or export a session as JSONL to `stdout`.
- `devacp memory <list|search|get|set|rm> ...` — Manage repository-scoped persistent memory notes.

## Session Store & Cleanup (`[sessions]`)

`devacp` persists all session metadata, events, thread links (`parent_session_id`),
and a full-text search index (SQLite WAL + FTS5) in a private database (`0600`
permissions in `$XDG_DATA_HOME/devacp/sessions.db` or
`~/.local/share/devacp/sessions.db`), independent of whether the ACP agent runs
in a disposable container or supports `loadSession`.

```toml
[sessions]
enabled = true
# db_path = "/path/to/sessions.db"
delete_agent_session_on_exit = true
max_replay_bytes = 16384
```

- Opening `devacp` without `--repo` launches the mutt-style **Sessions Index**
  across all repositories without spawning any agent until you select a
  repository folder or open/create a session.
- Switching repositories automatically shuts down the previous ACP agent +
  embedded MCP server and starts a fresh isolated pair scoped strictly to the new
  repository root.
- `delete_agent_session_on_exit = true` (default) sends ACP `session/delete`
  when closing a session or exiting whenever the agent advertises
  `sessionCapabilities.delete` (such as `opencode acp`), avoiding duplicate
  session logs on the agent side.
- When resuming (`--resume [ID]` or opening from the Index):
  - If `delete_agent_session_on_exit = false`, the agent session wasn't deleted,
    the same agent is used, and it supports `loadSession`, `devacp` attempts native
    `session/load`.
  - Otherwise, `devacp` opens a fresh `session/new` and prepends a bounded
    `<previous_session_context>` replay (up to `max_replay_bytes`) to the first
    prompt.

## Repository Memory (`[memory]`)

`devacp` stores optional repository-scoped notes (`repo_memories` + `memory_tags` +
`memory_fts`) inside the same SQLite database (`sessions.db`) so notes persist
across different ACP agents and disposable containers:

```toml
[memory]
enabled = true
allow_agent_write = true
max_memories_per_repo = 500
max_memory_bytes = 16384
```

- Set `allow_agent_write = false` to keep `repo_memory_list` /
  `repo_memory_search` available while hiding and blocking `repo_memory_save`
  and `repo_memory_delete`.
- All MCP session and memory tools are hard-scoped by `devacp` to the current
  `repo_root` and frame returned text as untrusted data.

## Isolated / Remote Agents (`podman` & `ssh`)

Because the embedded HTTP MCP server runs inside `devacp`, the ACP agent can
run inside a container or on a remote machine without having `devacp` installed
alongside the agent:

```bash
# Agent inside a Podman container talking to host devacp HTTP MCP.
# `--tmpfs "$PWD:..."` lets Podman/crun auto-create a matching empty directory
# inside the container for ACP `session/new` without bind-mounting host files
# (unlike `-w`, which fails if the directory does not exist in the image).
devacp new \
  --mcp-transport http \
  --mcp-bind 0.0.0.0:9100 \
  --mcp-advertise-url http://host.containers.internal:9100/mcp \
  --agent-cmd "podman run -i --rm --tmpfs '$PWD:rw,noexec,nosuid,size=16m,mode=1777' ghcr.io/anomalyco/opencode:2.0.0 acp"

# Remote agent over SSH reverse port forwarding
devacp new \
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
| `repo_session_search` | FTS5/tag search over past `devacp` sessions for this repository |
| `repo_session_read` | Read bounded `User`/`Assistant` turns from a past session in this repository |
| `repo_memory_list` | List saved memory keys, titles, sources, and tags for this repository |
| `repo_memory_search` | FTS5/tag search over repository memory notes |
| `repo_memory_save` | Create or update a repository memory note by key (when `allow_agent_write = true`) |
| `repo_memory_delete` | Delete a repository memory note by key (when `allow_agent_write = true`) |
