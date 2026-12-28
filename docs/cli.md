# CLI Reference

## TUI & Common Flags

Applies to `devacp` and `devacp new` (common agent/MCP flags also apply to `devacp check`):

| Flag | Applies To | Description |
| --- | --- | --- |
| `--repo <PATH>` | TUI, `check` | Target repository or workspace directory (defaults to CWD in a git repo) |
| `--agent <NAME>` | TUI, `check` | Agent preset name from config |
| `--agent-cmd <CMD>` | TUI, `check` | Ad-hoc host ACP command string (e.g. `"opencode acp"`) |
| `--sandbox <NAME>` | TUI, `check` | Sandbox preset name (overrides `default_sandbox`) |
| `--ref <NAME=PATH>` | TUI, `check`, `mcp-serve` | Attach read-only reference repository (repeatable) |
| `--config <PATH>` | most commands | Explicit `devacprc` path (loaded on top of `default.rc` only) |
| `--no-mcp` | TUI, `check` | Disable attaching the embedded `devacp-repo` MCP server |
| `--mcp-transport <auto\|http\|stdio>` | TUI, `check` | Override `mcp_transport` |
| `--mcp-access <readonly\|edit>` | TUI, `check`, `mcp-serve` | Override `mcp_access` |
| `--mcp-bind <ADDR>` | TUI, `check` | Override `mcp_bind` (default `127.0.0.1:0`) |
| `--mcp-advertise-url <URL>` | TUI, `check` | Override `mcp_advertise_url` (supports `{port}`) |
| `--mcp-isolate <off\|auto\|podman>` | TUI, `check`, `mcp-serve` | Override `mcp_isolate` |
| `--mcp-isolate-image <IMAGE>` | TUI, `check`, `mcp-serve` | Override `mcp_isolate_image` (auto-builds `localhost/devacp-mcp-worker:<hash>` with `git` when unset) |
| `--mode <MODE>` | TUI | Initial ACP mode (e.g. `default`, `accept-edits`, `auto`, `plan`) |
| `--resume [ID]` | TUI | Resume saved session (latest matching session if `ID` omitted) |
| `--index` | TUI | Start in the Sessions & Memories Index |
| `--log-file <PATH>` | TUI, `mcp-serve` | Write diagnostic logs to file instead of `stderr` |

## Subcommands

| Command | Description |
| --- | --- |
| `devacp new [TUI_ARGS]` | Start a fresh interactive chat session directly |
| `devacp check [COMMON_ARGS] [--authenticate [METHOD_ID]]` | Verify repo discovery, ACP handshake, optional auth, MCP attachment, `refs`, and sandbox |
| `devacp login --agent <NAME> [--repo <PATH>] [--config <PATH>]` | Run preset's `login-args` interactively (`podman run -it` with `dirs` `:rw`, or host) |
| `devacp mcp-serve [--repo <PATH>] [--agent <NAME>] [--ref NAME=PATH...] [--mcp-access readonly\|edit] [--mcp-isolate off\|auto\|podman] [--mcp-isolate-image <IMAGE>] [--config <PATH>] [--log-file <PATH>]` | Standalone `stdio` JSON-RPC 2.0 MCP server (`stdout` reserved for frames) |
| `devacp agent list [--config <PATH>] [--format <FORMAT>]` | List configured presets and built-in ACP recipes with availability status |
| `devacp agent show <NAME> [--config <PATH>]` | Inspect a built-in recipe, its `dirs`, target image, `Containerfile`, and host install hint |
| `devacp agent build <NAME> [--upgrade] [--no-save] [--print-containerfile] [--config <PATH>]` | Build or upgrade a recipe's Podman image and write `agents/<name>-podman.rc` (unless `--no-save`) |
| `devacp sandbox shell [NAME] [--root]` | Open interactive shell in a running or preparing sandbox (`--root` uses root key / `-u 0`) |
| `devacp sandbox logs [NAME] [-f\|--follow] [--source all\|prepare\|console\|qemu]` | Show or follow `prepare.log`, `console.log`, and `qemu.stderr.log` |
| `devacp sandbox list [--format <FORMAT>]` | List known sandboxes, live status, and log directories |
| `devacp ws list [--repo <PATH>] [--format <FORMAT>]` | List linked git worktrees |
| `devacp ws new <NAME> [--base <REF>] [--path <PATH>] [--repo <PATH>]` | Create a linked git worktree on a new branch (defaults to sibling `<repo>-<name>`) |
| `devacp sessions [list] [--repo <PATH>] [--all] [--query <QUERY>] [--export <ID>] [--format <FORMAT>] [--config <PATH>]` | List threaded sessions or export a session as JSONL to `stdout` |
| `devacp memory list [--repo <PATH>] [--all] [--tag <TAG>] [--query <QUERY>] [--format <FORMAT>] [--config <PATH>]` | List persistent memory notes |
| `devacp memory search <QUERY> [--repo <PATH>] [--all] [--tag <TAG>] [--format <FORMAT>] [--config <PATH>]` | FTS5 full-text search over memory notes |
| `devacp memory get <KEY> [--repo <PATH>] [--config <PATH>]` | Print full content of a memory note |
| `devacp memory set <KEY> [--title <TITLE>] [--content <TEXT>] [--tag <TAG>...] [--repo <PATH>] [--config <PATH>]` | Create/update a memory note (reads bounded `stdin` if `--content` omitted; key `[a-z0-9._/-]`) |
| `devacp memory rm <KEY> [--repo <PATH>] [--config <PATH>]` | Delete a memory note |
| `devacp system df [--config <PATH>] [--format <FORMAT>]` | Report disk usage and reclaimable space |
| `devacp system prune [--dry-run] [-f\|--force] [--all] [--only <CAT>...] [--<cat-flag>] [--older-than <DUR>] [--config <PATH>]` | Safely delete stale logs, stopped containers, orphaned VM runs, and optional caches |

## `--format` Output Templates

One line per row using `{placeholder}` templates. Escape literal braces with `{{`/`}}` and whitespace/slashes with `\t`, `\n`, `\r`, `\\`.

| Command | Placeholders |
| --- | --- |
| `memory list` / `memory search` | `id`, `key`, `root`, `repo`, `src`, `agent`, `created`, `last_update` (`updated`), `title`, `tags`, `snippet` |
| `sessions` | `id`, `repo`, `root`, `branch`, `agent`, `model`, `mode`, `title`, `subject`, `tags`, `created`, `last_update`, `messages` |
| `sandbox list` | `name`, `status`, `driver`, `repo`, `pid`, `logs` |
| `ws list` | `path`, `head`, `branch`, `bare`, `detached`, `current` |
| `agent list` | `name`, `runtime`, `status`, `source`, `command` |
| `system df` | `type`, `total`, `active`, `size`, `size_bytes`, `reclaimable`, `reclaimable_bytes`, `reclaimable_count` |

```bash
devacp sessions --query "~b io_uring" --format '{id}\t{subject}'
devacp memory list --format '{key}\t{last_update}'
```

## `system df` & `system prune` Categories

`devacp system prune` removes only the default safe categories unless `--all`, `--only <CATEGORY>`, or a category flag is given. Active sessions, live sandboxes, running containers, and live QEMU backing files are always protected. `--older-than` accepts durations such as `24h`, `7d`, `2w`.

| Category / Flag | Default Prune | Contents |
| --- | --- | --- |
| `--job-logs` | yes | Dangling sandbox job output logs (`$XDG_STATE_HOME/devacp/job-outputs/`) |
| `--logs` | yes | Dead sandbox logs and agent build logs |
| `--containers` | yes | Stopped `devacp-agent-*` and `devacp-sandbox-*` Podman containers |
| `--vm-runs` | yes | Orphaned QEMU run disks and temp dirs |
| `--sandbox-images` | `--all` only | Unused `localhost/devacp-prepared:*` Podman images |
| `--agent-images` | `--all` only | Unused `localhost/devacp-agent-*` Podman images |
| `--vm-snapshots` | `--all` only | Prepared QEMU `qcow2` backing files |
| `--vm-images` | `--all` only | Downloaded/unpacked QEMU base VM images |
