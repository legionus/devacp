# Configuration & CLI

`devacp` uses a hybrid configuration model:

- **Main configuration (`devacprc`):** a mutt-style rc file at
  `$XDG_CONFIG_HOME/devacp/devacprc` (or `~/.config/devacp/devacprc`), loaded
  on top of built-in defaults (`src/rc/default.rc`). Pass `--config <PATH>` to
  load an explicit file instead (fails immediately if missing or invalid).
  Repo-local `.devacp.toml` / `devacp.toml` and legacy `config.toml` are never
  loaded.
- **Presets (TOML):** standalone declarative files discovered from
  `agents/*.toml`, `sandboxes/*.toml`, and `projects/*.toml`.

See [`devacprc.example`](../devacprc.example) for a complete reference file,
and the dedicated guides for TUI customization:

- [Keybindings & Commands](keybindings.md) (`bind`, `command`, `%`-commands)
- [Theme & Colors](theme.md) (`color`, `source "theme.rc"`, see also [`theme.rc.example`](../theme.rc.example))
- [Status Bar Format](status-bar.md) (`set chat_format` / `set index_format`)

## `devacprc` Directives

```text
set <option> = <value>
set <bool_option>
unset <option>
reset <option>
bind <contexts> <key_or_chord> <commands> [description]
unbind <contexts> <key_or_chord|*>
command /<name> <commands> [description]
uncommand /<name>
color <key> "<color_value>"
ref add <name> <path> [--mount-in-sandbox] [--desc "<text>"]
ref remove <name>
sandbox-allow <program> [arg ...]
sandbox-allow-clear
source "<path>"
```

- Relative paths in `source` and `ref add` resolve against the directory of
  the rc file that declared them (`~` is expanded). `source` enforces a maximum
  depth of 16 and detects cycles.
- Comments start with `#` outside quotes (quote hex colors like `"#45475a"`).
- Long lines can be continued with a trailing `\`.

## Agent Presets (standalone files)

Agent presets are **not** part of the main config. Each preset is a standalone
TOML file discovered from agents directories in ascending precedence:

1. System: `/usr/share/devacp/agents/`
2. User: `$XDG_CONFIG_HOME/devacp/agents/` (or `~/.config/devacp/agents/`)
3. Extra directory from `--agents-dir <PATH>` or `DEVACP_CONFIG_AGENTS_DIR`

Each file defines exactly one preset via its `name` field (the filename is
free-form) and an optional `description`. A preset with the same `name` in a
higher-precedence directory replaces the lower one wholesale — there is no
field-level merging. Duplicate `name=` within a single directory is an error.

Set the default preset with `default_agent = "<name>"` (defaults to `"agy"`).
The built-in presets (`agy`, `gemini`, `opencode`, `claude`, `codex`) ship as
files in `config/agents/` in the repository; when running from a dev checkout,
point `--agents-dir` (or `DEVACP_CONFIG_AGENTS_DIR`) at that directory.

Each preset file supports `runtime = "host"` (default), `"podman"`, or
`"ssh"`:

```toml
# Project-agnostic Podman agent: source tree is NOT mounted.
# Only auth_dirs (relative to $HOME) and Bearer-authenticated HTTP MCP are exposed.
name = "opencode_podman"
runtime = "podman"
image = "ghcr.io/anomalyco/opencode:latest"
command = "opencode" # optional if the image defines ENTRYPOINT (e.g. ["opencode"])
args = ["acp"]
login_args = ["auth", "login"] # optional interactive TTY command for `devacp login` / `t` in AuthDialog
auth_dirs = [
  ".local/share/opencode",
  { path = ".config/opencode", read_only = true },
]
```

```toml
# Remote SSH agent using automatic `ssh -R` loopback HTTP MCP forwarding:
name = "opencode_ssh"
runtime = "ssh"
host = "devbox"
command = "opencode"
args = ["acp"]
```

Security guards on agent presets:
- Containerized (`podman`) agents default to `network = "host"` so the embedded
  HTTP MCP server stays on loopback (`127.0.0.1`) and OAuth loopback callbacks
  during ACP `authenticate` or interactive login reach the agent from the host
  browser; set `network = "bridge"` explicitly in the preset if isolated
  networking is desired.
- Interactive terminal login: when a preset defines `login_args` (such as
  `login_args = ["acp", "--login"]` for `agy` or `["auth", "login"]` for
  `opencode`), run `devacp login --agent <name>` or press `t` in the TUI
  authentication modal. For Podman presets, `login_args` runs inside
  `podman run -it --rm --network <net>` with `auth_dirs` mounted `:rw` (even
  entries marked `read_only = true`) and without mounting the repository, so
  saved OAuth/API tokens persist in `auth_dirs` across container restarts.
- Containerized (`podman`) and remote (`ssh`) agents isolate `repo.root` behind
  an empty `--tmpfs` (for Podman) and serve the repository strictly through the
  embedded Streamable HTTP MCP server (`Authorization: Bearer <token>` and
  `Host` validation), without bind-mounting `repo.root` into the agent runtime.
- `auth_dirs` entries must be relative paths inside `$HOME` without `..`;
  sensitive directories (`.ssh`, `.gnupg`, `.aws`, `.kube`, `.docker`, `.git`,
  `.config/containers`) are unconditionally rejected.
- Podman/ssh fields (`image`, `auth_dirs`, `network`, `host`) may be present in
  any preset regardless of `runtime`; fields not applicable to the selected
  runtime are ignored with a warning rather than rejected, so presets can be
  shared across runtimes without duplication.
- Switching agents at runtime via `Ctrl+G` or `/agent` on the same
  repository restarts **only** the agent process/container, preserving any
  running sandbox, `refs`, checkpoints, and compatible embedded HTTP MCP server,
  and sends a bounded structured handoff brief (`<agent_handoff_context>`).

## Build & Test Sandboxes (standalone files)

Separate from agents (which have auth tokens/network access), sandbox presets
define clean build/test environments driven by `local`, `podman`, `qemu`, or
`ssh`. Like agent presets, they are **not** part of the main config: each preset is a
standalone TOML file discovered from sandboxes directories in ascending
precedence:

1. System: `/usr/share/devacp/sandboxes/`
2. User: `$XDG_CONFIG_HOME/devacp/sandboxes/` (or `~/.config/devacp/sandboxes/`)
3. Extra directory from `--sandboxes-dir <PATH>` or `DEVACP_CONFIG_SANDBOXES_DIR`

Each file defines exactly one preset via its `name` field (the filename is
free-form) and an optional `description`. A preset with the same `name` in a
higher-precedence directory replaces the lower one wholesale — there is no
field-level merging. Duplicate `name=` within a single directory is an error.
Set the default preset with `default_sandbox = "<name>"`. Stock presets for
`host` (`local`), `fedora` (`podman`), `ubuntu` (`podman`), and `ubuntu-vm`
(`qemu`) ship as files in `config/sandboxes/` in the repository; when running
from a dev checkout, point `--sandboxes-dir` (or `DEVACP_CONFIG_SANDBOXES_DIR`)
at that directory.

```toml
# Podman build sandbox:
name = "linux-clang"
driver = "podman"
image = "localhost/linux-dev:clang-19"
mount = "rw" # "rw" or "ro"
network = "none" # defaults to "none" for Podman
build_dir = "/srv/builds/linux-clang"
cache_dirs = [{ host = "/srv/cache/ccache", container = "/ccache", read_only = false }]
env = { LLVM = "1", ARCH = "x86_64" }
```

```toml
# Local build sandbox:
name = "host"
driver = "local"
build_dir = "/tmp/devacp-build"
```

```toml
# QEMU/KVM cloud-image sandbox:
name = "ubuntu-vm"
driver = "qemu"
image_url = "https://cloud-images.ubuntu.com/releases/resolute/release/ubuntu-26.04-server-cloudimg-amd64.img"
# image_sha256 = "..."       # optional SHA-256 verification of downloaded base image
memory_mb = 2048
cpus = 2
disk_size_gb = 20            # minimum virtual qcow2 overlay size in GiB (default 20)
accel = "kvm"                # "kvm" (default) or "tcg" software fallback
allow_sudo = false           # default false for runtime exec; enabled during cached prepare
# virtiofsd_bin = "/usr/libexec/virtiofsd" # optional explicit path
network = "none"             # "none" (default, QEMU user-net restrict=on) or "user"
```

```toml
# Remote SSH build sandbox:
name = "qemu-vm"
driver = "ssh"
host = "kernel-vm"
workdir = "/src/linux"
```

- When the repository is a linked `git worktree`, `devacp` automatically isolates
  `build_dir` under `<build_dir>/<worktree_slug>` so parallel patchsets never
  overwrite each other's build outputs.
- With `[mcp].access = "edit"`, the active sandbox starts eagerly in the
  background on repo attach or `Ctrl+S` hot-swap (`starting` -> `active` ->
  `idle` in `#{sandbox}`); in `readonly` mode it remains `idle`. Owned
  containers/VMs are stopped cleanly when switching sandboxes or exiting `devacp`.
- Approved `sandbox_exec` calls run as background jobs (at most 4 concurrent) and
  return a `job_id` immediately; poll `sandbox_job_status` for the exit code and
  bounded output. The status bar (`#{sandbox}`) reflects live sandbox state
  (`starting`/`active`/`idle`).
- Owned Podman containers are watched by a detached `podman wait` child: if the
  container dies mid-session (OOM, manual removal), the next `sandbox_exec`
  transparently recreates it. External containers (`container = "..."`) are not
  owned by `devacp` and are only liveness-checked before exec.
- For `driver = "qemu"`, `devacp` requires `image` (local qcow2) and/or
  `image_url` (`http://`/`https://` cloud image):
  - With `auto_pull = true`, missing images from `image_url` are downloaded
    into `~/.cache/devacp/qemu/base/` (verifying `image_sha256` if set); with
    `auto_pull = false`, network download is refused.
  - The primary repository, optional `build_dir`, `cache_dirs`, and `[refs.*]`
    with `mount_in_sandbox = true` are shared into the guest via `virtiofsd`
    (`--sandbox namespace --seccomp kill`, adding `--readonly` for read-only
    mounts). The guest boots using a pure-Rust `NoCloud` ISO 9660 seed
    (`cidata`) and ephemeral loopback SSH credentials (`127.0.0.1:<port>`).
  - Running VMs default to `allow_sudo = false` (override with `allow_sudo = true`),
    `network = "none"` (`restrict=on`), and `disk_size_gb = 20` (thin-provisioned
    `qcow2` overlays grow to at least `disk_size_gb` without shrinking larger
    local images, and `cloud-init` expands `/` with `growpart`/`resize_rootfs`).
    Optional `ssh_user`, `accel` (`"kvm"` or `"tcg"`), `qemu_bin`, and
    `virtiofsd_bin` override defaults.
- Sandbox presets (and trusted `[projects.*]` profiles) can define
  `sandbox_prepare = ["..."]`, `sandbox_shell = "/bin/bash"`,
  `commit_changes = true` (default), `auto_pull = true` (default), and
  `prepare_timeout_sec = 300` for `podman`, `qemu`, and `ssh` drivers (`local`
  forbids `sandbox_prepare`/`sandbox_shell` so the live host is never mutated).
  - With `auto_pull = true`, `devacp` automatically pulls a missing Podman
    base image before running `sandbox_prepare`; set `auto_pull = false` to
    require pre-pulled local images (`--pull=never`).
  - For owned Podman with `commit_changes = true`, `devacp` builds and caches a
    derived image tagged `localhost/devacp-prepared:<hash>` (indexed by base
    image id, shell, and `sandbox_prepare` commands) so subsequent starts work
    even under `network = "none"`.
  - For `qemu` with `commit_changes = true`, `sandbox_prepare` runs in a
    temporary prepare VM with `allow_sudo = true` and network enabled, strips
    prepare-time sudoers and runs `cloud-init clean`, and caches a thin `qcow2`
    backing file under `~/.cache/devacp/qemu/prepared-<hash>.qcow2`. Working
    VMs then boot ephemeral overlays backed by that cached image.
  - With `commit_changes = false`, external containers, or `ssh` VMs, commands
    run sequentially on startup in `starting` state via `SandboxShell`.

The `interactive_shell` option selects the shell started by the TUI `/shell`
command and `devacp sandbox shell`:

```text
# ~/.config/devacp/devacprc
set interactive_shell = "/bin/bash"   # optional; may include arguments, e.g. "/usr/bin/zsh -f"
```

When unset (the default), the guest's `$SHELL` is used, falling back to
`/bin/sh`. The value is validated at config load time (control characters and
empty strings are rejected) and is passed to the sandbox as a single quoted
command word, so it can never inject additional shell syntax.

## Per-Repository Project Profiles (`projects/*.toml`)

Bind a repository (and its linked `git worktree` checkouts via `common_root`)
to per-repo overrides (`default_agent`, `mcp_access`, `message_format`,
`sandbox`, `sandbox_prepare`, `sandbox_allow_commands`, and `[refs.*]`) using
standalone files in `~/.config/devacp/projects/*.toml`:

```toml
# ~/.config/devacp/projects/kbd.toml
name = "kbd"
path = "~/scm/kbd"
default_agent = "opencode"
mcp_access = "edit"
message_format = "markdown"
sandbox = "fedora-c"
commit_changes = true
sandbox_prepare = ["dnf install -y flex bison autoconf"]

[refs.linux]
path = "~/scm/linux"
mount_in_sandbox = true
```

For security, repo-local `.devacp.toml` / `devacp.toml` files are forbidden
from defining `[projects]`. Switching folders in the TUI automatically applies
the matching project profile.

## Read-Only Reference Repositories (`[refs.*]` & `--ref`)

Attach secondary repositories as strictly read-only lookup trees (for example,
Linux kernel headers alongside `strace`, or `xkbcommon` alongside `kbd`):

```toml
[refs.linux]
path = "/usr/src/linux"
description = "Mainline kernel tree for UAPI and syscall lookup"
mount_in_sandbox = false # optional: mount read-only at /refs/linux inside Podman and QEMU sandboxes
```

You can also pass `--ref NAME=PATH` on the CLI (`devacp`, `devacp new`,
`devacp check`, `devacp mcp-serve`). Write tools, checkpoints, and SQLite
`repo_memories`/`sessions` stay strictly isolated to the primary `repo.root`.

## Embedded MCP Server (`[mcp]`)

`devacp` embeds the `devacp-repo` MCP server scoped to the primary repository
root plus configured read-only `[refs.*]`:

```toml
[mcp]
enabled = true
transport = "auto" # "auto", "http", or "stdio"
access = "readonly" # "readonly" or "edit"
bind = "127.0.0.1:0"
# advertise_url = "http://host.containers.internal:{port}/mcp"
max_search_matches = 50
max_tree_entries = 200
```

- **`transport`:** `auto` (default) uses Streamable HTTP (`Authorization: Bearer <token>`)
  when the agent advertises `mcpCapabilities.http == true` — binding `0.0.0.0:0`
  and advertising `http://host.containers.internal:{port}/mcp` for `podman`
  presets (or `127.0.0.1` for `network = "host"` / `host` presets), and
  forwarding a local loopback listener over `ssh -R 127.0.0.1:<port>:127.0.0.1:<port>`
  for `ssh` presets — and falls back to `stdio` (`devacp mcp-serve`) for `host`
  agents that do not support HTTP MCP (such as `agy`). `http` and `stdio`
  override auto-selection explicitly (`stdio` is restricted to `host` agents).
- **`access`:** `readonly` (default) exposes inspection tools only. `edit`
  adds controlled write tools (`repo_write_file`, `repo_edit`,
  `repo_apply_patch`), `repo_git_commit`, and `sandbox_exec`/`sandbox_job_status`/`sandbox_job_cancel`
  (hot-swappable via `Ctrl+S`, including `(none)` to disable). Every mutating
  or `sandbox_exec` call requires interactive confirmation in the TUI permission
  modal (never auto-approved in code; polling `sandbox_job_status` or calling
  `sandbox_job_cancel` needs no extra approval), captures a lightweight
  `git write-tree` checkpoint before the turn's first mutation, and detects
  external host edits (e.g. from `vim`) before rollback.

## Read-Only Tool Loop Guard (`[loop_guard]`)

Two-layer guard protecting against LLM read-only tool-call doom loops
(`repo_search`, `repo_read_context`, etc. repeated identically without edits or
`sandbox_exec` runs):

```toml
[loop_guard]
mode = "warn"          # "off" | "warn" | "cancel"
window_size = 16       # sliding window of recent read-only calls (>= tui_trigger_after)
mcp_warn_after = 2     # soft note in MCP response on 2nd repeat (>= 2)
mcp_error_after = 3    # return isError=true without payload on 3rd+ repeat (>= mcp_warn_after)
tui_trigger_after = 5  # TUI divider warning / auto-cancel threshold (>= mcp_error_after)
```

- **Stateless `in + raw_out` hashing:** Each tracked read-only call hashes its
  canonicalized JSON arguments and raw output (`sha256`). If an external edit
  changes a file between repeats, the output hash changes and fresh content is
  returned without false blocking.
- **Layer 1 (MCP server):** On `mcp_warn_after`, `devacp-repo` prepends a short
  warning header to the response; on `mcp_error_after`+, it returns a concise
  `isError: true` (`Loop detected: ...`) without repeating the payload.
- **Layer 2 (TUI safety net):** At `tui_trigger_after` repeats in the same
  turn, the divider shows a warning badge (`status_warning`); with
  `mode = "cancel"`, `devacp` automatically cancels the ACP turn.
- **Automatic resets & polling exclusion:** State-mutating tools (`repo_edit`,
  `repo_write_file`, `repo_apply_patch`, `repo_git_commit`, `sandbox_exec`,
  `sandbox_job_cancel`, `repo_memory_save`/`delete`) reset the sliding window,
  while `sandbox_job_status` polling is excluded completely.

## CLI Options & Subcommands

TUI flags (apply to `devacp` and `devacp new`):

- `--repo <PATH>` — Target repository or workspace directory (defaults to CWD inside a git repo).
- `--index` — Start in the Sessions & Memories Index instead of opening the current git repository directly.
- `--agent <NAME>` — Agent preset name from the discovered agents directories.
- `--agent-cmd <CMD>` — Ad-hoc ACP command string (e.g. `"opencode acp"`).
- `--agents-dir <PATH>` — Extra directory with agent preset TOML files (highest precedence; overrides `DEVACP_CONFIG_AGENTS_DIR`).
- `--sandbox <NAME>` — Sandbox preset name from the discovered sandboxes directories (overrides `default_sandbox`).
- `--sandboxes-dir <PATH>` — Extra directory with sandbox preset TOML files (highest precedence; overrides `DEVACP_CONFIG_SANDBOXES_DIR`).
- `--projects-dir <PATH>` — Extra directory with trusted project profile TOML files (highest precedence; overrides `DEVACP_CONFIG_PROJECTS_DIR`).
- `--ref <NAME=PATH>` — Attach a read-only reference repository (repeatable).
- `--config <PATH>` — Explicit TOML config file path (disables layered auto-discovery).
- `--mode <MODE>` — Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`).
- `--no-mcp` — Disable attaching the embedded `devacp-repo` MCP server.
- `--mcp-transport <auto|http|stdio>` — Override `[mcp].transport`.
- `--mcp-access <readonly|edit>` — Override `[mcp].access`.
- `--mcp-bind <ADDR>` — Override `[mcp].bind`.
- `--mcp-advertise-url <URL>` — Override `[mcp].advertise_url` (supports `{port}`).
- `--resume [ID]` — Resume a saved `devacp` session directly (latest matching session if `ID` omitted).
- `--log-file <PATH>` — Write diagnostic logs to a file instead of `stderr`.

Subcommands:

- `devacp new [TUI_ARGS]` — Start a new interactive chat session directly in the repository cockpit.
- `devacp mcp-serve --repo <PATH> [--ref NAME=PATH...] [--mcp-access readonly|edit] [--config <PATH>] [--log-file <PATH>]` — Run standalone `stdio` JSON-RPC 2.0 MCP (`stdout` reserved strictly for JSON-RPC frames).
- `devacp check ...` — Non-interactive ACP handshake, MCP attachment, `refs`, and sandbox validation check.
- `devacp ws list [--repo <PATH>]` / `devacp ws new <NAME> [--base <REF>] [--path <PATH>] [--repo <PATH>]` — Manage linked `git worktree` workspaces for parallel patchsets without cloning.
- `devacp sessions [--repo <PATH>] [--all] [--query <QUERY>] [--export <ID>] [--config <PATH>]` — List threaded sessions or export JSONL to `stdout`.
- `devacp memory <list|search|get|set|rm> ...` — Manage repository-scoped persistent memory notes.

## Embedded `devacp-repo` MCP Tools

Read-only tools (available in both `readonly` and `edit` modes; accept optional
`repo` selector defaulting to the primary repository):

| Tool | Purpose |
|---|---|
| `repo_refs_list` | List configured read-only reference repositories (`name`, description, branch/`HEAD`) |
| `repo_overview` | Git root, branch, HEAD, dirty count, extension breakdown, key manifests, depth-2 tree |
| `repo_tree` | `.gitignore`-aware directory listing with depth, glob, and entry limits |
| `repo_search` | Ripgrep search (`grep-searcher`) with regex, case, glob, context, and `files_only` |
| `repo_symbols` | `tree-sitter` AST symbol outline + regex fallback |
| `repo_read_context` | Targeted line-range or symbol-name file reader with 1-based line numbers |
| `repo_git_status` | Branch tracking summary, staged/unstaged/untracked lists, and diff stat |
| `repo_git_diff` | Unified diff (`--no-ext-diff --no-textconv`) with validated base revision and path filter |
| `repo_git_show` | Specific commit metadata, `--stat`, and unified diff (`--no-ext-diff --no-textconv`) |
| `repo_git_log` | Recent commits with optional path, `--grep`, and `--stat` filters |
| `repo_related_files` | Local imports/`mod` references, reverse repo mentions, and git co-change history |
| `repo_session_search` | FTS5/tag search over past `devacp` sessions (primary repository only) |
| `repo_session_read` | Read bounded `User`/`Assistant` turns from a past session (primary repository only) |
| `repo_memory_list` | List saved memory keys, titles, sources, and tags (primary repository only) |
| `repo_memory_search` | FTS5/tag search over repository memory notes (primary repository only) |
| `repo_memory_save` | Create or update a memory note by key (primary repository; when `allow_agent_write = true`) |
| `repo_memory_delete` | Delete a memory note by key (primary repository; when `allow_agent_write = true`) |

Gated `edit`-mode tools (primary repository only; require `--mcp-access edit`
and per-call user approval):

| Tool | Purpose |
|---|---|
| `repo_write_file` | Create or overwrite a regular file inside primary `repo.root` (captures checkpoint first) |
| `repo_edit` | Exact unique/all substring replacement inside primary `repo.root` |
| `repo_apply_patch` | Apply a structured unified diff (`git apply`) cleanly inside primary `repo.root` |
| `repo_git_commit` | Create or amend a git commit in primary `repo.root` with optional `paths`, `all`, `signoff`, `amend`, `no_edit`, and `allow_empty` (always requires per-commit user approval) |
| `sandbox_exec` | Start `argv` inside the active sandbox (`local`/`podman`/`qemu`/`ssh`) as a background job (relative `cwd`, `timeout_sec` default 120 / max 3600); returns a `job_id` immediately — poll `sandbox_job_status` for the exit code and bounded (64 KiB) sanitized output; requires a sandbox configured |
| `sandbox_job_status` | Poll a background `sandbox_exec` job by `job_id`: state, elapsed time, exit code, `timed_out`/`truncated` flags, and bounded stdout/stderr (no additional approval needed for polling) |
| `sandbox_job_cancel` | Cancel a running background `sandbox_exec` job by `job_id` (kills the host process and recreates owned Podman containers or QEMU VMs to clean up orphaned children; no additional approval needed) |
