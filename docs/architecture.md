# Architecture

`devacp` is a single foreground process acting as a TUI cockpit for ACP coding agents. Per-module ownership lives in [Module Map](module-map.md); mandatory rules live in [AGENTS.md](../AGENTS.md) and [Contributing](contributing.md).

## Isolation Model

Three orthogonal layers never leak into each other:

> **Primary repository (`repo`) + read-only reference trees (`refs`)** × **Build sandbox (`env`)** × **Isolated ACP agent (`agent`)**

```text
  ┌───────────────────────────────────────────────────────────────────────┐
  │  devacp (foreground TUI — lives while open; closed = everything down) │
  │   • Chat, Markdown renderer, permissions, git checkpoints             │
  │   • SQLite history, FTS5 search, repo memories (src/sessions/)        │
  │   • MCP server (repo + refs + gated edits + sandbox jobs)             │
  └─┬─────────────────────────────────────────────────────────────────────┘
    │ ACP (stdio)
    ├──►┌──────────────────────────────────┐
    │   │ Agent container (`podman --rm`)  │
    │   │ • Generic image per agent        │
    │   │ • Only agent auth dirs mounted   │
    │   │   (skill-dirs masked via tmpfs)  │
    │   │ • NO source tree, NO host keys   │
    │   │ • Network: host (default) or     │
    │   │   bridge (isolated)              │
    │   └──────────────────────────────────┘
    │
    │ NDJSON stdio (mandatory)
    │──►┌──────────────────────────────────┐
    │   │ MCP worker container (Podman)    │
    │   │ • Read-only repo_* / skill tools │
    │   │ • network=none, read-only FS     │
    │   │ • Fail-closed (no host fallback) │
    │   │ • writes & exec stay behind gate │
    │   └──────────────────────────────────┘
    │
    │ podman / qemu / ssh
    └──►┌──────────────────────────────────┐
        │ Build sandbox                    │
        │ • Clean toolchain                │
        │ • Repo/worktree at /work         │
        │ • Optional refs at /refs (RO)    │
        │ • Optional skills at /skills (RO)│
        │ • NO agents, NO auth tokens      │
        │ • network=none by default        │
        └──────────────────────────────────┘
```

Key invariants:

- **No background daemon:** MCP server, agent process/container, and build sandbox live and shut down with the foreground `devacp` process (`SIGINT`/`SIGTERM`).
- **Isolated read-only MCP tools (mandatory Podman):** unattended read-only tools (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`, `skill`) always run inside a dedicated `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman worker container (fail-closed, no host fallback; see [MCP Server & Tools](mcp.md#isolated-read-only-worker-mandatory-podman)). Mutating tools and sandbox jobs stay behind TUI approval.
- **No source tree in agent runtime:** Podman and SSH agents get an empty `--tmpfs` over their working directory (Podman) and access files exclusively through token-efficient MCP tools.
- **Untrusted-agent threat model:** Path/symlink containment, `.git/` isolation, argument-injection defense, terminal escape/BiDi sanitization (`src/sanitize.rs`), bounded I/O (`src/io_util.rs`), `#![forbid(unsafe_code)]`, and no auto-approved permissions in code.

## MCP Transports

| Transport | When Used | Endpoint & Hardening |
| --- | --- | --- |
| Streamable HTTP (`src/mcp/http.rs`) | Agent advertises `mcpCapabilities.http == true` | Ephemeral port, UUID v4 (`122`-bit entropy) Bearer token (constant-time check), `Host` allowlist, `Origin` rejected (`403`), `4 MiB` body cap. Default `network = "host"` binds `127.0.0.1`; `network = "bridge"` binds `0.0.0.0:0` and advertises `host.containers.internal:{port}/mcp`; SSH uses `ssh -R` loopback forwarding. |
| `stdio` (`devacp mcp-serve`) | Host agent without HTTP MCP support | `stdout` reserved strictly for JSON-RPC 2.0 frames; logs go to `stderr` or `--log-file`. |

### Isolated MCP Worker (Mandatory Podman)

Mandatory containment for the unattended read-only tool surface: those calls (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`, `skill`) are always proxied over bounded NDJSON stdio into a dedicated container running `devacp mcp-serve --worker`:

```text
  devacp (host TUI) ── NDJSON stdio ──► MCP worker container (`podman --rm -i`)
                                          • --network=none --read-only --read-only-tmpfs=false
                                          • --cap-drop=ALL --security-opt=no-new-privileges
                                          • --security-opt=proc-opts=subset=pid --security-opt=mask=/sys
                                          • --pids-limit=64; bounded tmpfs /tmp; no host keys
                                          • mounts only devacp binary + repo/refs/skills (all :ro)
```

Startup is fail-closed: if `podman` is missing, the worker image cannot be built or started, or the startup `git` readiness check fails, MCP startup returns an error instead of falling back to in-process host execution. Configure an optional prebuilt image with `mcp_isolate_image`. Only the read-only surface runs in this `:ro` worker. In `edit` mode, `repo_edit` runs in a **separate** `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman container (`devacp mcp-serve --edit-worker`) mounting only the `devacp` binary (`:ro`) and `/work:rw`, with no `/tmp` tmpfs and `/work/.git` masked behind an empty read-only `tmpfs` (or `/dev/null:ro` for linked worktrees, rejecting symlinked `.git`); `prepare` runs before the TUI approval prompt, the host captures the git checkpoint on approval, and `apply` runs inside the edit worker. Both workers are supervised via `ProcessWatcher` and `PodmanContainerWatcher` with automatic restart under `RestartBudget` (2 restarts per 30s window); an interrupted in-flight `apply` is never replayed automatically. `git_commit`, `sandbox_exec`, and `sandbox_job` stay behind per-action TUI approval.

Full protocol, output format, tool table, and loop-guard details: [MCP Server & Tools](mcp.md).

## Message & Tool Flow

```text
  agent ── ACP ──────────► src/acp/ (client, v1/v2 wire, elicitation)
                        ─► src/tui/runner/ (event loop, approvals, loop guard)
                        ─► src/tui/ (transcript cache, Markdown, render pipeline)

  agent ── MCP call ─────► src/mcp/tools/ (dispatcher)
                        ─► src/sessions/ (persist + FTS5 + job outputs)
                        ─► src/tool_display.rs ──► src/tui/ structured rendering
```

`src/tool_display.rs` decouples MCP tool results from the TUI: tools emit structured display payloads (diffs, tables, truncation badges) rather than forcing the UI to parse LLM text.

## Build Sandboxes & Background Jobs

Sandbox presets (`local`, `podman`, `qemu`, `ssh`) start eagerly in the background in `edit` mode on repo attach or `:sandbox-popup` hot-swap (`starting` → `active` → `idle`/`error`). Approved executions run as detached background jobs (`src/sandbox/jobs.rs`, max 4 concurrent) so long builds never block polling or TUI updates; large outputs spill to `$XDG_STATE_HOME/devacp/job-outputs/` for paged/regex reads.

User `:shell --root` / `devacp sandbox shell --root` is always available independently of `allow_root`, which only gates agent root commands.

See [Sandboxes](sandboxes.md) for drivers, `prepare` caching, QEMU Linux/FreeBSD/cross-arch details, and `sandbox-allow` rules, and [Agents](agents.md) for agent runtimes and image builds.
