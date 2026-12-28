# Theme & Colors

All TUI colors are configured with `color <key> "<value>"` directives in
`~/.config/devacp/devacprc` or in a separate `theme.rc` file included via
`source "theme.rc"` (see below). The built-in default theme is the
**Catppuccin Muted** palette. Partial overrides preserve default colors for all
omitted keys.

## Theme Architecture & Naming Conventions

Theme keys are organized into **9 strictly scoped categories** grouped into two
layers — **UI Chrome & Statuses** and **Content Highlighting** — so UI colors
never bleed into rendered code, diffs, or prose, and vice versa:

- **Every UI area uses its own prefix:** `ui_*`, `status_*`, `chat_*`,
  `tool_*`, `status_bar_*`, and `modal_*`.
- **Every content-highlighting format uses its own prefix:** `markdown_*`,
  `syntax_*`, and `diff_*`.
- **Backgrounds live inside the category they paint** using a `*_bg` suffix
  (`chat_bg`, `chat_input_bg`, `chat_selected_bg`, `status_bar_bg`, `modal_bg`, `ui_panel_bg`,
  `ui_selected_bg`) rather than a separate global `bg_*` group.
- **No cross-layer reuse:** semantic UI states (`status_*`) are never used for
  Markdown links/checklists, syntax comments, or diff `+/-` lines, and content
  keys are never used for UI error dialogs or status bars.
- **No hardcoded colors in code:** every color rendered by the TUI originates
  from `Theme`; `"reset"` leaves the terminal's own foreground or background.

## Separate Theme File (`source "theme.rc"`)

The recommended way to customize colors is a dedicated rc file sourced from
`devacprc`:

```text
# ~/.config/devacp/devacprc
source "theme.rc" # relative paths resolve against the current rc file's directory
```

See [`config/theme.rc`](../config/theme.rc) for a complete annotated example
with all theme keys:

```text
# theme.rc (quote hex values so '#' does not start a comment)
color chat_user_gutter "#a6e3a1"
color chat_agent_text "#c1c6d6"
color chat_bg "#1e1e2e"
```

You can also change colors live inside the TUI using `:color <key> "<value>"`
or `:source "theme.rc"`.

## Supported Color Formats

| Format | Examples | Notes |
|---|---|---|
| Named ANSI colors | `"black"`, `"red"`, `"green"`, `"yellow"`, `"blue"`, `"magenta"` (`"purple"`), `"cyan"`, `"gray"` (`"grey"`), `"white"` | Case-insensitive; hyphens and spaces map to `_` |
| Bright / light ANSI | `"dark_gray"` (`"bright_black"`), `"light_red"` (`"bright_red"`), `"light_green"`, `"light_yellow"`, `"light_blue"`, `"light_magenta"` (`"light_purple"`), `"light_cyan"`, `"bright_white"` | Standard 16-color terminal palette |
| Terminal default | `"reset"`, `"default"`, `"none"` | Uses the terminal's own foreground/background |
| Hex RGB | `"#rrggbb"`, `"#rgb"` | 24-bit truecolor (`#abc` expands to `#aabbcc`) |
| 256-color palette | `208`, `"208"`, `"color208"`, `"indexed(208)"` | Accepts integer `0..=255` or string form |

## Theme Keys & Defaults

### UI Chrome & Selection (`ui_*`)

| Key | Default | Element |
|---|---|---|
| `ui_divider` | `"#45475a"` | Divider row above the input zone and index-view divider rows |
| `ui_text` | `"#cdd6f4"` | General UI text in pickers, modals, bottom prompts, and index tables |
| `ui_muted` | `"#6c7086"` | Muted UI metadata, timestamps, hints, placeholders, and collapsed-line footers |
| `ui_accent` | `"#a6e3a1"` | Autocomplete popup highlight, flash notices, and modal section headers |
| `ui_panel_bg` | `"#313244"` | Table header background in the index view |
| `ui_selected_fg` | `"#1e1e2e"` | Foreground color of the selected row in Sessions and Memories index tables |
| `ui_selected_bg` | `"#89b4fa"` | Background color of the selected row in Sessions and Memories index tables |
| `ui_selected_gutter` | `"#f9e2af"` | Transcript divider accent when transcript selection mode (`:focus-transcript`) is focused |
| `ui_command_gutter` | `"#f5c2e7"` | Left gutter and prefix for the command and inline minibuffer inputs |
| `ui_search_match_fg` | `"#1e1e2e"` | Foreground color for matching substrings during transcript and help `/` search |
| `ui_search_match` | `"#f9e2af"` | Highlight background for matching substrings during transcript and help `/` search |

### Semantic UI Statuses (`status_*`)

| Key | Default | Element |
|---|---|---|
| `status_ok` | `"#a6e3a1"` | `completed` tool gutter/status, idle `●` indicator, and `active` sandbox status |
| `status_running` | `"#f9e2af"` | `in_progress` tool gutter/status, active turn spinner, `busy` / `cancel_key`, and `starting` sandbox status |
| `status_pending` | `"#89b4fa"` | `pending` / `pending_approval` tool gutter/status and `idle` sandbox status |
| `status_warning` | `"#fab387"` | Non-fatal warnings (`no hits`, `truncated`, `new output`, `edit` access mode, filter marker, `#{del}`) |
| `status_error` | `"#f38ba8"` | `failed` / `error` tool gutter/status, `error` sandbox status, non-zero exit codes, error dialogs, and delete marks |

### Chat Transcript & Input Zone (`chat_*`)

| Key | Default | Element |
|---|---|---|
| `chat_bg` | `"#1e1e2e"` | Transcript area background |
| `chat_input_bg` | `"#28283a"` | Chat input zone and scrollbar background |
| `chat_selected_bg` | `"#45475a"` | Background band for the selected message in transcript focus (preserves per-span text colors) |
| `chat_user_gutter` | `"#a6e3a1"` | Left gutter for the prompt input and sent user messages |
| `chat_user_text` | `"#cdd6f4"` | Sent user message text |
| `chat_agent_gutter` | `"#89b4fa"` | Left gutter for agent responses |
| `chat_agent_text` | `"#c1c6d6"` | Regular and bold agent prose |
| `chat_thinking_gutter` | `"#6c7086"` | Left gutter for agent thinking blocks |
| `chat_thinking_text` | `"#9399b2"` | Thinking block text |
| `chat_plan_gutter` | `"#89b4fa"` | Left gutter, accent border, `Plan` header, `#{plan}` status indicator, and active tab background for the pinned plan banner and plan viewer modal |
| `chat_plan_text` | `"#89b4fa"` | Plan entry text in the pinned plan banner and plan viewer modal |
| `chat_system_gutter` | `"#6c7086"` | Left gutter for system notices and excluded messages |
| `chat_system_text` | `"#c1c6d6"` | System notices and excluded message text |

### Tool Call Content (`tool_*`)

Tool call status colors come from `status_*`; `tool_*` styles the block content itself:

| Key | Default | Element |
|---|---|---|
| `tool_title` | `"#f9e2af"` | Tool call title |
| `tool_input` | `"#6c7086"` | Tool `[kind]` badge, argument summary, search locations, and `in:` lines |
| `tool_output` | `"#9399b2"` | Tool `out:` preview lines and detail/permission input previews |

### Status Bar (`status_bar_*`)

| Key | Default | Element |
|---|---|---|
| `status_bar_bg` | `"#181825"` | Status bar background |
| `status_bar_separator` | `"#45475a"` | Literal text and `" \| "` separators in status bar format |
| `status_bar_agent` | `"#cdd6f4"` | `#{agent}`, `#{agent_version}`, and `#{agent_status}` |
| `status_bar_model` | `"#f9e2af"` | `#{model}` and `#{sort}` |
| `status_bar_mode` | `"#a6e3a1"` | `#{mode}`, `#{git_status}`, `#{checkpoints}`, and `#{limit}` |
| `status_bar_repo` | `"#89b4fa"` | `#{repo}`, `#{branch}`, `#{git_branch}`, and `#{folder}` |
| `status_bar_mcp` | `"#f5c2e7"` | `#{mcp}`, `#{mcp_mode}`, `#{mcp_calls}`, `#{refs}`, `#{refs_count}`, and `ro` `#{access}` |
| `status_bar_ctx` | `"#9399b2"` | `#{ctx}`, `#{ctx_used}`, `#{ctx_size}`, `#{ctx_pct}`, `#{ctx_bar}`, `#{cost}`, `#{sandbox_name}`, `#{sandbox_os}`, `#{sandbox_arch}`, `#{session}`, `#{thoughts}`, `#{messages}`, and `:context` modal border |
| `status_bar_help` | `"#89d4fa"` | `#{help}` and `#{help_key}` |

### Modals & Floating Popups (`modal_*`)

| Key | Default | Element |
|---|---|---|
| `modal_bg` | `"#313244"` | Floating modal, picker, and autocomplete popup background |
| `modal_selected_fg` | `"#1e1e2e"` | Foreground color of selected items on accent backgrounds in modals, pickers, and autocomplete popups |
| `modal_permission` | `"#f9e2af"` | Permission, auth, elicitation, `:permissions-popup`, and `:rewind` modal borders and neutral selected row background |
| `modal_permission_allow` | `"#a6e3a1"` | Permission allow option label and selected row highlight |
| `modal_permission_reject` | `"#f38ba8"` | Permission reject option label and selected row highlight |
| `modal_mode` | `"#a6e3a1"` | Mode and agent picker border and selected row background |
| `modal_model` | `"#89b4fa"` | Model, sandbox, refs, detail viewer, and memory editor border and selected row background |
| `modal_help` | `"#89d4fa"` | Help popup border and section headers |

### Markdown Highlighting (`markdown_*`)

| Key | Default | Element |
|---|---|---|
| `markdown_heading` | `"#89b4fa"` | Markdown `#` headings, list bullets, and table headers |
| `markdown_code` | `"#f9e2af"` | Inline `` `code` `` spans, math, and unhighlighted code blocks |
| `markdown_fence` | `"#6c7086"` | Markdown ```` ``` ```` fences, blockquote `│`, horizontal rules, and table borders |
| `markdown_link` | `"#89b4fa"` | Link text and image labels |
| `markdown_muted` | `"#6c7086"` | Unchecked `[ ]` boxes, link URLs, footnotes, and inline HTML |
| `markdown_check` | `"#a6e3a1"` | Checked `[x]` task list markers |

### Code Syntax Highlighting (`syntax_*`)

| Key | Default | Element |
|---|---|---|
| `syntax_plain` | `"#c1c6d6"` | Identifiers, punctuation, and operators in fenced code blocks |
| `syntax_comment` | `"#6c7086"` | Comments in fenced code blocks |
| `syntax_keyword` | `"#f5c2e7"` | Keywords (`fn`, `let`, `if`, ...) |
| `syntax_type` | `"#94e2d5"` | Type names (structs, enums, traits) |
| `syntax_function` | `"#89b4fa"` | Function and method names |
| `syntax_string` | `"#a6e3a1"` | String literals |
| `syntax_number` | `"#f9e2af"` | Numeric literals and attributes |
| `syntax_constant` | `"#f9e2af"` | Language constants (`true`, `None`, ...) |

### Diff Highlighting (`diff_*`)

Shared by fenced ```` ```diff ```` blocks and inline `repo_edit` previews:

| Key | Default | Element |
|---|---|---|
| `diff_added` | `"#a6e3a1"` | Added lines (`+`) and addition counts in edit stats |
| `diff_removed` | `"#f38ba8"` | Removed lines (`-`) and deletion counts in edit stats |
| `diff_hunk` | `"#89b4fa"` | Hunk headers (`@@ ... @@`) |
| `diff_header` | `"#f9e2af"` | Diff file headers (`diff --git`, `---`, `+++`) and `:diff` modal border |
| `diff_context` | `"#9399b2"` | Unchanged context lines around diff hunks |

## Example Override (Light Terminal)

```text
color ui_text "black"
color ui_divider "gray"
color ui_panel_bg "reset"
color ui_selected_fg "white"
color ui_selected_bg "blue"
color ui_search_match_fg "black"
color chat_bg "reset"
color chat_input_bg "reset"
color chat_selected_bg "light_gray"
color modal_selected_fg "black"
color chat_user_text "reset"
color chat_agent_text "reset"
color chat_thinking_text "reset"
color chat_system_text "reset"
color status_bar_bg "reset"
color status_bar_agent "black"
color status_bar_model "blue"
color markdown_code "#875f00"
color syntax_plain "reset"
```
