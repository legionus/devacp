# Architecture

`devacp` is a single foreground process acting as a TUI cockpit for ACP coding agents, brokering all repository, git, and sandbox access through isolated boundaries. Per-module ownership lives in [Module Map](module-map.md); mandatory rules live in [AGENTS.md](../AGENTS.md) and [Contributing](contributing.md).

## 1. Isolation Model & Runtime Topology

Three orthogonal concerns never leak directly into each other:

> **Primary repository (`repo`) + read-only refs (`refs`)** × **Build sandbox (`sandbox`)** × **Isolated ACP agent (`agent`)**

The host `devacp` process is the sole trusted broker connecting four isolated runtime planes:

```text
  ┌──────────────────────────────────────────────────────────────────────────┐
  │ devacp (trusted foreground host process)                                 │
  │ • TUI, Markdown renderer, approval gates, git write-tree checkpoints     │
  │ • SQLite history, FTS5 search, repo memory (src/sessions/)               │
  │ • Embedded MCP HTTP server + Process/Podman watchers (RestartBudget)     │
  └──────────────────┬──────────────┬──┬──────────────┬──────────────────────┘
     ACP (stdio)     │              │  │              │ NDJSON stdio
     MCP (HTTP+token)│              │  │              │ (mandatory Podman)
                     ▼              │  │              ▼
  ┌───────────────────────────────┐ │  │ ┌───────────────────────────────────┐
  │ Agent Runtime                 │ │  │ │ MCP Read-Only Worker (--worker)   │
  │ (podman / ssh / ollama)       │ │  │ │ • repo_* & skill (fail-closed)    │
  │ • Podman: --rm --cap-drop=ALL │ │  │ │ • net=none, RO, ro-tmpfs=false    │
  │   --security-opt=no-new-privs │ │  │ │ • cap-drop=ALL, no-new-privs      │
  │ • Empty tmpfs over repo root  │ │  │ │ • proc-opts=subset=pid, mask=/sys │
  │ • Auth dirs only (skill-dirs  │ │  │ │ • pids=64; bounded /tmp tmpfs     │
  │   masked via RO tmpfs)        │ │  │ │ • devacp, /work, /refs, /skills,  │
  │ • Network: host or bridge     │ │  │ │   worktree .git (all :ro)         │
  └───────────────────────────────┘ │  │ └───────────────────────────────────┘
                                    │  │
     ┌──────────────────────────────┘  └──────────────┐
     │ podman / qemu / ssh                            │ NDJSON stdio
     │ (edit mode, approval-gated)                    │ (edit mode only)
     ▼                                                ▼
  ┌───────────────────────────────┐      ┌───────────────────────────────────┐
  │ Build Sandbox                 │      │ MCP Edit Worker (--edit-worker)   │
  │ • Clean toolchain             │      │ • repo_edit (prepare / apply)     │
  │ • /work + optional /refs:ro   │      │ • Same kernel/container hardening │
  │   and /skills:ro              │      │ • NO /tmp tmpfs, NO HOME=/tmp     │
  │ • Podman / QEMU:              │      │ • devacp (:ro) + /work (:rw)      │
  │   protect_git = ro (default)  │      │ • /work/.git masked (RO empty     │
  │ • net=none default, NO tokens │      │   tmpfs or /dev/null:ro; no sym.) │
  └───────────────────────────────┘      └───────────────────────────────────┘
```

### Privilege Separation Matrix

| Component | Repo Access | `.git` Access | Network | Host Keys / Auth | Role |
| --- | --- | --- | --- | --- | --- |
| `devacp` (host) | Broker only (git meta, checkpoints, `git_commit`) | Read/write (hooks disabled for read-only git calls) | Loopback / bridge MCP listener | Manages config & SQLite store | TUI, approvals, supervision, MCP routing |
| Agent Runtime | None (empty `--tmpfs` on Podman) | None | `host` (default) or `bridge` (isolated) | Preset `dirs` only (`skill-dirs` masked) | Runs ACP coding agent CLI/model |
| MCP RO Worker | `/work:ro`, `/refs/<name>:ro`, `/skills:ro` | Read-only (incl. worktree common `.git:ro`) | `none` | None (`HOME=/tmp`) | Unattended `repo_*` and `skill` tools |
| MCP Edit Worker | `/work:rw` (`edit` mode only) | Masked (empty RO `tmpfs` or `/dev/null:ro`) | `none` | None | `repo_edit` `prepare` & `apply` only |
| Build Sandbox | `/work` (`rw` or `ro`), optional `/refs:ro` & `/skills:ro` | `ro` default on owned Podman & QEMU (`protect_git`) | `none` default | None (no agent tokens) | Builds, tests, user `:shell` |

## 2. Security & Lifecycle Invariants

- **Foreground-only lifecycle:** There is no background daemon. The MCP server, agent process/container, MCP workers, and build sandbox shut down with the foreground `devacp` process (`SIGINT`/`SIGTERM`).
- **Untrusted-agent threat model:** Every agent is treated as an untrusted client. `devacp` enforces path/symlink containment (`cap-std`), argument-injection defenses, ANSI/BiDi sanitization (`src/sanitize.rs`), bounded I/O (`src/io_util.rs`), `#![forbid(unsafe_code)]`, and never auto-approves permission prompts in code.
- **Fail-closed MCP isolation:** Read-only repository, git, and skill tools never fall back to in-process host execution if Podman or the worker image is unavailable or fails its startup `git` readiness check.
- **Defense-in-depth on `.git/`:** `.git/`, `.ssh/`, and `.gnupg/` are blocked by `cap-std` containment across MCP tools; the edit worker additionally masks `/work/.git` at the mount level (rejecting symlinked `.git`); owned Podman and QEMU build sandboxes default to `protect_git = ro` (guest-side overmount verified at boot on QEMU) so unprivileged builds cannot plant host-executed git hooks or config.

## 3. Isolated MCP Workers & Approval Pipeline

### Read-Only Worker (`devacp-mcp-worker --worker`)

All unattended read-only tools (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`, `skill`) are always proxied over bounded NDJSON stdio into a dedicated standalone static `devacp-mcp-worker --worker` Podman container:

- **Hardening flags:** `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` plus a bounded `/tmp:rw,noexec,nosuid,size=16m` tmpfs (used for temporary `GIT_INDEX_FILE` operations).
- **Mounts:** only the standalone static `devacp-mcp-worker` binary (`:ro` at `/usr/local/bin/devacp-mcp-worker`), `/work:ro`, `/refs/<name>:ro`, `/skills:ro`, and (for linked worktrees) the common `.git:ro` directory — never `$HOME`, `~/.ssh`, `~/.gnupg`, or network access.
- **Worker image:** when `mcp_isolate_image` is unset, `devacp` auto-builds and caches `localhost/devacp-mcp-worker:<hash>` from `docker.io/library/alpine:latest` with `apk add --no-cache git` (or a custom `<containerfiles_dir>/Containerfile.mcp-worker`). Because `devacp-mcp-worker` is built statically against `musl` without SQLite/TUI/HTTP dependencies, it runs cleanly on Alpine regardless of host `glibc` or system `libsqlite3.so`. Startup verifies `git` readiness on `/work` before serving calls.

### Edit Worker (`devacp-mcp-worker --edit-worker`, `edit` mode)

In `edit` mode, `repo_edit` runs in a **separate** Podman container (`devacp-mcp-worker --edit-worker`) so read-only tools retain their kernel-level `:ro` mount:

- **Hardening flags:** identical to the read-only worker (`--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64`), **without** a `/tmp` tmpfs or `HOME=/tmp` (atomic temp files are created directly inside `/work`).
- **Mounts:** only the `devacp-mcp-worker` binary (`:ro`) and `/work:rw`. `/work/.git` is masked behind an empty read-only `tmpfs` (or `/dev/null:ro` for linked worktrees), rejecting symlinked `.git`, so the edit worker can neither read nor modify repository metadata.

```text
  repo_edit call
    │
    ▼
  1. prepare  ──► MCP Edit Worker validates paths & computes diff preview
    │
    ▼
  2. approve  ──► Host TUI prompts user (never auto-approved in code)
    │
    ▼
  3. snapshot ──► Host records git write-tree checkpoint (first edit/turn)
    │
    ▼
  4. apply    ──► MCP Edit Worker performs atomic write inside /work:rw
```

### Host-Side Tools & Supervision

- **Host-side state & gated tools:** `memory`/`session` (SQLite), `git_commit`, `sandbox_exec`, and `sandbox_job` stay on the host. Mutating operations and `sandbox_exec` remain behind per-action TUI approval (`run_as="root"` is never auto-approved).
- **Supervision & crash recovery:** Both workers are monitored via `ProcessWatcher` and `PodmanContainerWatcher` with automatic restart under `RestartBudget` (up to 2 restarts per 30s window). Idempotent calls (`repo_*`, `skill`, `prepare`) retry once after restart; an interrupted in-flight `apply` returns an error without replaying so mutations are never applied twice.

Full protocol, output format, tool table, and loop-guard details: [MCP Server & Tools](mcp.md#isolated-read-only-worker-mandatory-podman).

## 4. Transports & Request Flows

### MCP Transports

| Transport | When Used | Endpoint & Hardening |
| --- | --- | --- |
| Streamable HTTP (`src/mcp/http.rs`) | Default for agent runtimes (`mcpCapabilities.http == true`) | Ephemeral port, UUID v4 (`122`-bit entropy) Bearer token (constant-time check), `Host` allowlist, `Origin` rejected (`403`), `4 MiB` body cap. `network = "host"` binds `127.0.0.1`; `network = "bridge"` binds `0.0.0.0:0` and advertises `host.containers.internal:{port}/mcp`; SSH uses `ssh -R` loopback forwarding. |
| `stdio` (`devacp mcp-serve`) | Standalone MCP server CLI mode | `stdout` reserved strictly for JSON-RPC 2.0 frames; logs go to `stderr` or `--log-file`. |

### End-to-End Request Flow

```text
  ACP event path:
    agent ── ACP (stdio) ──► src/acp/ (client, v1/v2 wire, elicitation)
                          ─► src/tui/runner/ (event loop, approvals, guard)
                          ─► src/tui/ (transcript cache, Markdown, render)

  MCP tool path:
    agent ── HTTP/Bearer ──► src/mcp/http.rs ──► src/mcp/tools/ (dispatcher)
                                                  ├─► RO Worker (--worker)
                                                  ├─► Approval + Edit Worker
                                                  ├─► SQLite (src/sessions/)
                                                  └─► Build Sandbox
                                                        │
                                                        ▼
                                            src/tool_display.rs ─► src/tui/
```

`src/tool_display.rs` decouples MCP tool results from the TUI: tools emit structured display payloads (diffs, tables, truncation badges) rather than forcing the UI to parse LLM text.

## 5. Build Sandboxes & Background Jobs

- **Drivers:** `podman`, `qemu` (Linux/FreeBSD cross-arch), and `ssh`.
- **Lifecycle:** Presets start eagerly in the background in `edit` mode on repo attach or `:sandbox-popup` hot-swap (`starting` → `active` → `idle`/`error`).
- **Background jobs:** Approved executions run as detached background jobs (`src/sandbox/jobs.rs`, max 4 concurrent) so long builds never block polling or TUI updates. Large outputs spill to `$XDG_STATE_HOME/devacp/job-outputs/` for paged or regex reads.
- **Root access:** User `:shell --root` / `devacp sandbox shell --root` is always available independently of `allow_root`, which only gates agent root commands.

See [Sandboxes](sandboxes.md) for drivers, `prepare` caching, QEMU details, and `sandbox-allow` rules, and [Agents](agents.md) for agent runtimes and image builds.
