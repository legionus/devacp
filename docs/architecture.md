# Architecture

`devacp` is a single foreground process that acts as a cockpit for ACP coding
agents. This document describes the runtime topology and module layout; the
mandatory engineering rules (tests, `unsafe`, DCO) live in
[Contributing](contributing.md), and user-facing configuration lives in
[Configuration](configuration.md).

## Isolation Model

The working formula is three orthogonal layers that never leak into each other:

> **Primary repository (`repo`) + read-only reference trees (`refs`)**
> × **Reproducible build environment (`env`)**
> × **Any isolated ACP agent (`agent`)**

```text
  HOST (vim, git diff, GPG/SSH keys; agents have no access to them)
  ┌─────────────────────────────────────────────────────────────────────────┐
  │  devacp (foreground TUI — lives while open; closed = everything down)   │
  │   • Single chat + embedded Markdown + permissions + git checkpoints     │
  │   • SQLite history, FTS5 search, and repo memories (src/sessions.rs)    │
  │   • Embedded MCP server (repo + refs + gated edits + sandbox_exec jobs) │
  └──────────────────┬───────────────────────────────────┬──────────────────┘
                     │ ACP (stdio)                       │ podman / qemu / ssh
                     ▼                                   ▼
  ┌──────────────────────────────────┐   ┌──────────────────────────────────┐
  │ Agent container (`podman --rm`)  │   │ Build sandboxes (preset files)                           │
  │ • One generic image per agent    │   │ • Clean toolchain                │
  │   (agy, opencode, codex, ...)    │   │ • Repo/worktree bind-mounted     │
  │ • Only the agent's auth dirs     │   │ • Optional refs (RO: /refs)      │
  │ • NO sources and NO keys         │   │ • NO agents and NO auth tokens   │
  │ • Network only to LLM APIs       │   │ • Can run --network=none         │
  └──────────────────────────────────┘   └──────────────────────────────────┘
```

Key invariants:

- **No background daemon:** the lifecycle of the embedded MCP server, the agent
  process/container, and the build environment is bound to the foreground
  `devacp` process and shuts down cleanly on exit or `SIGINT`/`SIGTERM`.
- **Agents never see the source tree directly:** containerized and remote
  agents get an empty `--tmpfs` over their working directory and reach the
  repository exclusively through token-efficient MCP tools (`repo_overview`,
  `repo_symbols`, `repo_read_context`, `repo_search`, ...), so they cannot burn
  tokens on `grep | sed | head` loops against a mounted tree.
- **Untrusted-agent threat model:** every agent is treated as an untrusted
  client — path/symlink containment via `canonicalize`, `.git/` isolation,
  argument-injection defense (no `sh -c`, validated revisions), terminal
  escape/BiDi sanitization (`src/sanitize.rs`), bounded I/O (`src/io_util.rs`),
  `#![forbid(unsafe_code)]`, and never auto-approving permissions in code. See
  [Contributing](contributing.md) for the full checklist.

## MCP transports

The embedded `devacp-repo` MCP server is attached to every agent session:

- **Streamable HTTP** (`src/mcp/http.rs`) — used when the agent advertises
  `mcpCapabilities.http == true`. The listener binds an ephemeral port and is
  protected by an ephemeral 256-bit Bearer token (constant-time check), a
  `Host` allowlist, `Origin` rejection, and a request body size limit. Podman
  agents reach it via `host.containers.internal`, SSH agents via automatic
  `ssh -R` loopback forwarding; no fixed TCP ports are opened on the host.
- **stdio** (`devacp mcp-serve`) — fallback for host agents without HTTP MCP
  support (such as `agy`). `stdout` is reserved strictly for JSON-RPC 2.0
  frames; all logging goes to `stderr` or `--log-file`.

## Build environments and background jobs

Sandbox presets are defined with `sandbox <name> { ... }` blocks (typically
sourced via `source "sandboxes/*.rc"`) driven
by `local`, `podman`, `qemu`, or `ssh` drivers (`src/sandbox/`). When MCP runs in
`edit` mode, the configured sandbox starts eagerly in the background on repo
attach or hot-swap (`Ctrl+S`), executing any configured `prepare`
steps (or building/reusing a cached `localhost/devacp-prepared:<hash>` Podman
image or `~/.cache/devacp/qemu/prepared-<hash>.qcow2` backing file when
`commit_changes = true`) while showing `starting` in the status bar;
in `readonly` mode it stays `idle`. Podman sandbox containers run with `--entrypoint ""` so images with their own `ENTRYPOINT`
still receive `sleep infinity` as the container command, and are watched by a
detached `podman wait` child: when the container dies (OOM, manual removal,
podman restart), the watcher flips the shared running flag immediately — the
status bar goes idle at once — and the next exec transparently recreates the
container. External (`container = "..."`) containers are not owned by devacp;
their liveness is checked with a cheap `podman inspect` before each exec.
QEMU sandboxes share the workspace, optional `build_dir`/`cache_dirs`, and
`mount_in_sandbox` references over `virtiofsd` (`--sandbox namespace --seccomp kill`,
adding `--readonly` when read-only), provision a pure-Rust ISO 9660 `NoCloud`
seed (`src/sandbox/iso9660.rs`), and execute commands over ephemeral loopback
SSH against a copy-on-write `qcow2` overlay.

Approved `sandbox_exec` calls run as detached background jobs
(`src/sandbox/jobs.rs`, at most 4 concurrent) and return a `job_id` immediately;
the agent polls `sandbox_job_status` for state, exit code, and bounded (64 KiB),
sanitized output, or aborts a running job via `sandbox_job_cancel` (which also
recreates owned Podman containers and QEMU VMs so orphaned child processes are
cleaned up).
This keeps long compilations from holding the sandbox session mutex and lets
the TUI show live sandbox state while a build runs.

## Module map

| Path | Responsibility |
|---|---|
| `src/lib.rs` | Shared library crate exporting `io_util`, `sanitize`, and `validate` |
| `src/main.rs` | CLI parsing, subcommands (`new`, `mcp-serve`, `check`, `sessions`, `memory`, `ws`), signal handling |
| `src/bin/devacp_provider_ollama.rs`, `src/provider_ollama/` | Companion native Ollama ACP v1 provider (`provider-ollama` feature) bridging stdio ACP and HTTP MCP to Ollama `/api/*` |
| `src/config.rs` | `devacprc` loading, `agent`/`sandbox`/`project` validation, `ref`, `mcp` |
| `src/rc/` | Mutt-style lexer, parser (with glob `source` and named blocks), typed option registry, internal `%`-commands, `SlashCommandTable`, built-in `default.rc` |
| `src/keybindings.rs` | Context-aware `KeyMap` (`chat`, `transcript`, `index`, `memories`, `global`) and `ChordMatcher` |
| `src/repo.rs` | `RepoContext`: repository discovery, safe path resolution, `.git/` isolation, git helpers |
| `src/refs.rs` | Read-only reference repository registry (`ref add`, `--ref`) |
| `src/sandbox/` | Build sandbox drivers (`local`, `podman`, `qemu`, `ssh`), pure-Rust ISO 9660 seed builder, session lifecycle, container watcher, background job registry |
| `src/acp/` | ACP client, agent launcher (host/podman/ssh/ollama), protocol types |
| `src/mcp/` | Embedded MCP server: HTTP transport, stdio serve, tool registry, edit tools, approval gate, symbol extraction |
| `src/sessions.rs` | SQLite session store, FTS5 search, repo memories, replay context, workspace hints, handoff briefs |
| `src/checkpoint.rs` | Git `write-tree` working-tree checkpoints and conflict-aware rollback |
| `src/tui/` | Ratatui cockpit: chat view, sessions index, Markdown renderer, runner (agent event loop), modals |
| `src/status_bar.rs` | tmux-style status bar template engine (`chat_format` / `index_format`) |
| `src/sanitize.rs`, `src/io_util.rs`, `src/validate.rs` | Terminal sanitization, bounded I/O helpers, input validation shared across modules |