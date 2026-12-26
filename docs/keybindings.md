# Keybindings & Commands

TUI shortcuts and `:` command-line aliases are configured in
`~/.config/devacp/devacprc` using mutt-style `bind`, `unbind`, `command`, and
`uncommand` directives layered on top of the built-in `src/rc/default.rc`
(see also [Configuration](configuration.md)).

## Command Minibuffer (`:`) & Unified Layout

Every view (`chat`, `transcript`, `index`, `memories`) shares the same 4-band
layout:

1. **Content:** transcript (+ floating pickers/modals) or Sessions/Memories table
2. **Divider:** contextual mode hints, turn spinner, or search match counter
3. **Input / Minibuffer:** soft-wrapping editor with full cursor navigation
   - In `chat`, this is the agent prompt (plain text, `@path`, and remote ACP
     agent `/slash` commands — never intercepted by local `devacp` commands).
   - Pressing `Ctrl+x Ctrl+p` (globally) or `:` (in `transcript`, `index`, or
     `memories`) switches this band to the `:` command minibuffer with a
     distinct `ui_command_gutter` color and keeps any unsent chat draft intact.
   - Inline prompts (`/` transcript search, `|` pipe, `Limit:`, and `Tags:`)
     use the same minibuffer widget; when idle in `index`/`memories`, this row
     serves as the echo bar for status and error messages.
4. **Status Bar:** permanently visible at the bottom row.

Inside the `:` command minibuffer you can run:

- Registered command aliases (`:memories`, `:agent-popup`, `:q`, `:title Fix a; b`)
- Internal `%`-commands and `;`-separated chains (`:%mark-delete; %expunge`)
- Direct `devacprc` directives (`:set show_thoughts = false`, `:color ui_accent cyan`, `:source "theme.rc"`)

`Esc` strictly cancels or closes the current layer (closing an autocomplete
popup, minibuffer, or modal; cancelling active generation in `chat`; returning
from `transcript` or `index`/`memories` to `chat`). It never opens a new screen.

`F2` (`%sessions`) and `F3` (`%memories`) toggle the Sessions and Memories
index views globally; pressing the active view's hotkey again returns to `chat`
when a session is open.

## Syntax

```text
bind <contexts> <key_or_chord> <commands> [description]
unbind <contexts> <key_or_chord|*>
command <name> <commands> [description]
uncommand <name>
```

- `<contexts>` is a comma-separated list of `chat`, `transcript`, `index`,
  `memories`, `global`, or `all` (alias for `chat,transcript,index,memories`).
- `<key_or_chord>` is a single key (`"F1"`, `"Ctrl+S"`) or space-separated
  chord (`"g g"`, `"Ctrl+D N"`) matched within `chord_timeout_ms` (default
  `1000`) inside the active context.
- `<commands>` is a single internal `%`-command or a `;`-separated chain,
  compiled and validated at config load time. No separate `macro` directive is
  needed.
- `[description]` is optional; when omitted, `"without description"` is shown
  in the dynamically generated `F1` help modal.
- Command names in `command` / `uncommand` omit any leading `/`, `:`, or `%`.
- Trailing arguments typed after a `:` command alias (e.g.
  `:title Fix a; b`) are appended directly to the last command call without
  re-splitting on `;`.
- Remote ACP agent `/slash` commands are forwarded directly from the Chat
  prompt with no `//` escaping required.

### Examples

```text
bind index "X" "%mark-delete; %expunge" "Delete and expunge selected"
bind chat "Ctrl+Y" "%copy code" "Copy last code block"
bind global "F2" "%help" "Toggle help overlay"
command forget "%permissions reset" "Revoke all session MCP permissions"
command raw "%set message_format = raw" "Switch transcript to raw mode"
```

## Context Resolution Order

1. Active context (`chat`, `transcript`, `index`, or `memories`)
2. `global` fallback
3. Plain text editing (only in `chat`)

Active minibuffer inputs (`:`, `/`, `|`, `Limit:`, `Tags:`) and modal text
fields share the `chat` text-editing bindings and kill buffer (plus
`HistoryPrev`/`HistoryNext` in the minibuffer and `MemoryEditor`); other
bindings and chords are consumed by the active minibuffer or autocomplete
popup.

## Internal `%`-Commands

- **Global, pickers & runtime configuration:**
  `%quit`, `%quit-or-cancel`, `%cancel`, `%help`, `%command-line`, `%sessions`,
  `%memories`, `%toggle-index-mode`, `%return-to-chat`, `%agent-popup`,
  `%model-popup`, `%mode-popup`, `%sandbox-popup`, `%refs-popup`,
  `%config-popup`, `%folder-popup`, `%plan-popup`, `%plan-toggle`, `%login`,
  `%set`,
  `%unset`, `%reset`, `%toggle`, `%bind`, `%unbind`, `%command`, `%uncommand`,
  `%color`, `%source`, `%logout`
- **Chat & session:**
  `%submit`, `%newline`, `%external-editor`, `%focus-transcript`,
  `%scroll-up [N]`, `%scroll-down [N]`, `%history-prev`, `%history-next`,
  `%clear`, `%new-chat`, `%copy [code]`, `%fork`, `%title [text]`, `%tag [mods...]`,
  `%repo`, `%diff`, `%shell`, `%brief`, `%rollback [force]`,
  `%permissions [list|reset|remove <N>]`, `%attach [path|clear]`, `%thoughts`,
  `%message-format [markdown|raw]`, `%send <text>`
- **Prompt / text editing** (also active in minibuffer and modal text inputs):
  `%move-left`, `%move-right`, `%move-word-left`, `%move-word-right`,
  `%move-line-start`, `%move-line-end`, `%move-input-start`, `%move-input-end`,
  `%backspace`, `%delete-char`, `%delete-word-backward`,
  `%delete-subword-backward`, `%delete-word-forward`, `%kill-line-end`,
  `%kill-line-start`, `%clear-input`, `%transpose-chars`, `%yank`
- **Transcript selection mode:**
  `%exit-transcript`, `%select-prev`, `%select-next`, `%select-first`,
  `%select-last`, `%open-item`, `%search-transcript`, `%search-next`,
  `%search-prev`, `%copy-selected`, `%pipe-selected`, `%fork-selected`,
  `%toggle-exclude-selected`, `%delete-selected`
- **Sessions & Memories Index:**
  `%index-up`, `%index-down`, `%index-page-up [N]`, `%index-page-down [N]`,
  `%index-top`, `%index-bottom`, `%index-open`, `%index-new`, `%index-edit`,
  `%index-fork`, `%index-tag`, `%index-limit`, `%index-sort`, `%mark-delete`,
  `%unmark-delete`, `%expunge`

Press `F1` (or `?` in Index) to view the live, scrollable list of active
bindings and registered `:` commands.

## Supported Modifiers & Key Names

- **Modifiers** (combined with `+`): `Ctrl` (`Control`), `Alt` (`Meta`,
  `Option`), `Shift`
- **Function keys**: `F1`..`F24`
- **Named keys & aliases**: `Enter` (`Return`, `Ret`, `Cr`), `Esc` (`Escape`),
  `Tab`, `BackTab` (`Shift+Tab`), `Backspace` (`Bs`), `Delete` (`Del`),
  `Insert` (`Ins`), `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PgUp`
  (`PageUp`, `Page_Up`, `Page-Up`), `PgDn` (`PgDown`, `PageDown`, `Page_Down`,
  `Page-Down`), `Space`
- **Single characters**: any printable character, including `"+"` and
  `"Ctrl++"`
