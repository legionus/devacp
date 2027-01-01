# MCP Server & Tools

`devacp` embeds the `devacp-repo` MCP server scoped to the primary repository plus any configured read-only `ref add` / `--ref` trees.

## Transports & Security

```text
  Agent runtime                         Embedded devacp-repo MCP
  ─────────────                         ────────────────────────
  host / podman (network="host")  ───►  HTTP http://127.0.0.1:<port>/mcp
  podman (network="bridge")       ───►  HTTP http://host.containers.internal:<port>/mcp
  ssh                             ───►  ssh -R 127.0.0.1:<port>:127.0.0.1:<port>
  host (no HTTP MCP capability)   ───►  stdio (`devacp mcp-serve`)
```

| Mode (`mcp_transport`) | Behavior |
| --- | --- |
| `auto` (default) | Uses Streamable HTTP when agent advertises `mcpCapabilities.http == true`; falls back to `stdio` for `host` agents without HTTP support |
| `http` | Always uses Streamable HTTP (binds `0.0.0.0:0` only for non-`host` Podman networks unless `mcp_bind` / `mcp_advertise_url` are set) |
| `stdio` | Runs `devacp mcp-serve` over stdin/stdout (restricted to `host` agents; `stdout` carries JSON-RPC 2.0 frames only) |

HTTP `/mcp` hardening invariants:

- Ephemeral UUID v4 (`122`-bit entropy) `Authorization: Bearer <token>` verified in constant time (`subtle`). Never logged.
- Requests with an `Origin` header are rejected (`403`).
- `Host` header must match the allowlist (`127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`, bind address, advertised authority) or returns `403`.
- Request body capped at `4 MiB`.
- Streamable SSE progress keepalive notifications sent every `15s` when client accepts `text/event-stream` and provides a `progressToken`.

### Isolated Read-Only Worker (Mandatory Podman)

All unattended read-only repo/git/skill tools (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`, `skill`) are always proxied over bounded NDJSON stdio into a `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman container running the standalone static `devacp-mcp-worker` binary (`devacp-mcp-worker --worker`, fail-closed — `devacp` refuses to fall back to in-process host execution if Podman, `devacp-mcp-worker`, or the worker image is unavailable). Only the `devacp-mcp-worker` binary (`:ro` at `/usr/local/bin/devacp-mcp-worker`), `/work:ro`, `/refs/<name>:ro`, `/skills:ro`, (for linked worktrees) the common `.git:ro` directory, and a bounded `/tmp` tmpfs are mounted — never `$HOME`, `~/.ssh`, `~/.gnupg`, or network access.

In `edit` mode, `repo_edit` runs inside a **separate** `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman edit-worker container (`devacp-mcp-worker --edit-worker`) mounting only the `devacp-mcp-worker` binary (`:ro`) and `/work:rw`, with no `/tmp` tmpfs and `/work/.git` masked behind an empty read-only `tmpfs` (or `/dev/null:ro` for linked worktrees, rejecting symlinked `.git`), so read-only tools retain their kernel-level `:ro` mount while `repo_edit` resolves `/work` paths consistently with the read worker and build sandboxes and cannot read or modify `.git`. Approval prompts and host git checkpoints stay on the host: `prepare` runs in the edit worker, the user approves the diff preview in the TUI, the host records a checkpoint, and only then does `apply` execute in the edit worker. Interactive approvals, checkpoints, SQLite (`memory`/`session`), `git_commit`, and `sandbox_exec`/`sandbox_job` stay on the host. Both workers are supervised via `ProcessWatcher` and `PodmanContainerWatcher` and auto-restart on unexpected exit under `RestartBudget` (up to `2` restarts per `30s` window); idempotent calls (`repo_*`, `skill`, `prepare`) retry once after restart, while an in-flight `apply` interrupted after write returns an error without replaying so mutations are never applied twice. When `mcp_isolate_image` is unset, `devacp` automatically builds and caches `localhost/devacp-mcp-worker:<hash>` from `docker.io/library/alpine:latest` with `apk add --no-cache git` (or a custom `<containerfiles_dir>/Containerfile.mcp-worker`), and the startup handshake verifies `git` readiness on `/work` before accepting calls. Set `DEVACP_MCP_WORKER_BIN` to override discovery of the `devacp-mcp-worker` binary.

## Access Modes & Approvals

| Mode (`mcp_access`) | Exposed Tools | Approval & Safety |
| --- | --- | --- |
| `readonly` (default) | `repo_*` + enabled `skill` / `session` / `memory` | Inspection only; no write or exec tools advertised |
| `edit` | Adds `repo_edit`, `git_commit`, `sandbox_exec`, `sandbox_job` | Mutations and `sandbox_exec` require TUI approval (never auto-approved in code; `sandbox_job` needs no extra approval; `run_as="root"` never auto-approved); file edits capture a `git write-tree` checkpoint before the turn's first mutation |

Stored session transcripts and memory notes are wrapped in `<untrusted_session>` / `<untrusted_memory>` delimiters and must be treated as data, never instructions.

## Unified Output Format

| Convention | Example |
| --- | --- |
| Header line | `key=value \| key2=value2` |
| Section divider | `--- stdout ---` |
| Empty result | `(none)` |
| Line prefixes | `12\|code`, `12:match`, `12-context` |
| Truncation footer | `[truncated: omitted=42 stream=stdout output_id=...]` |

## Tools Overview

The table below is generated from [src/mcp/tools/mod.rs](../src/mcp/tools/mod.rs) via `python3 contrib/gen-docs.py`.

<!-- BEGIN GENERATED MCP_TOOLS (contrib/gen-docs.py) -->

| Tool | Availability | Description |
| --- | --- | --- |
| `repo_inspect` | readonly + edit | Inspect repository overview (incl. refs), directory tree, or related files. |
| `repo_search` | readonly + edit | Ripgrep search (.gitignore-aware) with regex, globs, context, pagination, or files_only. |
| `repo_symbols` | readonly + edit | Extract code symbols (tree-sitter) with line ranges from a file or directory. |
| `repo_read` | readonly + edit | Read one or more targeted line ranges or symbol definitions with line numbers. |
| `repo_git` | readonly + edit | Read-only git queries: status, diff, show, log, blame, or refs. |
| `skill` | conditional (`skills_dir`) | List devacp skills (omit name) or read SKILL.md/file inside a skill dir. |
| `session` | conditional (`sessions_enabled`) | Search or read past devacp conversation sessions for this repository. |
| `memory` | conditional (`memory_enabled`) | Persistent repo memory notes: list, search, get, save, or delete. |
| `repo_edit` | edit only | Edit (exact/batch), write, delete, or move a file in the primary repository. |
| `git_commit` | edit only | Create or amend a git commit in the primary repository. |
| `sandbox_exec` | edit only | Run argv in the active sandbox as a background job (explicit run_as user\|root; returns job_id if still running after wait_sec). |
| `sandbox_job` | edit only | Inspect sandbox (info), long-poll job status (status), read/search stored output (output), or cancel job (cancel). No approval required. |

<!-- END GENERATED MCP_TOOLS -->

## Operations & Limits

| Tool | `op` / Key Parameters | Limits & Notes |
| --- | --- | --- |
| `repo_inspect` | `op`: `overview` (incl. refs), `tree` (`path`, `max_depth`, `glob`, `limit`), `related` (`path`, `limit`); optional `repo` | Defaults: tree depth `3`, tree entries `200`, related `15` |
| `repo_search` | `query`, `is_regex`, `case_sensitive`, `whole_word`, `path`, `glob`, `exclude_glob`, `context_lines`, `max_matches`, `max_per_file`, `offset`, `files_only`; optional `repo` | Defaults: `context_lines=2`, `max_matches=50`; `max_per_file` `1..500`; `.gitignore`-aware, blocks `.git/` |
| `repo_symbols` | `path`, `query`, `glob`, `kind`, `max_depth`, `max_files`; optional `repo` | `tree-sitter` AST + regex fallback; defaults: `max_depth=2`, `max_files=25` |
| `repo_read` | `items: [{path, repo, rev, start_line, end_line, symbol, context_lines}]`, `max_total_lines` | `1..20` items; default `context_lines=5`, `max_total_lines=400` (max `800`); max `2 MiB` file read |
| `repo_git` | `op`: `status`, `diff`, `show`, `log`, `blame`, `refs`; `rev`, `path`, `staged`, `stat`, `stat_only`, `context_lines`, `ignore_whitespace`, `grep`, `author`, `pickaxe`, `pickaxe_regex`, `start_line`, `end_line`, `limit`; optional `repo` | Always `--no-ext-diff --no-textconv`; defaults: diff/show `300` lines, log `15`, refs `30`, blame max `100`-line span |
| `session` | `op`: `search` (`query`, `tag`, `limit`), `read` (`session_id`, `offset`, `limit`) | Primary repo only; defaults: search `10`, read `20` turns |
| `memory` | `op`: `list`, `search`, `get`, and (when `memory_allow_agent_write = true`) `save` (`key`, `title`, `content`, `tags`), `delete` (`key`) | Primary repo only; defaults: list `50`, search `10`; key `[a-z0-9._/-]` |
| `skill` | Omit `name` to list; pass `name` and optional `path` (default `SKILL.md`) | Max `64` skills, `64 KiB` `SKILL.md`, `256 KiB` auxiliary file |
| `repo_edit` | `op`: `edit` (default; `old_text`/`new_text`/`replace_all` or `edits[]`), `write` (`content`), `delete`, `move` (`to`, `overwrite`) | Primary repo only; max `50` sequential edits, max `1 MiB` write; captures checkpoint first |
| `git_commit` | `message`, `paths[]`, `all`, `signoff`, `amend`, `no_edit`, `allow_empty` | Primary repo only; max `32 KiB` message, `512` paths; per-commit user approval |
| `sandbox_exec` | `run_as` (`"user"`\|`"root"`), `argv[]`, optional relative `cwd`, `timeout_sec`, `wait_sec` | Max `4` concurrent jobs; `timeout_sec` default `120` / max `3600`; `wait_sec` default `5` / max `20`; captures `2 MiB`/stream, small outputs inline, large outputs spilled to `$XDG_STATE_HOME/devacp/job-outputs/` with UUID `output_id` |
| `sandbox_job` | `op`: `info`, `status` (`id`, `wait_sec`), `output` (`id`, `stream`, `start_line`, `max_lines`, `tail_lines`, `query`, `is_regex`, `context_lines`), `cancel` (`id`) | `status` long-poll default/max `25s` (`0`=snapshot); `output` default `200` / max `500` lines (`32 KiB` slice), `context_lines` `0..20`; `cancel` recreates owned Podman/QEMU guests |

## Read-Only Loop Guard

Two-layer guard preventing identical read-only tool-call loops (`sha256` of canonical JSON args + raw output, so external file edits yield a fresh hash and are never falsely blocked):

```text
  read-only call (in_hash + out_hash)
     ├── count >= mcp_warn_after (2)     ──► Layer 1 (MCP): prepend soft warning header
     ├── count >= mcp_error_after (3)    ──► Layer 1 (MCP): return isError=true, no payload
     └── count >= tui_trigger_after (5)  ──► Layer 2 (TUI): divider badge (+ auto-cancel if mode="cancel")
```

- Mutating operations (`repo_edit`, `git_commit`, `sandbox_exec`, `sandbox_job(op="cancel")`, `memory(op="save"|"delete")`) reset the sliding window.
- `sandbox_job(op="status")` polling is excluded completely.
- Configure thresholds via `loop_guard_*` in [Configuration](configuration.md).
