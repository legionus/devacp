# Configuration & CLI

`devacp` uses a single unified mutt-style configuration format (`devacprc`) for
options, keybindings, `:` commands, colors, agent presets, sandbox presets,
and per-repository project profiles.

- **Default discovery (when `--config` is omitted):** built-in defaults
  (`src/rc/default.rc`), then `/usr/share/devacp/devacprc` (if present), then
  `$XDG_CONFIG_HOME/devacp/devacprc` (or `~/.config/devacp/devacprc`, if present).
- **Explicit config:** pass `--config <PATH>` (for example,
  `devacp --config config/devacprc` from a checkout) to load only that file on
  top of `default.rc`. Relative `source` and `ref add` paths resolve from the
  directory of the rc file that declares them.
- Repo-local `.devacp.toml` / `devacp.toml` and legacy `config.toml` are never
  loaded.

See [`config/devacprc`](../config/devacprc) for a ready-to-run configuration
loading `config/agents/*.rc`, `config/sandboxes/*.rc`, and `config/theme.rc`,
and the dedicated guides for TUI customization:

- [Keybindings & Commands](keybindings.md) (`bind`, `command`, `%`-commands)
- [Theme & Colors](theme.md) (`color`, `source "theme.rc"`, see also [`config/theme.rc`](../config/theme.rc))
- [Status Bar Format](status-bar.md) (`set chat_format` / `set index_format`)

## `devacprc` Directives

```text
set <option> = <value>
set <bool_option>
unset <option>
reset <option>
bind <contexts> <key_or_chord> <commands> [description]
unbind <contexts> <key_or_chord|*>
command <name> <commands> [description]
uncommand <name>
color <key> "<color_value>"
ref add <name> <path> [--mount-in-sandbox] [--desc "<text>"]
ref remove <name>
sandbox-allow <program> [arg ...]
sandbox-allow-clear
agent <name> { ... }   | agent remove <name>
sandbox <name> { ... } | sandbox remove <name>
project <name> { ... } | project remove <name>
source "<path_or_glob>"
```

- Inside `agent`, `sandbox`, and `project` blocks, scalar options use the same
  `set <option> = <value>`, `set <bool_option>`, and `unset <option>` syntax
  as top-level directives, while list/action entries use command directives
  (`args`, `login-args`, `dir`, `cache-dir`, `env`, `prepare`,
  `sandbox-allow`, `ref add`).
- Relative paths in `source` and `ref add` resolve against the directory of
  the rc file that declared them (`~` is expanded). `source` supports simple
  filename globs (`*`, `?`, `[...]`) sorted lexicographically; zero matches or a
  missing parent directory for a glob pattern is a silent no-op, while a missing
  explicit non-glob path is an error. `source` enforces a maximum depth of 16
  and detects cycles.
- Comments start with `#` outside quotes (quote hex colors like `"#45475a"`).
- Long lines can be continued with a trailing `\`.

## General Options Reference

Top-level `set`/`unset`/`reset` options (defaults shown; unknown options are
rejected at config load time):

| Option | Default | Purpose |
|---|---|---|
| `default_agent` | unset | Agent preset launched automatically; unset/missing opens the Agent Picker (`Ctrl+G` / `:agent-popup`) |
| `default_sandbox` | unset | Sandbox preset selected on repo attach (overridden by `--sandbox`) |
| `skills_dir` | unset | Directory of `<name>/SKILL.md` Agent Skills mounted read-only at `/skills` in Podman/QEMU sandboxes, exposed via `/` autocomplete and `skill_list`/`skill_read` MCP tools |
| `interactive_shell` | guest `$SHELL`, then `/bin/sh` | Shell for the TUI `/shell` command and `devacp sandbox shell`; may include arguments, validated at load time |
| `message_format` | `"markdown"` | `"markdown"` or `"raw"` transcript rendering (toggle via `%message-format`) |
| `plan_banner_mode` | `"compact"` | `"compact"`, `"expanded"`, or `"hidden"` session plan banner (cycle via `:plan-toggle`) |
| `edit_preview_lines` | `8` | Maximum inline diff lines rendered for `repo_edit`/`repo_write_file`/`repo_apply_patch` previews (`0` = show all) |
| `search_preview_lines` | `6` | Maximum inline match lines rendered per file for `repo_search` (`0` = show all) |
| `clipboard_command` | unset (OSC 52 escape) | External clipboard helper for `%copy`, e.g. `set clipboard_command = "wl-copy"` |
| `chord_timeout_ms` | `1000` | Chord matching window for space-separated binds (e.g. `"g g"`) |
| `show_thoughts` | true | Render agent thinking/reasoning blocks in the transcript (toggle via `Ctrl+x Ctrl+t`) |
| `collapse_tools` | false | Collapse consecutive completed read-only tool calls into a summary line (toggle via `Ctrl+x Ctrl+o`) |
| `notify_mode` | `"off"` | Out-of-focus terminal notifications (`"off"`, `"bel"`, `"osc9"`, or `"osc777"`) for permission/input prompts and long turns |
| `window_title` | true | Update the terminal window title (OSC 2) with repository and live agent status |
| `mouse` | true | Enable terminal mouse capture for scrolling and click navigation |
| `chat_format` / `index_format` | see [Status Bar](status-bar.md) | tmux-style status bar templates |
| `mcp_*`, `loop_guard_*` | see below | Embedded MCP server and read-only loop guard settings |
| `container_*`, `containerfiles_dir` | see below | Generated agent `Containerfile` recipe |

## Session History Options (`set sessions_*`)

```text
set sessions_enabled = true
set sessions_delete_agent_session_on_exit = true
set sessions_max_replay_bytes = 16384
# set sessions_db_path = "/path/to/sessions.db"
```

- `sessions_enabled` (default `true`) — record chat history, FTS5 search, and handoff briefs in SQLite.
- `sessions_db_path` — database location; defaults to `$XDG_DATA_HOME/devacp/sessions.db` (`~/.local/share/devacp/sessions.db`); relative paths resolve from the declaring rc file.
- `sessions_delete_agent_session_on_exit` (default `true`) — remove the remote agent's own session on exit so the next launch starts fresh.
- `sessions_max_replay_bytes` (default `16384`) — bounded amount of persisted transcript replayed as context when resuming a session.

## Memory Notes Options (`set memory_*`)

```text
set memory_enabled = true
set memory_allow_agent_write = true
set memory_max_memories_per_repo = 500
set memory_max_memory_bytes = 16384
```

- `memory_enabled` (default `true`) — repository-scoped persistent memory notes (`devacp memory ...`, `repo_memory_*` MCP tools).
- `memory_allow_agent_write` (default `true`) — expose `repo_memory_save` / `repo_memory_delete` to agents; set `false` to keep memory notes human-managed only.
- `memory_max_memories_per_repo` (default `500`) — maximum stored notes per repository.
- `memory_max_memory_bytes` (default `16384`) — per-note body size bound; saves exceeding it are rejected.

## Agent Presets (`agent <name> { ... }`)

Define agent presets inline in `devacprc` or in standalone files included via
`source "agents/*.rc"`. Re-declaring an existing preset name replaces it
wholesale; remove one with `agent remove <name>`.

Stock presets for `agy`, `opencode`, `claude`, and `codex` ship under
`config/agents/*.rc` and are included by `config/devacprc`.

```text
agent opencode_podman {
    set description = "OpenCode in Podman"
    set runtime = "podman"
    set image = "ghcr.io/anomalyco/opencode:latest"
    set command = "opencode"
    args "acp"
    login-args "auth" "login"
    dir ".local/share/opencode"
    dir ".config/opencode" --ro
    skill-dirs ".config/opencode/skills" ".config/opencode/commands" ".local/share/opencode/skills" ".agents/skills"
}

agent opencode_ssh {
    set runtime = "ssh"
    set host = "devbox"
    set command = "opencode"
    args "acp"
}

agent ollama {
    set description = "Local Ollama (native API)"
    set runtime = "ollama"
    set url = "http://127.0.0.1:11434"
    set model = "qwen4:35b-a3b"
    set num_ctx = 65536
    set thinking = "high"
    set keep_alive = "10m"
    set temperature = "0.2"
    set max_steps = 40
    # set api_key_env = "OLLAMA_API_KEY"
}
```

Native Ollama (`runtime = "ollama"`) presets spawn the companion
`devacp-provider-ollama` binary (built by default via the `provider-ollama`
Cargo feature) over stdio ACP and attach the embedded Streamable HTTP MCP
server. Optional fields: `url` (default `http://127.0.0.1:11434`), `model`
(otherwise the first tool-capable model from `/api/tags`), `num_ctx` (defaults
to at least `32768` or the model's `serving_context_length` when higher),
`thinking` (`off|false|true|on|low|medium|high|xhigh`, validated against
`/api/show`), `keep_alive`, `temperature` (`0.0..=2.0`), `max_steps` (default
`40`), and `api_key_env` (name of an environment variable holding a Bearer
token for remote/proxied Ollama servers — raw secrets are never placed in
`devacprc`).

Security guards on agent presets:
- Containerized (`podman`) agents default to `network = "host"` so the embedded
  HTTP MCP server stays on loopback (`127.0.0.1`) and OAuth loopback callbacks
  during ACP `authenticate` or interactive login reach the agent from the host
  browser; set `network = "bridge"` explicitly in the preset if isolated
  networking is desired.
- Interactive terminal login: when a preset defines `login-args` (such as
  `login-args "acp" "--login"` for `agy` or `login-args "auth" "login"` for
  `opencode`), run `devacp login --agent <name>` or press `t` in the TUI
  authentication modal. For Podman presets, `login_args` runs inside
  `podman run -it --rm --network <net>` with `dirs` mounted `:rw` (even
  entries marked `--ro`) and without mounting the repository, so
  saved OAuth/API tokens persist in `dirs` across container restarts.
- Containerized (`podman`) and remote (`ssh`) agents isolate `repo.root` behind
  an empty `--tmpfs` (for Podman) and serve the repository strictly through the
  embedded Streamable HTTP MCP server (`Authorization: Bearer <token>` and
  `Host` validation), without bind-mounting `repo.root` into the agent runtime.
- `dir` entries must be relative paths inside `$HOME` without `..`;
  sensitive directories (`.ssh`, `.gnupg`, `.aws`, `.kube`, `.docker`, `.git`,
  `.config/containers`) are unconditionally rejected. Missing `dir` paths are
  created automatically on launch and login for both `host` and `podman`
  runtimes.
- `skill-dirs "<dir1>" "<dir2>" ...` (alias `skill_dirs`, clear with
  `unset skill_dirs`) lists home-relative agent skill directories to overlay
  with read-only empty `--tmpfs` mounts on Podman ACP launches (skipping
  missing paths under `--ro` parent `dir` mounts). Login containers do not
  mask `skill-dirs`, and `host`/`ssh`/`ollama` runtimes ignore the directive.
- Podman/ssh fields (`image`, `network`, `host`) may be present in
  any preset regardless of `runtime`; fields not applicable to the selected
  runtime are ignored with a warning rather than rejected, so presets can be
  shared across runtimes without duplication.
- Optional `set acp_version = 1` or `set acp_version = 2` pins the ACP
  protocol version for an agent preset. When unset (the default), `devacp`
  attempts ACP v2 negotiation and automatically downgrades to v1 if the agent
  responds with `protocolVersion: 1` or rejects v2 initialize parameters.
- `default_agent` is optional (unset by default). When no agent preset is
  configured — or a configured `default_agent` / last-session agent is missing —
  the TUI opens directly in `Idle` state with the `AgentPicker` (`Ctrl+G` /
  `:agent-popup`) showing configured presets alongside built-in ACP recipes and an
  availability column (`available`, `remote`, `checking`, `missing`).
  - Selecting a `missing` `podman` recipe (or pressing `u` to upgrade) builds
    a container image from the recipe (with live logs and cancel/retry),
    persists `agents/<name>-podman.rc` (or appends to `devacprc` if
    `source "agents/*.rc"` is not present), creates its `dir` entries, and
    launches the agent automatically.
  - Selecting a `missing` `host` agent displays the manual installation command
    without executing remote scripts on the host.
- Switching agents at runtime via `Ctrl+G` or `:agent-popup` on the same
  repository restarts **only** the agent process/container, preserving any
  running sandbox, `refs`, checkpoints, and compatible embedded HTTP MCP server,
  and sends a bounded structured handoff brief (`<agent_handoff_context>`).

### Containerized Agent Builds (`set container_*`)

Built-in ACP recipes (`opencode`, `agy`, `claude`, `codex`, `gemini`, `goose`,
`qwen`, `kimi`, `copilot`, `vibe`) render their `Containerfile` from flat
`set container_*` options (defaulting to an Ubuntu base image and local tags
`localhost/devacp-agent-<name>:latest`):

- `container_base_image` — Base image passed to `FROM` (default: `docker.io/library/ubuntu:latest`).
- `container_image_prefix` — Tag prefix for built images (default: `localhost/devacp-agent`).
- `container_install_cmd` — Package install command template supporting `{packages}`.
- `container_packages` — Base packages installed in a shared cached layer (default: `ca-certificates curl bash tar`).
- `container_packages_npm`, `container_packages_pip`, `container_packages_scr` — Method-specific packages.
- `container_extra_packages` — Extra packages added to all generated agent images.
- `container_pip_venv` — Virtualenv path for `pip`-installed agents (default: `/opt/devacp/agent`).
- `container_run_npm`, `container_run_pip`, `container_run_scr` — Install command templates supporting `{link}`, `{venv}`, and `{env}`.
- `containerfiles_dir` — Directory containing optional per-agent `Containerfile.<name>` overrides. Relative paths resolve from the directory of the `devacprc` file (matching `source`); defaults to `containers` beside `devacprc`.

Existing `agents/<name>-<runtime>.rc` files are never overwritten by dynamic
provisioning, allowing custom images or overrides to be edited in place.

## Build & Test Sandboxes (`sandbox <name> { ... }`)

Define reproducible build/test environments driven by `local`, `podman`, `qemu`,
or `ssh` inline in `devacprc` or in files included via `source "sandboxes/*.rc"`.
Set the default preset with `set default_sandbox = "<name>"`. Stock presets for
`host`, `fedora`, `ubuntu`, `ubuntu-vm`, `ubuntu-vm-arm64`, and
`ubuntu-vm-riscv64` ship under `config/sandboxes/*.rc`.

```text
sandbox linux-clang {
    set driver = "podman"
    set image = "localhost/linux-dev:clang-19"
    set mount = "rw"
    set network = "none"
    set build_dir = "/srv/builds/linux-clang"
    cache-dir "/srv/cache/ccache" "/ccache"
    env LLVM = "1"
    env ARCH = "x86_64"
}
```

- When the repository is a linked `git worktree`, `devacp` automatically isolates
  `build_dir` under `<build_dir>/<worktree_slug>` so parallel patchsets never
  overwrite each other's build outputs.
- With `mcp_access = "edit"`, the active sandbox starts eagerly in the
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
- Sandboxes accept optional normalized `os` and `arch` fields using OCI/Go
  naming (`x86_64` -> `amd64`, `aarch64` -> `arm64`, `macos` -> `darwin`,
  etc.):
  - `local` sandboxes automatically detect host `os`/`arch` and reject explicit
    overrides.
  - `podman` sandboxes inspect image/container metadata (`{{.Os}}`,
    `{{.Architecture}}`) when unset, and forward `--platform <os>/<arch>` on
    `pull`, `build`, and `run` when explicitly configured (re-pulling if a
    local image mismatches and `auto_pull = true`).
  - `qemu` sandboxes default to `os = "linux"` and host `arch`, and support
    cross-architecture guests (`amd64`, `arm64`, `riscv64`).
  - The resolved platform is surfaced in `devacp check`, the sandbox picker
    (`Ctrl+S`), status bar variables (`#{sandbox_os}`, `#{sandbox_arch}`),
    `sandbox_exec` prompts/responses, and `<sandbox_environment>` notices.
- For `driver = "qemu"`, `devacp` requires `image` (local qcow2) and/or
  `image_url` (`http://`/`https://` cloud image):
  - With `auto_pull = true`, missing images from `image_url` are downloaded
    into `~/.cache/devacp/images/` (verifying `image_sha256` if set); with
    `auto_pull = false`, network download is refused.
  - Compressed base images (`.gz`, `.xz`, `.zst`, `.bz2`, `.lz4`, detected by
    magic bytes) are stream-decompressed without invoking a shell via the
    matching host tool (`gzip`, `xz`, `zstd`, `bzip2`, `lz4`). For downloaded
    images, `image_sha256` verifies the downloaded archive and a `.sha256`
    sidecar records source and unpacked hashes for cache hits; compressed local
    `image` files are unpacked into `~/.cache/devacp/images/` without modifying
    the source archive.
  - Cross-architecture guests automatically select `qemu-system-x86_64` (`q35`),
    `qemu-system-aarch64` (`virt`), or `qemu-system-riscv64` (`virt`), default
    to `accel = "kvm"` on Linux native arch, `accel = "hvf"` on macOS native
    arch (adding `highmem=on` for ARM64), or `accel = "tcg"` on cross-arch
    (explicit `kvm`/`hvf` is rejected on wrong host OS or cross-arch), and
    auto-discover UEFI/U-Boot firmware from QEMU JSON descriptors, standard
    distro paths, and Homebrew (`/opt/homebrew/share/qemu/...`). Use
    `firmware = "/path/to/..."` to override (passed via `-kernel` for RISC-V
    U-Boot ELF/bin, or `-bios` otherwise).
  - The primary repository, optional `build_dir`, `cache_dirs`, optional
    `skills_dir` (read-only at `/skills`), and `ref add` entries with
    `--mount-in-sandbox` are shared into the guest via `share_backend`:
    - `"virtiofs"` (default on Linux host + Linux guest): `virtiofsd`
      (`--sandbox namespace --seccomp kill`, adding `--readonly` for read-only
      mounts).
    - `"9p"` (default on macOS host or FreeBSD guest): QEMU built-in
      `-fsdev local,security_model=none` (adding `readonly=on` for read-only
      mounts) + `virtio-9p-pci`. `share_backend = "virtiofs"` is rejected on
      non-Linux hosts and FreeBSD guests.
  - Both Linux (`cloud-init`) and FreeBSD 15+ (`os = "freebsd"`, official
    `BASIC-CLOUDINIT` images using built-in `nuageinit` and `p9fs`) are
    supported. The stock presets include `freebsd-vm` (`amd64`) and
    `freebsd-vm-arm64` (`arm64`). FreeBSD guests configure DHCP on `vtnet0`,
    load `virtio_p9fs` to mount 9P shares, and reset via `touch /firstboot`
    during `prepare` caching. The guest boots using a pure-Rust `NoCloud` ISO
    9660 seed with lowercase volume id `cidata` and ephemeral loopback SSH
    credentials (`127.0.0.1:<port>`).
  - Running VMs always provision separate ephemeral SSH keys for `ssh_user`
    and `root` (with `disable_root: false` and `PermitRootLogin prohibit-password`)
    so the user can always attach with `devacp sandbox shell --root` or
    `/shell --root`. Agent access to root via `sandbox_exec` with
    `run_as = "root"` defaults to `allow_root = false` (override with
    `allow_root = true` on `qemu` or `podman`).
  - VMs default to `network = "none"` (`restrict=on`) and `disk_size_gb = 20`
    (thin-provisioned `qcow2` overlays grow to at least `disk_size_gb` without
    shrinking larger local images, and Linux `cloud-init` expands `/` with
    `growpart`/`resize_rootfs`). Optional `ssh_user` (cannot be `"root"`),
    `accel` (`"kvm"`, `"hvf"`, or `"tcg"`), `share_backend` (`"virtiofs"` or
    `"9p"`), `qemu_bin`, `firmware`, and `virtiofsd_bin` override defaults.
- Sandbox presets (and trusted `project <name> { ... }` profiles) can define
  `prepare <root|user> "..."` steps along with `set sandbox_shell = "/bin/bash"`,
  `set commit_changes = true` (default), `set auto_pull = true` (default), and
  `set prepare_timeout_sec = 300` for `podman`, `qemu`, and `ssh` drivers (`ssh`
  rejects `prepare root`; `local` ignores `prepare`/`sandbox_shell` with a
  warning so the live host is never mutated).
  - With `auto_pull = true`, `devacp` automatically pulls a missing Podman
    base image before running `prepare` steps; set `auto_pull = false` to
    require pre-pulled local images (`--pull=never`).
  - For owned Podman with `commit_changes = true`, `devacp` builds and caches a
    derived image tagged `localhost/devacp-prepared:<hash>` (indexed by base
    image id, shell, and `prepare` steps including role), switching to
    `USER 0` for `prepare root` and restoring the image's default user for
    `prepare user` and the final image, so subsequent starts work even under
    `network = "none"`.
  - For `qemu` with `commit_changes = true`, `prepare` steps run in a
    temporary prepare VM with network enabled (using the ephemeral `root` SSH
    key for `prepare root` and `ssh_user` for `prepare user`), remove
    `/root/.ssh/authorized_keys`, reset first-boot state (`cloud-init clean`
    on Linux or `touch /firstboot` on FreeBSD) via direct root SSH, and cache a
    thin `qcow2` backing file under `~/.cache/devacp/qemu/prepared-<hash>.qcow2`. Working
    VMs then boot ephemeral overlays backed by that cached image.
  - With `commit_changes = false`, external containers, or `ssh` VMs, commands
    run sequentially on startup in `starting` state via `SandboxShell`.

The `interactive_shell` option selects the shell started by the TUI `/shell`
(`/shell --root`) command and `devacp sandbox shell` (`--root`):

```text
# ~/.config/devacp/devacprc
set interactive_shell = "/bin/bash"   # optional; may include arguments, e.g. "/usr/bin/zsh -f"
```

When unset (the default), the guest's `$SHELL` is used, falling back to
`/bin/sh`. The value is validated at config load time (control characters and
empty strings are rejected) and is passed to the sandbox as a single quoted
command word, so it can never inject additional shell syntax.

## Per-Repository Project Profiles (`project <name> { ... }`)

Bind a repository (and its linked `git worktree` checkouts via `common_root`)
to per-repo overrides (`default_agent`, `mcp_access`, `message_format`,
`sandbox`, `skills_dir`, `prepare`, `sandbox-allow`, and `ref add`) inline in
`devacprc` or via `source "projects/*.rc"`:

```text
project kbd {
    set path = "~/scm/kbd"
    set default_agent = "opencode"
    set mcp_access = "edit"
    set message_format = "markdown"
    set sandbox = "fedora"
    set commit_changes = true
    prepare root "dnf install -y flex bison autoconf"
    sandbox-allow cargo check
    ref add linux "~/scm/linux" --mount-in-sandbox
}
```

For security, repo-local `.devacp.toml` / `devacp.toml` files are never loaded.
Switching folders in the TUI automatically applies the matching project profile.

## Read-Only Reference Repositories (`ref add` & `--ref`)

Attach secondary repositories as strictly read-only lookup trees (for example,
Linux kernel headers alongside `strace`, or `xkbcommon` alongside `kbd`):

```text
ref add linux /usr/src/linux --desc "Mainline kernel tree for UAPI and syscall lookup"
# Add --mount-in-sandbox to mount read-only at /refs/linux inside Podman and QEMU sandboxes
```

You can also pass `--ref NAME=PATH` on the CLI (`devacp`, `devacp new`,
`devacp check`, `devacp mcp-serve`). Write tools, checkpoints, and SQLite
`repo_memories`/`sessions` stay strictly isolated to the primary `repo.root`.

## Embedded MCP Server (`set mcp_*`)

`devacp` embeds the `devacp-repo` MCP server scoped to the primary repository
root plus configured read-only `ref add` trees:

```text
set mcp_enabled = true
set mcp_transport = "auto" # "auto", "http", or "stdio"
set mcp_access = "readonly" # "readonly" or "edit"
set mcp_bind = "127.0.0.1:0"
# set mcp_advertise_url = "http://host.containers.internal:{port}/mcp"
set mcp_max_search_matches = 50
set mcp_max_tree_entries = 200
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

## Read-Only Tool Loop Guard (`set loop_guard_*`)

Two-layer guard protecting against LLM read-only tool-call doom loops
(`repo_search`, `repo_read_context`, etc. repeated identically without edits or
`sandbox_exec` runs):

```text
set loop_guard_mode = "warn"          # "off" | "warn" | "cancel"
set loop_guard_window_size = 16       # sliding window of recent read-only calls (>= tui_trigger_after)
set loop_guard_mcp_warn_after = 2     # soft note in MCP response on 2nd repeat (>= 2)
set loop_guard_mcp_error_after = 3    # return isError=true without payload on 3rd+ repeat (>= mcp_warn_after)
set loop_guard_tui_trigger_after = 5  # TUI divider warning / auto-cancel threshold (>= mcp_error_after)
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
- `--agent <NAME>` — Agent preset name defined via `agent <name> { ... }`.
- `--agent-cmd <CMD>` — Ad-hoc ACP command string (e.g. `"opencode acp"`).
- `--sandbox <NAME>` — Sandbox preset name defined via `sandbox <name> { ... }` (overrides `default_sandbox`).
- `--ref <NAME=PATH>` — Attach a read-only reference repository (repeatable).
- `--config <PATH>` — Explicit `devacprc` config file path (loads only this file on top of `default.rc`).
- `--mode <MODE>` — Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`).
- `--no-mcp` — Disable attaching the embedded `devacp-repo` MCP server.
- `--mcp-transport <auto|http|stdio>` — Override `mcp_transport`.
- `--mcp-access <readonly|edit>` — Override `mcp_access`.
- `--mcp-bind <ADDR>` — Override `mcp_bind`.
- `--mcp-advertise-url <URL>` — Override `mcp_advertise_url` (supports `{port}`).
- `--resume [ID]` — Resume a saved `devacp` session directly (latest matching session if `ID` omitted).
- `--log-file <PATH>` — Write diagnostic logs to a file instead of `stderr`.

Subcommands:

- `devacp login --agent <NAME> [--repo <PATH>] [--config <PATH>]` — Run an agent preset's interactive terminal login command (`login-args`) in a detached `podman run -it` container or on the host.
- `devacp sandbox shell [NAME]` / `devacp sandbox logs [NAME] [--follow] [--source all|prepare|console|qemu]` / `devacp sandbox list [--format <FORMAT>]` — Open an interactive shell inside a running sandbox, inspect sandbox logs, and list sandboxes with live status.
- `devacp new [TUI_ARGS]` — Start a new interactive chat session directly in the repository cockpit.
- `devacp mcp-serve --repo <PATH> [--ref NAME=PATH...] [--mcp-access readonly|edit] [--config <PATH>] [--log-file <PATH>]` — Run standalone `stdio` JSON-RPC 2.0 MCP (`stdout` reserved strictly for JSON-RPC frames).
- `devacp check ...` — Non-interactive ACP handshake, MCP attachment, `refs`, and sandbox validation check.
- `devacp agent list [--config <PATH>] [--format <FORMAT>]` — List configured presets and built-in ACP recipes with `available`/`remote`/`missing` status.
- `devacp agent show <NAME> [--config <PATH>]` — Inspect a built-in ACP recipe, its `dir` entries, target image, `Containerfile` source, and manual host install command.
- `devacp agent build <NAME> [--upgrade] [--no-save] [--print-containerfile] [--config <PATH>]` — Build or upgrade a recipe's Podman container image and persist `agents/<name>-podman.rc` (unless `--no-save`).
- `devacp ws list [--repo <PATH>] [--format <FORMAT>]` / `devacp ws new <NAME> [--base <REF>] [--path <PATH>] [--repo <PATH>]` — Manage linked `git worktree` workspaces for parallel patchsets without cloning.
- `devacp sessions [--repo <PATH>] [--all] [--query <QUERY>] [--export <ID>] [--format <FORMAT>] [--config <PATH>]` (also `devacp sessions list ...`) — List threaded sessions or export JSONL to `stdout`.
- `devacp memory <list|search|get|set|rm> ...` — Manage repository-scoped persistent memory notes.
- `devacp system df [--config <PATH>] [--format <FORMAT>]` — Report disk usage and reclaimable space across job logs, sandbox/build logs, `devacp-*` Podman containers/images, and QEMU VM caches.
- `devacp system prune [--dry-run] [-f|--force] [--all] [--only <CATEGORY>...] [--job-logs|--logs|--containers|--vm-runs|--sandbox-images|--agent-images|--vm-snapshots|--vm-images] [--older-than <DURATION>] [--config <PATH>]` — Safely remove stale logs, stopped `devacp-*` containers, and orphaned QEMU runs (plus heavy caches with explicit flags or `--all`), protecting active sessions, live sandboxes, running containers, and live QEMU backing files.

`--format <FORMAT>` on the list commands (`memory list/search`, `sessions`,
`sandbox list`, `ws list`, `agent list`) renders one line per row from a
`{placeholder}` template; `{{`/`}}` escape literal braces and `\t`, `\n`, `\r`,
`\\` are escape sequences. Placeholders per command:

- `memory list/search`: `id`, `key`, `root`, `repo`, `src`, `agent`, `created`, `last_update` (alias `updated`), `title`, `tags`, `snippet`; e.g. `devacp memory list --format '{key}'` to get untruncated keys for `devacp memory get`.
- `sessions`: `id`, `repo`, `root`, `branch`, `agent`, `model`, `mode`, `title`, `subject`, `tags`, `created`, `last_update`, `messages`.
- `sandbox list`: `name`, `status`, `driver`, `repo`, `pid`, `logs`.
- `ws list`: `path`, `head`, `branch`, `bare`, `detached`, `current`.
- `agent list`: `name`, `runtime`, `status`, `source`, `command`.
- `system df`: `type`, `total`, `active`, `size`, `size_bytes`, `reclaimable`, `reclaimable_bytes`, `reclaimable_count`.

## Embedded `devacp-repo` MCP Tools

Read-only tools (available in both `readonly` and `edit` modes; accept optional
`repo` selector defaulting to the primary repository):

| Tool | Purpose |
|---|---|
| `repo_refs_list` | List configured read-only reference repositories (`name`, description, branch/`HEAD`) |
| `skill_list` | List configured `devacp` skills (`name`, description, `/skills/<name>` sandbox path, and auxiliary files) when `skills_dir` has skills |
| `skill_read` | Read `SKILL.md` (default) or a bounded text file strictly inside a configured skill directory |
| `repo_overview` | Git root, branch, HEAD, dirty count, extension breakdown, key manifests, depth-2 tree |
| `repo_tree` | `.gitignore`-aware directory listing with depth, glob, and entry limits |
| `repo_search` | Ripgrep search (`grep-searcher`) with regex, case, glob, context, and `files_only` |
| `repo_symbols` | `tree-sitter` AST symbol outline + regex fallback |
| `repo_read_context` | Targeted line-range or symbol-name file reader with 1-based line numbers |
| `repo_read_batch` | Read multiple targeted line ranges or symbols across files in one call |
| `repo_git_status` | Branch tracking summary, staged/unstaged/untracked lists, and diff stat |
| `repo_git_diff` | Unified diff (`--no-ext-diff --no-textconv`) with validated base revision and path filter |
| `repo_git_show` | Specific commit metadata, `--stat`, and unified diff (`--no-ext-diff --no-textconv`) |
| `repo_git_log` | Recent commits with optional `rev`, `author`, `pickaxe` (`-S`/`-G`), `path`, `--grep`, and `--stat` filters |
| `repo_git_blame` | Bounded per-line `git blame` attribution with deduplicated commit legend |
| `repo_git_refs` | List `HEAD`, local branches, remotes, and recent tags |
| `repo_related_files` | Local imports/`mod` references, reverse repo mentions, and git co-change history |
| `repo_session_search` | FTS5/tag search over past `devacp` sessions (primary repository only) |
| `repo_session_read` | Read bounded `User`/`Assistant` turns from a past session (primary repository only) |
| `repo_memory_list` | List saved memory keys, titles, sources, and tags (primary repository only) |
| `repo_memory_get` | Fetch a single saved memory note by exact key (primary repository only) |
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
| `repo_delete_file` | Delete a regular file inside primary `repo.root` (captures checkpoint first) |
| `repo_move_file` | Move or rename a regular file inside primary `repo.root` with overwrite guard (captures checkpoint first) |
| `repo_git_commit` | Create or amend a git commit in primary `repo.root` with optional `paths`, `all`, `signoff`, `amend`, `no_edit`, and `allow_empty` (always requires per-commit user approval) |
| `sandbox_info` | Inspect the active sandbox (`name`, `driver`, `state`, `platform`, `allow_root`, mounted `/refs/*`, and active/recent job IDs) |
| `sandbox_exec` | Start `argv` inside the active sandbox (`local`/`podman`/`qemu`/`ssh`) as a background job with explicit `run_as` (`"user"` or `"root"`; `"root"` requires `allow_root = true` on `podman`/`qemu` and is never auto-approved, rendered as `sandbox_exec[root]` vs `sandbox_exec[user]`), relative `cwd`, `timeout_sec` default 120 / max 3600, `wait_sec` default 5 / max 20 for quick completion; captures up to 2 MiB per stream, returning small outputs inline and large outputs as a compact head/tail preview with a UUID `output_id` persisted for `sandbox_job_output` |
| `sandbox_job_status` | Poll a background `sandbox_exec` job by `job_id`: state, elapsed time, exit code, `timed_out`/`truncated` flags, and inline output or head/tail preview + `output_id` (no additional approval needed for polling) |
| `sandbox_job_output` | Read a bounded line range (`start_line`/`max_lines`), trailing lines (`tail_lines`), or case-insensitive substring/regex match (`query`, `is_regex`, `context_lines` up to 20) from stored `stdout`/`stderr` of a large `sandbox_exec` job by `output_id` or recent `job_id` |
| `sandbox_job_cancel` | Cancel a running background `sandbox_exec` job by `job_id` (kills the host process and recreates owned Podman containers or QEMU VMs to clean up orphaned children; no additional approval needed) |
