# Status Bar Format

The bottom status bar templates for Chat and Index views are configured in
`~/.config/devacp/devacprc` using `set chat_format = "..."` and
`set index_format = "..."` tmux-style strings (see also
[Configuration](configuration.md) and [Theme & Colors](theme.md)).

Default configuration:

```text
set chat_format = " #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}#{?git_status, #{git_status},}) | #{mcp} [#{access}]#{?sandbox, | #{sandbox},}#{?refs, | #{refs},}#{?checkpoints, | #{checkpoints},}#{?plan, | #{plan},}#{?ctx, | #{ctx},}%= #{help}"
set index_format = " #{mode} | #{folder} | #{messages} | sort:#{sort}#{?del, | del:#{del},}#{?limit, | limit:#{limit},} | agent:#{agent} (#{agent_status})%= #{help}"
```

Each variable automatically uses its corresponding color from `theme.rc`, while
literal text and `" | "` separators use `theme.status_bar_separator`. Invalid
format templates (unknown variables, unclosed conditionals, control
characters) are rejected at config load time.

## Chat Variables (`chat_format`)

| Variable | Output | Theme Key |
|---|---|---|
| `#{status}` | `●` when idle, `<spinner> <cancel_key>:stop` when generating | `status_ok` / `status_running` |
| `#{spinner}` | Active spinner frame while generating, empty when idle | `status_running` |
| `#{busy}` | `"busy"` while generating, empty when idle | `status_running` |
| `#{agent}` | Agent display name (e.g. `OpenCode`) | `status_bar_agent` |
| `#{agent_version}` | Reported agent version (empty if unavailable) | `status_bar_agent` |
| `#{model}` | Current model id, or `default-model` if unset | `status_bar_model` |
| `#{mode}` | Current ACP mode id | `status_bar_mode` |
| `#{repo}` | Workspace/repository directory name | `status_bar_repo` |
| `#{branch}` | `git:<branch>` in git repositories, `dir` otherwise | `status_bar_repo` |
| `#{git_branch}` | Raw git branch name (empty in non-git directories) | `status_bar_repo` |
| `#{git_status}` | Compact working-tree change counter (`+M`, `-D`, or `+M/-D`; empty when clean) | `status_bar_mode` |
| `#{sandbox}` | Active sandbox status (`sandbox:<name> (active)`, `(starting)`, `(idle)`, or `(error)`), empty when none | `status_ok` / `status_running` / `status_pending` / `status_error` |
| `#{sandbox_name}` | Configured sandbox preset name (empty when none) | `status_bar_ctx` |
| `#{sandbox_state}` | `"active"`, `"starting"`, `"idle"`, or `"error"` when a sandbox is configured, empty otherwise | `status_ok` / `status_running` / `status_pending` / `status_error` |
| `#{sandbox_os}` | Effective or inspected sandbox OS (e.g. `linux`, `freebsd`; empty if unknown) | `status_bar_ctx` |
| `#{sandbox_arch}` | Effective or inspected sandbox architecture (e.g. `amd64`, `arm64`, `riscv64`; empty if unknown) | `status_bar_ctx` |
| `#{refs}` | Reference repo summary (`refs:<N>`) when attached, empty when `0` | `status_bar_mcp` |
| `#{refs_count}` | Number of attached reference repos (`1`, `2`, ...), empty when `0` | `status_bar_mcp` |
| `#{mcp}` | `MCP:devacp-repo(http:N)`, `MCP:devacp-repo(stdio)`, or `MCP:off` | `status_bar_mcp` |
| `#{mcp_mode}` | `http`, `stdio`, or `off` | `status_bar_mcp` |
| `#{mcp_calls}` | Embedded HTTP MCP tool call count (`0`, `1`, ...), empty in `stdio`/`off` | `status_bar_mcp` |
| `#{access}` | MCP access mode (`ro` or `edit`) | `status_bar_mcp` / `status_warning` |
| `#{checkpoints}` | Checkpoint count (`cp:<N>`) when non-zero, empty when `0` | `status_bar_mode` |
| `#{plan}` | Active plan progress (`plan:<done>/<total>` or `plan:active`, plus `(+N)` for extra active plans), empty when no active plan | `chat_plan_gutter` |
| `#{ctx}` | `ctx:<used>/<size> (<pct>%)` (or `ctx:<used>` when window size is unknown), empty otherwise | `status_bar_ctx` / `status_warning` (≥70%) / `status_error` (≥85%) |
| `#{ctx_used}` | Compact used token count (e.g. `9.3k`), empty if unknown | `status_bar_ctx` |
| `#{ctx_size}` | Compact context window size (e.g. `1.0M`), empty if unknown | `status_bar_ctx` |
| `#{ctx_pct}` | Context percentage (e.g. `0.9%`), empty if unknown | `status_bar_ctx` / `status_warning` (≥70%) / `status_error` (≥85%) |
| `#{ctx_bar}` | 8-cell context usage bar (e.g. `[████░░░░]`), empty if window size is unknown | `status_bar_ctx` / `status_warning` (≥70%) / `status_error` (≥85%) |
| `#{cost}` | Cumulative session cost reported in `usage_update` (e.g. `$0.04`), empty if unavailable | `status_bar_ctx` |
| `#{help}` | `<help_key>:help` (or `/help` if `help` is unbound) | `status_bar_help` |
| `#{help_key}` | Primary key label for the `help` action (empty if unbound) | `status_bar_help` |
| `#{cancel_key}` | Primary key label for `cancel` (falls back to `Esc`) | `status_running` |
| `#{session}` | Session title when provided by the agent | `status_bar_ctx` |
| `#{thoughts}` | `"on"` when thinking blocks are shown, empty when hidden | `status_bar_ctx` |

## Index Variables (`index_format`)

| Variable | Output | Theme Key |
|---|---|---|
| `#{mode}` | Active index view: `Sessions` or `Memories` | `status_bar_mode` |
| `#{folder}` | Active repository filter (`All` or repository name) | `status_bar_repo` |
| `#{messages}` | Number of visible sessions or memory notes (`0`, `12`, ...) | `status_bar_ctx` |
| `#{sort}` | Active sort order label (`threads`, `date-desc`, `key`, ...) | `status_bar_model` |
| `#{del}` | Count of items marked for deletion (empty/falsy when `0`) | `status_warning` |
| `#{limit}` | Active `Limit` filter query (empty when no filter is active) | `status_bar_mode` |
| `#{agent}` | Active agent preset name (e.g. `opencode`, `agy`) | `status_bar_agent` |
| `#{agent_status}` | Background ACP agent status (`idle`, `connecting...`, `ready`, ...) | `status_bar_agent` |
| `#{help}` | `<help_key>:help` (or `/help` if `help` is unbound) | `status_bar_help` |
| `#{help_key}` | Primary key label for the `help` action (empty if unbound) | `status_bar_help` |

Note that `0` evaluates to falsy in conditionals (`#{?var,...}`), so `#{?messages,...}`
can toggle text depending on whether any sessions or memories are currently listed.

## Conditionals, Alignment & Escapes

- **Conditionals:** `#{?var,then,else}` and shorthand `#{?var,then}` evaluate
  `then` when `var` is truthy (non-empty and not `"0"`), and `else` otherwise.
- **Negation:** `#{?!var,then,else}` inverts the condition.
- **Nesting:** Conditionals may be nested up to depth `8`
  (for example `#{?ctx, | #{ctx_used}/#{ctx_size},}`).
- **Alignment (`%=`):** Splits the status bar into aligned sections. One `%=`
  pins the right section to the right edge (`[left, right]`); multiple `%=`
  markers distribute spacing evenly across sections when width permits. `%=`
  cannot appear inside `#{?...}` conditionals.
- **Escapes:** Use `%%` for `%`, `##` for `#`, `#,` for a literal `,` inside a
  conditional, and `#}` for a literal `}` inside a conditional.

## Examples

Minimal chat bar showing raw git branch and thoughts indicator:

```text
set chat_format = " #{?busy,#{spinner} STOP(#{cancel_key}),●} #{agent} [#{mode}]#{?git_branch, (#{git_branch}),}#{?mcp_calls, mcp:#{mcp_calls},}%= #{help}"
```

Compact chat bar with idle/busy badge and centered session title:

```text
set chat_format = " #{status} #{model}%=#{session}%=#{?ctx,#{ctx_pct} | ,}#{help} "
```

Compact index bar highlighting empty vs non-empty views:

```text
set index_format = " #{mode} (#{folder}): #{?messages,#{messages} items,empty}#{?limit, [#{limit}],}%= #{help}"
```
