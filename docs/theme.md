# Theme & Colors

All TUI colors are configured under the `[theme]` table in `./devacp.toml` or
`~/.config/devacp/config.toml` (see also [Configuration](configuration.md)).
Partial overrides preserve default colors for all omitted keys.

## Separate Theme File (`theme_file`)

The theme can live in its own file instead of the main config:

```toml
# devacp.toml / config.toml
theme_file = "theme.toml" # relative paths resolve against the config directory
```

Resolution order (first match wins):

1. Explicit `theme_file` path in the config (hard error if unreadable/invalid).
2. `theme.toml` next to the loaded config file.
3. `$XDG_CONFIG_HOME/devacp/theme.toml` (or `~/.config/devacp/theme.toml`).
4. Inline `[theme]` table, then built-in defaults for missing keys.

The theme file uses the same flat key format as `[theme]` (no table header):

```toml
# theme.toml
prompt_gutter = "#a6e3a1"
agent_text = "#c1c6d6"
bg_base = "#1e1e2e"
```

## Supported Color Formats

| Format | Examples | Notes |
|---|---|---|
| Named ANSI colors | `"black"`, `"red"`, `"green"`, `"yellow"`, `"blue"`, `"magenta"` (`"purple"`), `"cyan"`, `"gray"` (`"grey"`), `"white"` | Case-insensitive; hyphens and spaces map to `_` |
| Bright / light ANSI | `"dark_gray"` (`"bright_black"`), `"light_red"` (`"bright_red"`), `"light_green"`, `"light_yellow"`, `"light_blue"`, `"light_magenta"` (`"light_purple"`), `"light_cyan"`, `"bright_white"` | Standard 16-color terminal palette |
| Terminal default | `"reset"`, `"default"`, `"none"` | Uses the terminal's own foreground/background |
| Hex RGB | `"#rrggbb"`, `"#rgb"` | 24-bit truecolor (`#abc` expands to `#aabbcc`) |
| 256-color palette | `208`, `"208"`, `"color208"`, `"indexed(208)"` | Accepts integer `0..=255` or string form |

## Theme Keys & Defaults

### Layout & Left Gutters

| Key | Default | Element |
|---|---|---|
| `divider` | `"dark_gray"` | Horizontal `─` rules above and below the prompt |
| `prompt_gutter` | `"green"` | Left gutter for prompt input and sent user messages |
| `agent_gutter` | `"cyan"` | Left gutter for agent responses |
| `thinking_gutter` | `"dark_gray"` | Left gutter for agent thinking blocks |
| `plan_gutter` | `"blue"` | Left gutter and `Plan` header for plan blocks |
| `system_gutter` | `"dark_gray"` | Left gutter for system notices and excluded messages |
| `selected_gutter` | `"yellow"` | Left gutter and transcript divider accent for the selected message in `Tab` transcript mode |

### Transcript Text & Markdown

| Key | Default | Element |
|---|---|---|
| `user_text` | `"white"` | User message text and unselected modal items |
| `agent_text` | `"reset"` | Regular and bold agent prose |
| `thinking_text` | `"reset"` | Thinking block text (kept readable, distinct from gutter) |
| `plan_text` | `"light_blue"` | Plan entry text |
| `system_text` | `"dark_gray"` | System notices and modal hint text |
| `markdown_heading` | `"cyan"` | Markdown `#` headings |
| `markdown_code` | `"yellow"` | Fenced code blocks and inline `` `code` `` spans |
| `markdown_fence` | `"dark_gray"` | Markdown ```` ``` ```` fence lines |

### Tool Calls

| Key | Default | Element |
|---|---|---|
| `tool_completed` | `"green"` | Gutter, icon, and status label for `completed` tools |
| `tool_failed` | `"red"` | Gutter, icon, and status label for `failed` / `error` tools |
| `tool_running` | `"yellow"` | Gutter, icon, and status label for pending/in-progress tools |
| `tool_title` | `"light_yellow"` | Tool call title |
| `tool_input` | `"dark_gray"` | Tool `[kind]` badge and `in:` parameter lines |
| `tool_output` | `"gray"` | Tool `out:` preview lines and permission input summary |

### Status Bar

| Key | Default | Element |
|---|---|---|
| `status_idle` | `"green"` | Idle `●` indicator (`#{status}`) |
| `status_busy` | `"yellow"` | Active spinner / stop hint (`#{status}`, `#{spinner}`, `#{busy}`, `#{cancel_key}`) |
| `status_separator` | `"dark_gray"` | Literal text and `" \| "` separators in status bar format |
| `status_agent` | `"white"` | `#{agent}` and `#{agent_version}` |
| `status_model` | `"yellow"` | `#{model}` |
| `status_mode` | `"green"` | `#{mode}` and agent commands header in help |
| `status_repo` | `"light_blue"` | `#{repo}`, `#{branch}`, `#{git_branch}` |
| `status_mcp` | `"magenta"` | `#{mcp}`, `#{mcp_mode}`, `#{mcp_calls}` |
| `status_ctx` | `"gray"` | `#{ctx}`, `#{ctx_used}`, `#{ctx_size}`, `#{ctx_pct}`, `#{session}`, `#{thoughts}` |
| `status_help` | `"cyan"` | `#{help}` and `#{help_key}` |

### Modals

| Key | Default | Element |
|---|---|---|
| `modal_permission` | `"yellow"` | Permission popup border and selected row background |
| `modal_mode` | `"green"` | Mode picker border and selected row background |
| `modal_model` | `"cyan"` | Model picker border and selected row background |
| `modal_help` | `"cyan"` | Help popup border and section headers |
| `modal_selected_fg` | `"black"` | Foreground color of highlighted list rows in modals |

## Example Override (Light Terminal)

```toml
[theme]
user_text = "reset"
agent_text = "reset"
thinking_text = "reset"
divider = "gray"
markdown_code = "#875f00"
status_agent = "black"
status_model = "blue"
```
