# Status Bar Format

The bottom status bar templates for Chat and Index views are configured under
`[status_bar]` in `./devacp.toml` or `~/.config/devacp/config.toml` using
tmux-style `chat_format` and `index_format` strings (see also
[Configuration](configuration.md) and [Theme & Colors](theme.md)).

Default configuration:

```toml
[status_bar]
chat_format = " #{status} #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}#{?git_status, #{git_status},}) | #{mcp} [#{access}]#{?env, | #{env},}#{?refs, | #{refs},}#{?checkpoints, | #{checkpoints},}#{?ctx, | #{ctx},}%= #{help}"
index_format = " #{mode} | #{folder} | #{messages} | sort:#{sort}#{?del, | del:#{del},}#{?limit, | limit:#{limit},} | agent:#{agent} (#{agent_status})%= #{help}"
```

Each variable automatically uses its corresponding color from `[theme]`, while
literal text and `" | "` separators use `theme.status_separator`. Invalid
format templates (unknown variables, unclosed conditionals, control
characters) are rejected at config load time.

## Chat Variables (`chat_format`)

| Variable | Output | `[theme]` Key |
|---|---|---|
| `#{status}` | `●` when idle, `<spinner> <cancel_key>:stop` when generating | `status_idle` / `status_busy` |
| `#{spinner}` | Active spinner frame while generating, empty when idle | `status_busy` |
| `#{busy}` | `"busy"` while generating, empty when idle | `status_busy` |
| `#{agent}` | Agent display name (e.g. `OpenCode`) | `status_agent` |
| `#{agent_version}` | Reported agent version (empty if unavailable) | `status_agent` |
| `#{model}` | Current model id, or `default-model` if unset | `status_model` |
| `#{mode}` | Current ACP mode id | `status_mode` |
| `#{repo}` | Workspace/repository directory name | `status_repo` |
| `#{branch}` | `git:<branch>` in git repositories, `dir` otherwise | `status_repo` |
| `#{git_branch}` | Raw git branch name (empty in non-git directories) | `status_repo` |
| `#{git_status}` | Compact working-tree change counter (`+M`, `-D`, or `+M/-D`; empty when clean) | `status_mode` |
| `#{sandbox}` | Active sandbox status (`sandbox:<name> (active)`, `(starting)`, or `(idle)`), empty when none | `status_idle` / `status_ctx` |
| `#{sandbox_name}` | Configured sandbox preset name (empty when none) | `status_ctx` |
| `#{sandbox_state}` | `"active"`, `"starting"`, or `"idle"` when a sandbox is configured, empty otherwise | `status_ctx` |
| `#{refs}` | Reference repo summary (`refs:<N>`) when attached, empty when `0` | `status_mcp` |
| `#{refs_count}` | Number of attached reference repos (`1`, `2`, ...), empty when `0` | `status_mcp` |
| `#{mcp}` | `MCP:devacp-repo(http:N)`, `MCP:devacp-repo(stdio)`, or `MCP:off` | `status_mcp` |
| `#{mcp_mode}` | `http`, `stdio`, or `off` | `status_mcp` |
| `#{mcp_calls}` | Embedded HTTP MCP tool call count (`0`, `1`, ...), empty in `stdio`/`off` | `status_mcp` |
| `#{access}` | MCP access mode (`ro` or `edit`) | `status_mcp` / `status_busy` |
| `#{checkpoints}` | Checkpoint count (`cp:<N>`) when non-zero, empty when `0` | `status_mode` |
| `#{ctx}` | `ctx:<used>/<size> (<pct>%)` when context usage is known, empty otherwise | `status_ctx` |
| `#{ctx_used}` | Compact used token count (e.g. `9.3k`), empty if unknown | `status_ctx` |
| `#{ctx_size}` | Compact context window size (e.g. `1.0M`), empty if unknown | `status_ctx` |
| `#{ctx_pct}` | Context percentage (e.g. `0.9%`), empty if unknown | `status_ctx` |
| `#{help}` | `<help_key>:help` (or `/help` if `help` is unbound) | `status_help` |
| `#{help_key}` | Primary key label for the `help` action (empty if unbound) | `status_help` |
| `#{cancel_key}` | Primary key label for `cancel` (falls back to `Esc`) | `status_busy` |
| `#{session}` | Session title when provided by the agent | `status_ctx` |
| `#{thoughts}` | `"on"` when thinking blocks are shown, empty when hidden | `status_ctx` |

## Index Variables (`index_format`)

| Variable | Output | `[theme]` Key |
|---|---|---|
| `#{mode}` | Active index view: `Sessions` or `Memories` | `status_mode` |
| `#{folder}` | Active repository filter (`All` or repository name) | `status_repo` |
| `#{messages}` | Number of visible sessions or memory notes (`0`, `12`, ...) | `status_ctx` |
| `#{sort}` | Active sort order label (`threads`, `date-desc`, `key`, ...) | `status_model` |
| `#{del}` | Count of items marked for deletion (empty/falsy when `0`) | `status_busy` |
| `#{limit}` | Active `Limit` filter query (empty when no filter is active) | `status_mode` |
| `#{agent}` | Active agent preset name (e.g. `opencode`, `agy`) | `status_agent` |
| `#{agent_status}` | Background ACP agent status (`idle`, `connecting...`, `ready`, ...) | `status_agent` |
| `#{help}` | `<help_key>:help` (or `/help` if `help` is unbound) | `status_help` |
| `#{help_key}` | Primary key label for the `help` action (empty if unbound) | `status_help` |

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

```toml
[status_bar]
chat_format = " #{?busy,#{spinner} STOP(#{cancel_key}),●} #{agent} [#{mode}]#{?git_branch, (#{git_branch}),}#{?mcp_calls, mcp:#{mcp_calls},}%= #{help}"
```

Compact chat bar with idle/busy badge and centered session title:

```toml
[status_bar]
chat_format = " #{status} #{model}%=#{session}%=#{?ctx,#{ctx_pct} | ,}#{help} "
```

Compact index bar highlighting empty vs non-empty views:

```toml
[status_bar]
index_format = " #{mode} (#{folder}): #{?messages,#{messages} items,empty}#{?limit, [#{limit}],}%= #{help}"
```
