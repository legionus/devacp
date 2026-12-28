# Configuration (`devacprc`)

`devacp` uses a single mutt-style configuration format (`devacprc`) for options, keybindings, `:` commands, colors, agents, sandboxes, and project profiles. See [config/devacprc](../config/devacprc) for a complete runnable example.

## Discovery & Precedence

```text
  Without --config:
    src/rc/default.rc
       ──► /usr/share/devacp/devacprc         (if present)
       ──► $XDG_CONFIG_HOME/devacp/devacprc   (or ~/.config/devacp/devacprc)

  With --config <PATH>:
    src/rc/default.rc ──► <PATH>

  Runtime precedence:  CLI flags  >  project { ... }  >  global devacprc
```

Repo-local `.devacp.toml`, `devacp.toml`, and legacy `config.toml` are never loaded. Relative paths in `source`, `ref add`, `skills_dir`, `sessions_db_path`, and `containerfiles_dir` resolve from the directory of the declaring rc file (`~` expanded).

## Directives

| Directive | Purpose |
| --- | --- |
| `set <option> = <value>` / `set <bool_option>` | Set a scalar option or enable a boolean flag |
| `unset <option>` | Clear an optional value or set a boolean flag to `false` |
| `reset <option>` | Restore an option's built-in default |
| `bind <contexts> <key_or_chord> <commands> [desc]` | Bind key/chord (see [Keybindings & Commands](keybindings.md)) |
| `unbind <contexts> <key_or_chord\|*>` | Remove one or all bindings in `<contexts>` |
| `command <name> <commands> [desc]` | Register a `:` command alias |
| `uncommand <name>` | Remove a `:` command alias |
| `color <key> "<value>"` | Set a theme color (see [Theme & Colors](theme.md)) |
| `ref add <name> <path> [--mount-in-sandbox] [--desc "<text>"]` | Attach a read-only reference repository |
| `ref remove <name>` | Remove a reference repository |
| `sandbox-allow <program> [arg ...]` | Auto-approve matching non-root command prefix on non-local sandboxes |
| `sandbox-allow-clear` | Clear top-level `sandbox-allow` rules |
| `agent <name> { ... }` / `agent remove <name>` | Define or remove an agent preset (see [Agents](agents.md)) |
| `sandbox <name> { ... }` / `sandbox remove <name>` | Define or remove a sandbox preset (see [Sandboxes](sandboxes.md)) |
| `project <name> { ... }` / `project remove <name>` | Define or remove a per-repo project profile |
| `source "<path_or_glob>"` | Include files (`*`, `?`, `[...]`, sorted; missing glob dir is a no-op; missing explicit path errors; max depth `16`, cycle detection) |

Block-specific directives: `args`, `login-args`, `dir`, `skill-dirs`, `cache-dir`, `env`, `prepare`, `sandbox-allow`, `ref add`. Comments start with `#` outside quotes (quote hex colors like `"#45475a"`). Trailing `\` continues lines.

## Options Reference

Unknown options are rejected at load time.

### General & TUI

| Option | Default | Purpose |
| --- | --- | --- |
| `default_agent` | unset | Default agent preset; unset/missing opens Agent Picker (`:agent-popup`) |
| `default_sandbox` | unset | Sandbox preset selected on repo attach (overridden by project / `--sandbox`) |
| `skills_dir` | unset | Directory of `<name>/SKILL.md` skills (mounted RO at `/skills` in Podman/QEMU, `/` completion, `skill` MCP tool) |
| `interactive_shell` | guest `$SHELL` / `/bin/sh` | Shell for TUI `:shell` and `devacp sandbox shell` (may include args; validated at load) |
| `message_format` | `"markdown"` | Transcript format: `"markdown"` or `"raw"` |
| `plan_banner_mode` | `"compact"` | Pinned plan banner: `"compact"`, `"expanded"`, or `"hidden"` (`:plan-toggle`) |
| `edit_preview_lines` | `8` | Inline diff lines shown for `repo_edit` previews (`0` = all) |
| `search_preview_lines` | `6` | Inline match lines per file shown for `repo_search` (`0` = all) |
| `clipboard_command` | unset (OSC 52) | External clipboard helper for `%copy`, e.g. `"wl-copy"` |
| `chord_timeout_ms` | `1000` | Key chord matching timeout in ms |
| `show_thoughts` | `true` | Render agent reasoning blocks (`:thoughts` / `:toggle show_thoughts`) |
| `collapse_tools` | `false` | Collapse consecutive completed read-only tool calls (`:toggle collapse_tools`) |
| `notify_mode` | `"off"` | Out-of-focus terminal notifications: `"off"`, `"bel"`, `"osc9"`, `"osc777"` |
| `window_title` | `true` | Update terminal window title (OSC 2) with repo and agent state |
| `mouse` | `true` | Enable mouse scrolling and click navigation |

### Status Bar

Templates are documented in [Status Bar Format](status-bar.md).

| Option | Default | Purpose |
| --- | --- | --- |
| `chat_format` | see [Status Bar](status-bar.md) | Chat view bottom status bar template |
| `index_format` | see [Status Bar](status-bar.md) | Sessions & Memories Index status bar template |

### Embedded MCP Server

Details and transport rules live in [MCP Server & Tools](mcp.md).

| Option | Default | Purpose |
| --- | --- | --- |
| `mcp_enabled` | `true` | Attach embedded `devacp-repo` MCP server |
| `mcp_transport` | `"auto"` | `"auto"`, `"http"`, or `"stdio"` (`stdio` restricted to `host` agents) |
| `mcp_access` | `"readonly"` | `"readonly"` or `"edit"` |
| `mcp_bind` | `"127.0.0.1:0"` | Listener address for HTTP MCP |
| `mcp_advertise_url` | unset | Advertised HTTP MCP URL template (supports `{port}`) |
| `mcp_isolate` | `"auto"` | Podman worker isolation for read-only repo/git/skill tools: `"off"`, `"auto"`, or `"podman"` |
| `mcp_isolate_image` | unset (auto-built) | Optional image (with `git`) for the MCP worker; when unset, `devacp` builds and caches `localhost/devacp-mcp-worker:<hash>` from `container_base_image`/`container_install_cmd` (or `<containerfiles_dir>/Containerfile.mcp-worker`) |
| `mcp_max_search_matches` | `50` | Default max matches returned by `repo_search` |
| `mcp_max_tree_entries` | `200` | Default max entries returned by `repo_inspect(op="tree")` |

### Read-Only Loop Guard

| Option | Default | Purpose |
| --- | --- | --- |
| `loop_guard_mode` | `"warn"` | `"off"`, `"warn"`, or `"cancel"` |
| `loop_guard_window_size` | `16` | Sliding window of recent read-only calls (`>= loop_guard_tui_trigger_after`) |
| `loop_guard_mcp_warn_after` | `2` | Soft warning header threshold (`>= 2`) |
| `loop_guard_mcp_error_after` | `3` | `isError: true` threshold (`>= loop_guard_mcp_warn_after`) |
| `loop_guard_tui_trigger_after` | `5` | TUI divider badge / auto-cancel threshold (`>= loop_guard_mcp_error_after`) |

### Session History

| Option | Default | Purpose |
| --- | --- | --- |
| `sessions_enabled` | `true` | Record chat history, FTS5 search, and handoff briefs in SQLite |
| `sessions_db_path` | `$XDG_DATA_HOME/devacp/sessions.db` | SQLite database path |
| `sessions_delete_agent_session_on_exit` | `true` | Delete remote agent's own session on exit |
| `sessions_max_replay_bytes` | `16384` | Max persisted transcript bytes replayed on resume |

### Memory Notes

| Option | Default | Purpose |
| --- | --- | --- |
| `memory_enabled` | `true` | Enable repository-scoped persistent memory notes |
| `memory_allow_agent_write` | `true` | Allow agents to save/delete memory notes (`false` = read-only for agents) |
| `memory_max_memories_per_repo` | `500` | Max stored notes per repository |
| `memory_max_memory_bytes` | `16384` | Per-note body size limit |

### Containerized Agent Image Builds

Used by `devacp agent build` and the Agent Picker (see [Agents](agents.md)).

| Option | Default | Purpose |
| --- | --- | --- |
| `container_base_image` | `"docker.io/library/ubuntu:latest"` | Base image passed to `FROM` |
| `container_image_prefix` | `"localhost/devacp-agent"` | Tag prefix for built agent images |
| `container_install_cmd` | `apt-get ... install {packages} ...` | Package install template supporting `{packages}` |
| `container_packages` | `"ca-certificates curl bash tar"` | Shared cached base packages |
| `container_packages_npm` | `"nodejs npm"` | Extra packages for `npm` recipes |
| `container_packages_pip` | `"python3 python3-venv"` | Extra packages for `pip` recipes |
| `container_packages_scr` | `"bash curl"` | Extra packages for `scr` recipes |
| `container_extra_packages` | `""` | Extra packages added to every generated image |
| `container_pip_venv` | `"/opt/devacp/agent"` | Virtualenv path for `pip` recipes |
| `container_run_npm` | `npm install -g {link} ...` | Install command template (`{link}`) |
| `container_run_pip` | `python3 -m venv {venv} ...` | Install command template (`{link}`, `{venv}`) |
| `container_run_scr` | `curl -fsSL {link} \| {env} bash` | Install command template (`{link}`, `{env}`) |
| `containerfiles_dir` | `<config_dir>/containers` | Directory of optional `Containerfile.<name>` overrides |

## Project Profiles

Bind a repository (and its linked `git worktree` checkouts via `common_root`) to per-repo defaults inside `project <name> { ... }` (or `source "projects/*.rc"`).

| Option | Default | Purpose |
| --- | --- | --- |
| `path` | required | Repository path (canonicalized; matches `repo.root` or `common_root`) |
| `default_agent` | global | Per-repo default agent preset |
| `mcp_access` | global | Override `mcp_access` (`"readonly"` or `"edit"`) |
| `message_format` | global | Override `message_format` (`"markdown"` or `"raw"`) |
| `sandbox` | global `default_sandbox` | Sandbox preset selected for this repository |
| `skills_dir` | global `skills_dir` | Per-repo skills directory override |
| `sandbox_shell` | preset | Override `sandbox_shell` for project `prepare` steps |
| `commit_changes` | preset | Override `commit_changes` for the selected sandbox |
| `prepare_timeout_sec` | preset | Override `prepare_timeout_sec` for the selected sandbox |

Block directives inside `project`: `prepare <root|user> "<cmd>"` (errors on `local` sandboxes; `ssh` rejects `prepare root`), `sandbox-allow <program> [arg ...]`, and `ref add <name> <path> [--mount-in-sandbox] [--desc "<text>"]`.

```text
project kbd {
    set path = "~/scm/kbd"
    set default_agent = "opencode"
    set mcp_access = "edit"
    set sandbox = "fedora"
    set commit_changes = true
    prepare root "dnf install -y flex bison autoconf"
    sandbox-allow cargo check
    ref add linux "~/scm/linux" --mount-in-sandbox
}
```

## Reference Repositories & Sandbox Auto-Allow

```text
# Read-only secondary tree; add --mount-in-sandbox to expose at /refs/<name>
ref add linux /usr/src/linux --desc "Mainline kernel tree"
ref remove linux

# Auto-approve non-root command prefixes on non-local sandboxes only
sandbox-allow cargo check
sandbox-allow-clear
```

CLI `--ref NAME=PATH` is repeatable on `devacp`, `devacp new`, `devacp check`, and `devacp mcp-serve`. Write tools, checkpoints, and SQLite sessions/memories stay strictly isolated to the primary `repo.root`. For `sandbox-allow` safety restrictions see [Sandboxes](sandboxes.md).

## Related Guides

- [Agents](agents.md) · [Sandboxes](sandboxes.md) · [CLI Reference](cli.md) · [MCP Server & Tools](mcp.md)
- [Keybindings & Commands](keybindings.md) · [Status Bar Format](status-bar.md) · [Theme & Colors](theme.md)
