# Architecture

`devacp` is a single foreground process that acts as a cockpit for ACP coding
agents. This document describes the runtime topology; the per-module layout is
tabulated in the [Module Map](module-map.md), the mandatory engineering rules
(tests, `unsafe`, DCO) live in [Contributing](contributing.md), and the
user-facing surface in [Configuration](configuration.md),
[Status Bar](status-bar.md), and [Theme](theme.md).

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
  │   • SQLite history, FTS5 search, and repo memories (src/sessions/)      │
  │   • Embedded MCP server (repo + refs + gated edits + sandbox_exec jobs) │
  └──────────────────┬───────────────────────────────────┬──────────────────┘
                     │ ACP (stdio)                       │ podman / qemu / ssh
                     ▼                                   ▼
  ┌──────────────────────────────────┐   ┌──────────────────────────────────┐
  │ Agent container (`podman --rm`)  │   │ Build sandboxes (preset files)   │
  │ • One generic image per agent    │   │ • Clean toolchain                │
  │   (agy, opencode, codex, ...)    │   │ • Repo/worktree bind-mounted     │
  │ • Only the agent's auth dirs     │   │ • Optional refs (RO: /refs)      │
  │   (skill-dirs masked via tmpfs)  │   │ • Optional skills (RO: /skills)  │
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

## Message flow

Every agent turn follows the same pipeline:

```text
agent ── ACP ──────────────> src/acp/ (client, wire framing)
                          ─> src/tui/runner/ (agent event loop: permission
                             prompts, loop-guard accounting)
                          ─> src/tui/ (transcript cache, Markdown renderer,
                             render pipeline → terminal frames)
agent ── MCP tool call ────> src/mcp/tools/ (dispatcher) → src/sessions/
                             (persist + FTS5 index) → src/tool_display.rs →
                             src/tui/ structured rendering
```

`src/tool_display.rs` is the seam between the MCP tool results and the TUI:
tools emit structured display payloads (diff previews, tables, truncation
metadata) that the TUI renders uniformly instead of reverse-parsing LLM text.

## Build environments and background jobs

Sandbox presets are defined with `sandbox <name> { ... }` blocks (typically
sourced via `source "sandboxes/*.rc"`) driven by `local`, `podman`, `qemu`, or
`ssh` drivers (`src/sandbox/`). When MCP runs in `edit` mode, the configured
sandbox starts eagerly in the background on repo attach or hot-swap (`Ctrl+S`),
executing any configured `prepare <root|user>` steps (or building/reusing a cached
`localhost/devacp-prepared:<hash>` Podman image or
`~/.cache/devacp/qemu/prepared-<hash>.qcow2` backing file when `commit_changes =
true`) while showing `starting` in the status bar; in `readonly` mode it stays
`idle`. Podman sandbox containers run with `--entrypoint ""` so images with
their own `ENTRYPOINT` still receive `sleep infinity` as the container command,
and are watched by a detached `podman wait` child: when the container dies (OOM,
manual removal, podman restart), the watcher flips the shared running flag
immediately — the status bar goes idle at once — and the next exec transparently
recreates the container. External (`container = "..."`) containers are not owned
by devacp; their liveness is checked with a cheap `podman inspect` before each
exec.  QEMU sandboxes support Linux (`cloud-init`) and FreeBSD 15+
(`BASIC-CLOUDINIT` / `nuageinit`) guests on Linux (`kvm`/`tcg`) and macOS
(`hvf`/`tcg`) hosts. Host shares use `virtiofsd` (`--sandbox namespace
--seccomp kill`, adding `--readonly` when read-only) on Linux host + Linux
guest, or QEMU's built-in `9p` (`virtio-9p-pci`, `security_model=none`,
`readonly=on` when read-only) on macOS hosts and FreeBSD guests (`p9fs`). They
provision a pure-Rust ISO 9660 `NoCloud` seed (`src/sandbox/iso9660.rs`,
lowercase `cidata`) with separate ephemeral `ssh_user` and `root` SSH keys
(`allow_root` gates agent `run_as="root"` calls, never user `/shell --root` or
`devacp sandbox shell --root`), and execute commands over ephemeral loopback SSH
against a copy-on-write `qcow2` overlay.

Approved `sandbox_exec` calls (requiring explicit `run_as: "user" | "root"`,
displayed as `sandbox_exec[user]` / `sandbox_exec[root]`, with `root` never
auto-approved) run as detached background jobs
(`src/sandbox/jobs.rs`, at most 4 concurrent) and return a `job_id` immediately;
the agent polls `sandbox_job_status` for state, exit code, and sanitized output
(up to 2 MiB captured per stream; small outputs return inline while large
outputs return a compact head/tail preview with a UUID `output_id` stored under
`$XDG_STATE_HOME/devacp/job-outputs/` and tracked in SQLite for
`sandbox_job_output`), or aborts a running job via `sandbox_job_cancel` (which also
recreates owned Podman containers and QEMU VMs so orphaned child processes are
cleaned up).
This keeps long compilations from holding the sandbox session mutex and lets
the TUI show live sandbox state while a build runs.

## Module map

The per-module responsibility table lives in [Module Map](module-map.md).
