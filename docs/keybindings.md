# Keybindings & Commands

TUI shortcuts and `:` command-line aliases are configured in
`~/.config/devacp/devacprc` using mutt-style `bind`, `unbind`, `command`, and
`uncommand` directives layered on top of the built-in `src/rc/default.rc`
(see also [Configuration](configuration.md)).

## Command Minibuffer (`:`) & Views

For the 4-band layout diagram, chat input behaviors, minibuffer modes, filter modifiers (`~a..~s`), and modal controls, see [TUI Guide](tui.md).

In `chat`, input starting with `/<skill>` expands a matching skill from `skills_dir` locally; all other `/slash` commands are forwarded verbatim to the remote ACP agent without `//` escaping.

Opening the `:` command minibuffer (`:command-line`; see default bindings below) keeps any unsent chat draft intact. Inside `:` you can run:

- Registered command aliases (`:memories`, `:agent-popup`, `:q`, `:title Fix a; b`)
- Internal `%`-commands directly without `%` (e.g. `:focus-transcript`) or with `%` in `;`-separated chains (`:%mark-delete; %expunge`)
- Direct `devacprc` directives (`:set show_thoughts = false`, `:color ui_accent cyan`, `:source "theme.rc"`)

`:cancel` closes or cancels only the topmost layer; `:sessions` and `:memories` toggle the Sessions and Memories index views globally.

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
  in the dynamically generated `:help` overlay.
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

The tables below are generated from [src/rc/default.rc](../src/rc/default.rc) and [src/rc/commands.rs](../src/rc/commands.rs) via `python3 contrib/gen-docs.py` (keybindings alone can also be regenerated with `python3 contrib/gen-keybindings-doc.py`).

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
| `:reconnect` | `%reconnect` | Reconnect or restart active runtime [agent\|sandbox\|all] |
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

The tables below are generated from [src/rc/commands.rs](../src/rc/commands.rs) via `python3 contrib/gen-docs.py`.

<!-- BEGIN GENERATED COMMANDS (contrib/gen-docs.py) -->

### Global / pickers / runtime configuration

| Command | Description |
| --- | --- |
| `%quit` | Exit devacp |
| `%quit-or-cancel` | Cancel active turn or quit |
| `%cancel` | Cancel active turn or exit transcript |
| `%help` | Toggle keybindings & help overlay |
| `%command-line` | Open command input |
| `%sessions` | Open sessions index |
| `%memories` | Open memories index |
| `%toggle-index-mode` | Toggle sessions / memories view |
| `%return-to-chat` | Return to active chat session |
| `%agent-popup` | Open ACP agent selector |
| `%model-popup` | Open ACP model selector |
| `%mode-popup` | Open ACP mode selector |
| `%sandbox-popup` | Open sandbox preset selector |
| `%refs-popup` | Show reference repositories popup |
| `%config-popup` | Inspect or change session config options |
| `%folder-popup` | Open repository folder picker |
| `%login` | Authenticate with active ACP agent |
| `%logout` | Log out from active ACP v2 agent |
| `%reconnect` | Reconnect or restart active runtime [agent\|sandbox\|all] |
| `%set` | Set a configuration option |
| `%unset` | Unset a configuration option |
| `%reset` | Reset a configuration option to default |
| `%toggle` | Toggle a boolean configuration option |
| `%bind` | Bind a key or chord |
| `%unbind` | Unbind a key, chord, or '*' |
| `%command` | Register a command alias |
| `%uncommand` | Remove a registered command alias |
| `%color` | Set a theme color |
| `%source` | Source a devacprc configuration file |

### Chat / session

| Command | Description |
| --- | --- |
| `%submit` | Submit chat prompt |
| `%newline` | Insert newline in chat prompt |
| `%external-editor` | Edit prompt in $VISUAL / $EDITOR |
| `%focus-transcript` | Focus transcript for selection |
| `%scroll-up` | Scroll transcript up |
| `%scroll-down` | Scroll transcript down |
| `%history-prev` | Previous input line or history entry |
| `%history-next` | Next input line or history entry |
| `%history-search` | Reverse search prompt history |
| `%clear` | Clear the transcript |
| `%copy` | Copy last message or code block |
| `%fork` | Fork the current session |
| `%title` | Get or set session title |
| `%tag` | List or modify session tags |
| `%repo` | Show repository info |
| `%diff` | View working tree git diff in $PAGER |
| `%shell` | Open interactive shell in active sandbox |
| `%brief` | Edit task brief note in $VISUAL / $EDITOR |
| `%rollback` | Roll back last agent checkpoint |
| `%rewind-popup` | Open interactive checkpoint rewind picker |
| `%permissions` | List or revoke MCP permission rules |
| `%permissions-popup` | Open interactive MCP permissions picker |
| `%attach` | Attach repository file/image to prompt |
| `%paste-attachment` | Paste clipboard image as attachment |
| `%thoughts` | Toggle reasoning visibility |
| `%plan-popup` | Open session plans viewer |
| `%plan-toggle` | Cycle plan banner mode |
| `%context-popup` | Open context window usage breakdown |
| `%message-format` | Get or set message format markdown\|raw |
| `%send` | Send prompt text to active agent |
| `%new-chat` | Open a new empty chat session |
| `%cycle-mode` | Cycle to next ACP mode |
| `%stash-prompt` | Stash or restore chat prompt draft |

### Prompt / text editing

| Command | Description |
| --- | --- |
| `%move-left` | Move cursor one character left |
| `%move-right` | Move cursor one character right |
| `%move-word-left` | Move cursor one word left |
| `%move-word-right` | Move cursor one word right |
| `%move-line-start` | Move cursor to start of line |
| `%move-line-end` | Move cursor to end of line |
| `%move-input-start` | Move cursor to start of input |
| `%move-input-end` | Move cursor to end of input |
| `%backspace` | Delete character before cursor |
| `%delete-char` | Delete character at cursor |
| `%delete-word-backward` | Kill whitespace-delimited word before cursor |
| `%delete-subword-backward` | Kill word segment before cursor |
| `%delete-word-forward` | Kill word after cursor |
| `%kill-line-end` | Kill from cursor to end of line |
| `%kill-line-start` | Kill from start of line to cursor |
| `%clear-input` | Kill entire input buffer |
| `%transpose-chars` | Transpose characters around cursor |
| `%yank` | Paste text from kill buffer |

### Transcript selection mode

| Command | Description |
| --- | --- |
| `%exit-transcript` | Return focus to chat input |
| `%select-prev` | Select previous transcript message |
| `%select-next` | Select next transcript message |
| `%select-first` | Select first transcript message |
| `%select-last` | Select last transcript message |
| `%open-item` | View selected message details |
| `%search-transcript` | Search transcript messages |
| `%search-next` | Jump to next search match |
| `%search-prev` | Jump to previous search match |
| `%copy-selected` | Copy selected message to clipboard |
| `%copy-code-selected` | Copy code block from selected message |
| `%pipe-selected` | Pipe selected message to shell command |
| `%fork-selected` | Fork session up to selected message |
| `%toggle-exclude-selected` | Exclude/include message in context |
| `%delete-selected` | Delete selected message |

### Index & Memories

| Command | Description |
| --- | --- |
| `%index-up` | Move index cursor up |
| `%index-down` | Move index cursor down |
| `%index-page-up` | Move index cursor one page up |
| `%index-page-down` | Move index cursor one page down |
| `%index-top` | Jump to first index row |
| `%index-bottom` | Jump to last index row |
| `%index-open` | Open selected session or memory |
| `%index-new` | Create new session or memory note |
| `%index-edit` | Edit selected memory note |
| `%index-fork` | Fork selected session |
| `%index-tag` | Edit tags on selected item |
| `%index-limit` | Filter index rows |
| `%index-sort` | Cycle index sort order |
| `%mark-delete` | Mark selected item for deletion |
| `%unmark-delete` | Unmark selected item |
| `%expunge` | Expunge marked items from SQLite |

<!-- END GENERATED COMMANDS -->

Run `:help` (see default bindings above) to view the live, scrollable list of active bindings and registered `:` commands. Press `/` inside `:help` to search with live match highlighting and `n` / `N` to jump between matches.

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
