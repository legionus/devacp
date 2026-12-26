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

## Default Keybindings & Command Aliases

The tables below are generated from [src/rc/default.rc](../src/rc/default.rc)
via `python3 contrib/gen-keybindings-doc.py`.

<!-- BEGIN GENERATED KEYBINDINGS (contrib/gen-keybindings-doc.py) -->

### Global bindings (fallback when active context has no match)

| Key | Command | Description |
| --- | --- | --- |
| `Ctrl+c` | `%quit-or-cancel` | Cancel active generation, or quit when idle |
| `F1` | `%help` | Toggle keybindings & help overlay |
| `F2` | `%sessions` | Toggle Sessions Index |
| `F3` | `%memories` | Toggle Memories Index |
| `Ctrl+x Ctrl+p` | `%command-line` | Open command input |
| `Ctrl+o a` | `%agent-popup` | Open ACP agent selector |
| `Ctrl+o s` | `%sandbox-popup` | Open sandbox preset selector |
| `Ctrl+o p` | `%permissions-popup` | Open interactive MCP permissions picker |

### Chat input bindings

| Key | Command | Description |
| --- | --- | --- |
| `Esc` | `%cancel` | Cancel active generation |
| `Enter` | `%submit` | Send prompt |
| `Shift+Enter`, `Alt+Enter`, `Ctrl+J` | `%newline` | Insert newline in prompt |
| `PgUp` | `%scroll-up` | Scroll transcript up |
| `PgDn` | `%scroll-down` | Scroll transcript down |
| `Up`, `Ctrl+p` | `%history-prev` | Navigate to previous input or history entry |
| `Down`, `Ctrl+n` | `%history-next` | Navigate to next input or history entry |
| `Ctrl+r` | `%history-search` | Reverse search prompt history |
| `Ctrl+b` | `%move-left` | Move cursor one character left |
| `Ctrl+f` | `%move-right` | Move cursor one character right |
| `Ctrl+Left` | `%move-word-left` | Move cursor one word left |
| `Ctrl+Right` | `%move-word-right` | Move cursor one word right |
| `Ctrl+a` | `%move-line-start` | Move cursor to start of line |
| `Ctrl+e` | `%move-line-end` | Move cursor to end of line |
| `Ctrl+Home` | `%move-input-start` | Move cursor to start of input |
| `Ctrl+End` | `%move-input-end` | Move cursor to end of input |
| `Ctrl+h` | `%backspace` | Delete character before cursor |
| `Ctrl+d` | `%delete-char` | Delete character at cursor |
| `Ctrl+w` | `%delete-word-backward` | Kill word before cursor (whitespace) |
| `Ctrl+Backspace` | `%delete-subword-backward` | Kill word segment before cursor |
| `Ctrl+Delete` | `%delete-word-forward` | Kill word after cursor |
| `Ctrl+k` | `%kill-line-end` | Kill from cursor to end of line |
| `Ctrl+u` | `%kill-line-start` | Kill from start of line to cursor |
| `Ctrl+t` | `%transpose-chars` | Transpose characters around cursor |
| `Ctrl+y` | `%yank` | Paste text from kill buffer |
| `Ctrl+v` | `%paste-attachment` | Paste clipboard image as attachment |
| `Ctrl+o m` | `%mode-popup` | Open ACP mode selector |
| `Ctrl+o o` | `%model-popup` | Open ACP model selector |
| `Ctrl+o r` | `%refs-popup` | Show reference repositories popup |
| `Ctrl+o c` | `%context-popup` | Open context window usage breakdown |
| `Ctrl+x Ctrl+t` | `%toggle show_thoughts` | Toggle thinking/reasoning blocks |
| `Ctrl+x Ctrl+o` | `%toggle collapse_tools` | Toggle collapsed read-only tool groups |
| `F4` | `%plan-popup` | Open session plans viewer |
| `Ctrl+x Ctrl+e` | `%external-editor` | Edit prompt in $VISUAL / $EDITOR |
| `Ctrl+x Ctrl+d` | `%diff` | View working tree git diff in modal |
| `Ctrl+x Ctrl+z` | `%rewind-popup` | Open interactive checkpoint rewind picker |
| `Ctrl+x Ctrl+n` | `%new-chat` | Open a new empty chat session |
| `Shift+Tab` | `%cycle-mode` | Cycle to next ACP mode |
| `Ctrl+s` | `%stash-prompt` | Stash or restore chat prompt draft |
| `Tab` | `%focus-transcript` | Focus transcript for message selection |

### Transcript selection bindings

| Key | Command | Description |
| --- | --- | --- |
| `Esc`, `Tab`, `i` | `%exit-transcript` | Return focus to chat input |
| `:` | `%command-line` | Open command input |
| `Enter` | `%open-item` | View selected message details |
| `/` | `%search-transcript` | Search transcript messages |
| `n` | `%search-next` | Jump to next search match |
| `N` | `%search-prev` | Jump to previous search match |
| `Up`, `k` | `%select-prev` | Select previous message |
| `Down`, `j` | `%select-next` | Select next message |
| `Home`, `g` | `%select-first` | Select first message |
| `End`, `G` | `%select-last` | Select last message |
| `PgUp` | `%scroll-up` | Scroll transcript up |
| `PgDn` | `%scroll-down` | Scroll transcript down |
| `y` | `%copy-selected` | Copy selected message to clipboard |
| `c` | `%copy-code-selected` | Copy code block from selected message |
| `\|` | `%pipe-selected` | Pipe selected message to shell command |
| `x`, `Space` | `%toggle-exclude-selected` | Toggle excluding message from context |
| `d` | `%delete-selected` | Delete selected message |
| `f` | `%fork-selected` | Fork session up to selected message |
| `Ctrl+o m` | `%mode-popup` | Open ACP mode selector |
| `Ctrl+o o` | `%model-popup` | Open ACP model selector |
| `Ctrl+o r` | `%refs-popup` | Show reference repositories popup |
| `Ctrl+o c` | `%context-popup` | Open context window usage breakdown |
| `Ctrl+x Ctrl+t` | `%toggle show_thoughts` | Toggle thinking/reasoning blocks |
| `Ctrl+x Ctrl+o` | `%toggle collapse_tools` | Toggle collapsed read-only tool groups |
| `F4` | `%plan-popup` | Open session plans viewer |
| `Ctrl+x Ctrl+d` | `%diff` | View working tree git diff in modal |
| `Ctrl+x Ctrl+z` | `%rewind-popup` | Open interactive checkpoint rewind picker |
| `Ctrl+x Ctrl+n` | `%new-chat` | Open a new empty chat session |
| `Shift+Tab` | `%cycle-mode` | Cycle to next ACP mode |

### Sessions & Memories Index bindings

| Key | Command | Description |
| --- | --- | --- |
| `?`, `F1` | `%help` | Toggle keybindings & help overlay |
| `:` | `%command-line` | Open command input |
| `Esc` | `%return-to-chat` | Return to active chat session |
| `Up`, `k` | `%index-up` | Move cursor up |
| `Down`, `j` | `%index-down` | Move cursor down |
| `PgUp` | `%index-page-up` | Move cursor one page up |
| `PgDn` | `%index-page-down` | Move cursor one page down |
| `Home`, `g` | `%index-top` | Jump to first row |
| `End`, `G` | `%index-bottom` | Jump to last row |
| `c` | `%folder-popup` | Open repository folder picker |
| `a` | `%agent-popup` | Open ACP agent selector |
| `T` | `%index-tag` | Edit tags on selected item |
| `l`, `/` | `%index-limit` | Filter rows (~a ~r ~m ~t ~k ~s ~b) |
| `o` | `%index-sort` | Cycle sort order |
| `d` | `%mark-delete` | Mark selected item for deletion |
| `u` | `%unmark-delete` | Unmark selected item |
| `$` | `%expunge` | Expunge marked items from SQLite |
| `m`, `n` | `%index-new` | New session or memory note |
| `e` | `%index-edit` | Edit selected memory note |
| `f` | `%index-fork` | Fork selected session |
| `Enter` | `%index-open` | Open selected session or memory |

### Default command aliases (invoked via ':' command line)

| Alias | Command | Description |
| --- | --- | --- |
| `:quit`, `:q`, `:exit` | `%quit` | Exit devacp |
| `:help` | `%help` | Show help overlay |
| `:clear` | `%clear` | Clear the transcript |
| `:copy` | `%copy` | Copy last message to clipboard [code] |
| `:sessions` | `%sessions` | Open sessions index |
| `:memories` | `%memories` | Open memories index |
| `:fork` | `%fork` | Fork the current session |
| `:title` | `%title` | Get or set session title &lt;title&gt; |
| `:tag`, `:tags` | `%tag` | List or modify session tags [+tag -tag] |
| `:thoughts` | `%thoughts` | Toggle reasoning visibility |
| `:plan-popup` | `%plan-popup` | Open session plans viewer |
| `:plan-toggle` | `%plan-toggle` | Cycle plan banner mode |
| `:context` | `%context-popup` | Open context window usage breakdown |
| `:message_format` | `%message-format` | Get or set message format markdown\|raw |
| `:repo` | `%repo` | Show repository info |
| `:refs-popup` | `%refs-popup` | Show reference repositories popup |
| `:diff` | `%diff` | View working tree git diff [pager] |
| `:shell` | `%shell` | Open interactive shell in active sandbox |
| `:rollback` | `%rollback` | Roll back last agent checkpoint [force] |
| `:rewind` | `%rewind-popup` | Open interactive checkpoint rewind picker |
| `:permissions`, `:perms` | `%permissions` | List or revoke MCP permission rules [reset\|remove &lt;N&gt;] |
| `:permissions-popup` | `%permissions-popup` | Open interactive MCP permissions picker |
| `:attach` | `%attach` | Attach a repository file/image to next prompt &lt;path\|clear&gt; |
| `:brief` | `%brief` | Edit task-brief note in $EDITOR |
| `:new-chat` | `%new-chat` | Open a new empty chat session |
| `:mode-popup` | `%mode-popup` | Open ACP mode selector |
| `:model-popup` | `%model-popup` | Open ACP model selector |
| `:config-popup` | `%config-popup` | Inspect or change session config options |
| `:agent-popup` | `%agent-popup` | Open ACP agent selector |
| `:sandbox-popup` | `%sandbox-popup` | Open sandbox preset selector |
| `:folder-popup` | `%folder-popup` | Open repository folder picker |
| `:login`, `:auth` | `%login` | Authenticate with the active ACP agent |
| `:logout` | `%logout` | Log out from the active ACP v2 agent |
| `:set` | `%set` | Set a configuration option &lt;option&gt; = &lt;value&gt; |
| `:unset` | `%unset` | Unset a boolean or optional configuration option |
| `:reset` | `%reset` | Reset a configuration option to its default |
| `:toggle` | `%toggle` | Toggle a boolean configuration option |
| `:bind` | `%bind` | Bind a key or chord &lt;ctx&gt; &lt;key&gt; &lt;cmds&gt; [desc] |
| `:unbind` | `%unbind` | Unbind a key, chord, or '*' &lt;ctx&gt; &lt;key\|*&gt; |
| `:command` | `%command` | Register a command alias &lt;name&gt; &lt;cmds&gt; [desc] |
| `:uncommand` | `%uncommand` | Remove a registered command alias &lt;name&gt; |
| `:color` | `%color` | Set a theme color &lt;key&gt; &lt;color&gt; |
| `:source` | `%source` | Source a devacprc configuration file &lt;path&gt; |

<!-- END GENERATED KEYBINDINGS -->

## Internal `%`-Commands

- **Global, pickers & runtime configuration:**
  `%quit`, `%quit-or-cancel`, `%cancel`, `%help`, `%command-line`, `%sessions`,
  `%memories`, `%toggle-index-mode`, `%return-to-chat`, `%agent-popup`,
  `%model-popup`, `%mode-popup`, `%sandbox-popup`, `%refs-popup`,
  `%config-popup`, `%folder-popup`, `%plan-popup`, `%plan-toggle`,
  `%context-popup`, `%permissions-popup`, `%login`,
  `%set`,
  `%unset`, `%reset`, `%toggle`, `%bind`, `%unbind`, `%command`, `%uncommand`,
  `%color`, `%source`, `%logout`
- **Chat & session:**
  `%submit`, `%newline`, `%external-editor`, `%focus-transcript`,
  `%scroll-up [N]`, `%scroll-down [N]`, `%history-prev`, `%history-next`,
  `%history-search`,
  `%clear`, `%new-chat`, `%copy [code]`, `%fork`, `%title [text]`, `%tag [mods...]`,
  `%repo`, `%diff`, `%shell`, `%brief`, `%rollback [force]`, `%rewind-popup`,
  `%permissions [list|reset|remove <N>]`, `%attach [path|clear]`,
  `%paste-attachment`, `%thoughts`,
  `%message-format [markdown|raw]`, `%send <text>`, `%cycle-mode`,
  `%stash-prompt`
- **Prompt / text editing** (also active in minibuffer and modal text inputs):
  `%move-left`, `%move-right`, `%move-word-left`, `%move-word-right`,
  `%move-line-start`, `%move-line-end`, `%move-input-start`, `%move-input-end`,
  `%backspace`, `%delete-char`, `%delete-word-backward`,
  `%delete-subword-backward`, `%delete-word-forward`, `%kill-line-end`,
  `%kill-line-start`, `%clear-input`, `%transpose-chars`, `%yank`
- **Transcript selection mode:**
  `%exit-transcript`, `%select-prev`, `%select-next`, `%select-first`,
  `%select-last`, `%open-item`, `%search-transcript`, `%search-next`,
  `%search-prev`, `%copy-selected`, `%copy-code-selected`, `%pipe-selected`,
  `%fork-selected`,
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
