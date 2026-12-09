# Theme & Colors

All TUI colors are configured under the `[theme]` table in `./devacp.toml` or
`~/.config/devacp/config.toml`, or in a separate `theme.toml` file (see below).
The built-in default theme is the **Catppuccin Muted** palette. Partial
overrides preserve default colors for all omitted keys.

## Separate Theme File (`theme_file`)

The recommended way to customize colors is a dedicated theme file:

```toml
# devacp.toml / config.toml
theme_file = "theme.toml" # relative paths resolve against the config directory
```

Resolution order (first match wins):

1. Explicit `theme_file` path in the config (hard error if unreadable/invalid).
2. `theme.toml` next to the loaded config file.
3. `$XDG_CONFIG_HOME/devacp/theme.toml` (or `~/.config/devacp/theme.toml`).
4. Inline `[theme]` table, then built-in defaults for missing keys.

The theme file uses the same flat key format as `[theme]` (no table header);
see [`theme.toml.example`](../theme.toml.example) for a complete annotated
example:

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
| `divider` | `"#45475a"` | Divider row above the input zone and index-view divider rows |
| `prompt_gutter` | `"#a6e3a1"` | Left gutter for prompt input and sent user messages |
| `agent_gutter` | `"#89b4fa"` | Left gutter for agent responses |
| `thinking_gutter` | `"#6c7086"` | Left gutter for agent thinking blocks |
| `plan_gutter` | `"#89b4fa"` | Left gutter and `Plan` header for plan blocks |
| `system_gutter` | `"#6c7086"` | Left gutter for system notices and excluded messages |
| `selected_gutter` | `"#f9e2af"` | Left gutter and transcript divider accent for the selected message in `Tab` transcript mode |

### Transcript Text & Markdown

| Key | Default | Element |
|---|---|---|
| `user_text` | `"#cdd6f4"` | User message text and unselected modal items |
| `agent_text` | `"#c1c6d6"` | Regular and bold agent prose |
| `thinking_text` | `"#9399b2"` | Thinking block text (kept readable, distinct from gutter) |
| `plan_text` | `"#89b4fa"` | Plan entry text |
| `system_text` | `"#6c7086"` | System notices and modal hint text |
| `markdown_heading` | `"#89b4fa"` | Markdown `#` headings |
| `markdown_code` | `"#f9e2af"` | Fenced code blocks and inline `` `code` `` spans |
| `markdown_fence` | `"#6c7086"` | Markdown ```` ``` ```` fence lines |

### Syntax Highlighting (Fenced Code Blocks)

| Key | Default | Element |
|---|---|---|
| `syntax_keyword` | `"#f5c2e7"` | Keywords (`fn`, `let`, `if`, ...) |
| `syntax_type` | `"#94e2d5"` | Type names (structs, enums, traits) |
| `syntax_function` | `"#89b4fa"` | Function and method names |
| `syntax_string` | `"#a6e3a1"` | String literals |
| `syntax_number` | `"#f9e2af"` | Numeric literals, attributes, diff headers |
| `syntax_constant` | `"#f9e2af"` | Language constants (`true`, `None`, ...) |

### Tool Calls

| Key | Default | Element |
|---|---|---|
| `tool_completed` | `"#a6e3a1"` | Gutter, icon, and status label for `completed` tools |
| `tool_failed` | `"#f38ba8"` | Gutter, icon, and status label for `failed` / `error` tools |
| `tool_running` | `"#f9e2af"` | Gutter, icon, and status label for pending/in-progress tools |
| `tool_title` | `"#f9e2af"` | Tool call title |
| `tool_input` | `"#6c7086"` | Tool `[kind]` badge and `in:` parameter lines |
| `tool_output` | `"#9399b2"` | Tool `out:` preview lines and permission input summary |

### Status Bar

| Key | Default | Element |
|---|---|---|
| `status_idle` | `"#a6e3a1"` | Idle `●` indicator (`#{status}`) |
| `status_busy` | `"#f9e2af"` | Active spinner / stop hint (`#{status}`, `#{spinner}`, `#{busy}`, `#{cancel_key}`) |
| `status_separator` | `"#45475a"` | Literal text and `" \| "` separators in status bar format |
| `status_agent` | `"#cdd6f4"` | `#{agent}` and `#{agent_version}` |
| `status_model` | `"#f9e2af"` | `#{model}` |
| `status_mode` | `"#a6e3a1"` | `#{mode}` and agent commands header in help |
| `status_repo` | `"#89b4fa"` | `#{repo}`, `#{branch}`, `#{git_branch}` |
| `status_mcp` | `"#f5c2e7"` | `#{mcp}`, `#{mcp_mode}`, `#{mcp_calls}` |
| `status_ctx` | `"#9399b2"` | `#{ctx}`, `#{ctx_used}`, `#{ctx_size}`, `#{ctx_pct}`, `#{session}`, `#{thoughts}` |
| `status_help` | `"#89d4fa"` | `#{help}` and `#{help_key}` |

### Modals

| Key | Default | Element |
|---|---|---|
| `modal_permission` | `"#f9e2af"` | Permission popup border and selected row background |
| `modal_mode` | `"#a6e3a1"` | Mode picker border and selected row background |
| `modal_model` | `"#89b4fa"` | Model picker border and selected row background |
| `modal_help` | `"#89d4fa"` | Help popup border and section headers |
| `modal_selected_fg` | `"#1e1e2e"` | Foreground color of highlighted list rows in modals |

### Backgrounds

Background colors paint whole zones (transcript, input area, status bar,
popups). Use `"reset"` to leave the terminal default background.

| Key | Default | Element |
|---|---|---|
| `bg_base` | `"#1e1e2e"` | Transcript background |
| `bg_panel` | `"#313244"` | Folders sidebar and table headers in the index view |
| `bg_input` | `"#28283a"` | Input zone background |
| `bg_status_bar` | `"#181825"` | Status bar background |
| `bg_selected` | `"#45475a"` | Selected message/row highlight background |
| `bg_popup` | `"#313244"` | Floating popup panels (slash menu, pickers) |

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
bg_base = "reset"
bg_panel = "reset"
bg_input = "reset"
bg_status_bar = "reset"
bg_selected = "light_gray"
```
