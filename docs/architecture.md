# Architecture

`devacp` is a single foreground process acting as a TUI cockpit for ACP coding agents. Per-module ownership lives in [Module Map](module-map.md); mandatory rules live in [AGENTS.md](../AGENTS.md) and [Contributing](contributing.md).

## Isolation Model

Three orthogonal layers never leak into each other:

> **Primary repository (`repo`) + read-only reference trees (`refs`)** × **Build sandbox (`env`)** × **Isolated ACP agent (`agent`)**

```text
  HOST (editor, git diff, GPG/SSH keys; agents have no access)
  ┌─────────────────────────────────────────────────────────────────────────┐
  │  devacp (foreground TUI — lives while open; closed = everything down)   │
  │   • Chat, Markdown renderer, permissions, git checkpoints               │
  │   • SQLite history, FTS5 search, repo memories (src/sessions/)          │
  │   • Embedded MCP server (repo + refs + gated edits + sandbox jobs)      │
  └──────────────────┬───────────────────────────────────┬──────────────────┘
                     │ ACP (stdio)                       │ local / podman / qemu / ssh
                     ▼                                   ▼
  ┌──────────────────────────────────┐   ┌──────────────────────────────────┐
  │ Agent container (`podman --rm`)  │   │ Build sandbox                    │
  │ • Generic image per agent        │   │ • Clean toolchain                │
  │ • Only agent auth dirs mounted   │   │ • Repo/worktree at /work         │
  │   (skill-dirs masked via tmpfs)  │   │ • Optional refs at /refs (RO)    │
  │ • NO source tree, NO host keys   │   │ • Optional skills at /skills (RO)│
  │ • Network: host (default) or     │   │ • NO agents, NO auth tokens      │
  │   bridge (isolated)              │   │ • network=none by default        │
  └──────────────────────────────────┘   └──────────────────────────────────┘
```

Key invariants:

- **No background daemon:** MCP server, agent process/container, and build sandbox live and shut down with the foreground `devacp` process (`SIGINT`/`SIGTERM`).
- **No source tree in agent runtime:** Podman and SSH agents get an empty `--tmpfs` over their working directory (Podman) and access files exclusively through token-efficient MCP tools.
- **Untrusted-agent threat model:** Path/symlink containment, `.git/` isolation, argument-injection defense, terminal escape/BiDi sanitization (`src/sanitize.rs`), bounded I/O (`src/io_util.rs`), `#![forbid(unsafe_code)]`, and no auto-approved permissions in code.

## MCP Transports

| Transport | When Used | Endpoint & Hardening |
| --- | --- | --- |
| Streamable HTTP (`src/mcp/http.rs`) | Agent advertises `mcpCapabilities.http == true` | Ephemeral port, UUID v4 (`122`-bit entropy) Bearer token (constant-time check), `Host` allowlist, `Origin` rejected (`403`), `4 MiB` body cap. Default `network = "host"` binds `127.0.0.1`; `network = "bridge"` binds `0.0.0.0:0` and advertises `host.containers.internal:{port}/mcp`; SSH uses `ssh -R` loopback forwarding. |
| `stdio` (`devacp mcp-serve`) | Host agent without HTTP MCP support | `stdout` reserved strictly for JSON-RPC 2.0 frames; logs go to `stderr` or `--log-file`. |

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
