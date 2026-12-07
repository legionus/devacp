# Status Bar Format

The bottom status bar template is configured under `[status_bar]` in
`./devacp.toml` or `~/.config/devacp/config.toml` using a tmux-style `format`
string (see also [Configuration](configuration.md) and
[Theme & Colors](theme.md)).

Default configuration:

```toml
[status_bar]
format = " #{status} #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}) | #{mcp}#{?ctx, | #{ctx},}%= #{help}"
```

Each variable automatically uses its corresponding color from `[theme]`, while
literal text and `" | "` separators use `theme.status_separator`. Invalid
format templates (unknown variables, unclosed conditionals, control
characters) are rejected at config load time.

## Available Variables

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
| `#{mcp}` | `MCP:devacp-repo(http:N)`, `MCP:devacp-repo(stdio)`, or `MCP:off` | `status_mcp` |
| `#{mcp_mode}` | `http`, `stdio`, or `off` | `status_mcp` |
| `#{mcp_calls}` | HTTP MCP tool call count (`0`, `1`, ...), empty in `stdio`/`off` | `status_mcp` |
| `#{ctx}` | `ctx:<used>/<size> (<pct>%)` when context usage is known, empty otherwise | `status_ctx` |
| `#{ctx_used}` | Compact used token count (e.g. `9.3k`), empty if unknown | `status_ctx` |
| `#{ctx_size}` | Compact context window size (e.g. `1.0M`), empty if unknown | `status_ctx` |
| `#{ctx_pct}` | Context percentage (e.g. `0.9%`), empty if unknown | `status_ctx` |
| `#{help}` | `<help_key>:help` (or `/help` if `help` is unbound) | `status_help` |
| `#{help_key}` | Primary key label for the `help` action (empty if unbound) | `status_help` |
| `#{cancel_key}` | Primary key label for `cancel` (falls back to `Esc`) | `status_busy` |
| `#{session}` | Session title when provided by the agent | `status_ctx` |
| `#{thoughts}` | `"on"` when thinking blocks are shown, empty when hidden | `status_ctx` |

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

Minimal bar showing raw git branch and thoughts indicator:

```toml
[status_bar]
format = " #{?busy,#{spinner} STOP(#{cancel_key}),●} #{agent} [#{mode}]#{?git_branch, (#{git_branch}),}#{?mcp_calls, mcp:#{mcp_calls},}%= #{help}"
```

Compact bar with idle/busy badge and centered session title:

```toml
[status_bar]
format = " #{status} #{model}%=#{session}%=#{?ctx,#{ctx_pct} | ,}#{help} "
```
