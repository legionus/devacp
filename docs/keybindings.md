# Keybindings & Commands

TUI shortcuts are configured under the `[keybindings]` table in
`./devacp.toml` or `~/.config/devacp/config.toml` (see also
[Configuration](configuration.md)).

## TOML Syntax

Each action accepts:

- a single key string (`help = "F2"`),
- a chord string (`view_diff = "Ctrl+D N"` — keys separated by spaces, pressed
  in sequence within `chord_timeout_ms`),
- an array of keys (`newline = ["Shift+Enter", "Alt+Enter", "Ctrl+J"]`), or
- an empty array to unbind (`toggle_thoughts = []`).

Partial `[keybindings]` overrides keep built-in defaults for all omitted
actions. At config load time, `devacp` validates that no two actions share the
same normalized key combination.

### Chord Bindings

A chord is a sequence of key combinations separated by spaces (e.g.
`"Ctrl+D N"`). The keys must be pressed in order within `chord_timeout_ms`
milliseconds (default 1000) of each other. Chords are resolved centrally in the
key event dispatcher, so they work uniformly across the chat, index, and modal
views.

**Collision policy (fire-immediately):** if a chord's first key is also a solo
binding for another action, the solo binding fires immediately and the chord is
effectively unreachable. Avoid binding a chord whose first key is already a
solo binding.

## Actions & Defaults

| Action | Default | Description |
|---|---|---|
| `quit_or_cancel` | `"Ctrl+C"` | Cancel active generation, or quit when idle (also active in modals) |
| `cancel` | `"Esc"` | Cancel active generation, close popup, or return from Chat to Sessions Index |
| `help` | `"F1"` | Toggle the keybindings & help popup |
| `submit` | `"Enter"` | Send prompt or run local slash command |
| `newline` | `["Shift+Enter", "Alt+Enter", "Ctrl+J"]` | Insert a newline into the prompt |
| `scroll_up` | `"PgUp"` | Scroll transcript up (10 lines); mouse wheel also scrolls |
| `scroll_down` | `"PgDn"` | Scroll transcript down (10 lines); mouse wheel also scrolls |
| `history_prev` | `"Up"` | Previous prompt in input history |
| `history_next` | `"Down"` | Next prompt in input history |
| `mode_picker` | `"Ctrl+M"` | Open ACP mode selector popup |
| `model_picker` | `"Ctrl+O"` | Open ACP model selector popup |
| `agent_picker` | `"Ctrl+G"` | Open ACP agent preset selector popup (seamless handoff) |
| `sandbox_picker` | `"Ctrl+S"` | Open sandbox preset selector popup (hot-swap or disable) |
| `refs_picker` | `"Ctrl+R"` | Show read-only reference repositories popup (`/refs`) |
| `toggle_thoughts` | `"Ctrl+T"` | Show/hide agent thinking blocks |
| `sessions_index` | `"Ctrl+B"` | Toggle between Chat view and the Sessions & Memories Index |
| `external_editor` | `"Ctrl+E"` | Edit current prompt or Memory content in `$VISUAL` / `$EDITOR` |
| `view_diff` | `"Ctrl+D"` | View working-tree `git diff` in `$GIT_PAGER` / `$PAGER` (`less -R`) |
| `rollback_checkpoint` | `"Ctrl+Z"` | Revert working tree to last agent checkpoint (blocks on external edits unless forced) |
| `edit_brief` | `"Ctrl+N"` | Edit persistent `task-brief` note in `$VISUAL` / `$EDITOR` |
| `chord_timeout_ms` | `1000` | Max milliseconds between keys in a chord sequence |

### `Shift+Enter` and Terminal Compatibility

Legacy terminals send the same `\r` byte for `Enter` and `Shift+Enter`. On
startup, `devacp` checks `supports_keyboard_enhancement()` and enables the
Kitty keyboard protocol flag `DISAMBIGUATE_ESCAPE_CODES` when supported (and
restores it on exit or panic). Where the terminal or multiplexer does not pass
through `CSI 13;2u`, `Alt+Enter` and `Ctrl+J` remain bound to `newline` by
default.

## Supported Modifiers & Key Names

- **Modifiers** (combined with `+`): `Ctrl` (`Control`), `Alt` (`Meta`,
  `Option`), `Shift`
- **Function keys**: `F1`..`F24`
- **Named keys & aliases**:
  - `Enter` (`Return`, `Ret`, `Cr`)
  - `Esc` (`Escape`)
  - `Tab`, `BackTab` (`Shift+Tab`)
  - `Backspace` (`Bs`)
  - `Delete` (`Del`), `Insert` (`Ins`)
  - `Up`, `Down`, `Left`, `Right`
  - `Home`, `End`
  - `PgUp` (`PageUp`, `Page_Up`, `Page-Up`)
  - `PgDn` (`PgDown`, `PageDown`, `Page_Down`, `Page-Down`)
  - `Space`
- **Single characters**: any printable character, including `"+"` and
  `"Ctrl++"`

## Chat Transcript Selection Mode

Press **`Tab`** in the chat input box (without modifying active input text) to
focus the conversation transcript and select individual user/assistant messages:

- `j` / `k` or `Down` / `Up` — Move selection between messages (`g`/`G` for first/last).
- `y` — Copy the selected message text cleanly to the clipboard (using configured `clipboard_command`, or auto-detected `wl-copy`/`xclip`/`xsel`/`pbcopy`, plus OSC 52) without gutters, frames, or scrollbars.
- `|` — Pipe the selected message text into a user-typed shell command (`sh -c`, e.g. `cat > /tmp/z` or `wc -l`) in the repository directory (`Up`/`Down` for pipe history, non-interactive with bounded output and a 30s timeout).
- `f` — Fork a new child session up to and including the selected message.
- `x` or `Space` — Toggle excluding the selected message from agent context (rebuilds the ACP session before the next prompt).
- `d` — Delete the selected message from the session and SQLite history (rebuilds the ACP session before the next prompt).
- `Tab`, `i`, or `Esc` — Return focus to the chat input box.

## Sessions & Memories Index (Mutt-Style) Controls

- **Switch View Mode:** `1` switches to **Sessions**, `2` switches to
  **Memories**, `M` toggles between them (or `/sessions` / `/memory` from Chat).
- **Navigation:** `j`/`k` or `Up`/`Down`, `PgUp`/`PgDn`, `g`/`Home`, `G`/`End`.
- **Repository folder:** `c` opens the Folder Picker modal to filter the list by
  repository (or show all repositories).
- **Agent switching:** `a` (or `agent_picker`, default `Ctrl+G`) opens the Agent
  Picker modal to switch between discovered agent presets without
  restarting `devacp`. Opening a saved session from the Index automatically
  switches to that session's recorded `last_agent` if the preset exists.
- **Sandbox switching:** `sandbox_picker` (default `Ctrl+S`) opens the Sandbox
  Picker modal to switch between discovered sandbox presets or select `(none)`
  to disable; switching hot-swaps the sandbox (and notifies the agent on the
  next prompt in `edit` mode) without restarting the ACP agent or MCP server.
- **Open / Create / Edit / Fork:** `Enter` opens the selected session (or the
  Memory Viewer popup in Memories view); `m`
  or `n` is context-dependent (`Sessions`: starts a new chat session;
  `Memories`: opens the inline Memory Editor modal to create a note); `e` edits
  the selected memory note (from the Memories table or `MemoryViewer`); `f`
  forks the selected session as a child thread.
- **Memory Editor & External Editor:** Inside the Memory Editor modal, use
  `Tab`/`Shift+Tab` to move across `Key`, `Title`, `Tags`, and `Content`,
  `Ctrl+S` to save, `external_editor` (`Ctrl+E`) to edit the Markdown body in
  `$VISUAL`/`$EDITOR`, and `Esc` to cancel. `external_editor` (`Ctrl+E`) also
  works in Chat to compose prompts in `$VISUAL`/`$EDITOR`.
- **Tags:** `T` opens the inline `Tags:` prompt to edit tags on the selected
  session or memory note.
- **Delete & Expunge:** `d` marks/unmarks the selected session or memory note
  for deletion, `u` unmarks, `$` expunges marked items from SQLite.
- **Limit & Sort:** `l` or `/` enters filter mode (`~a` agent, `~r` repo,
  `~m` model, `~t` tag, `~k` memory key, `~s` memory source, `~b` full-text body,
  plus free text); `o` cycles sort order.
- **Help / Back:** `help` (`F1`) or `?` opens context help; `sessions_index`
  (`Ctrl+B`) returns to an open chat session; `quit_or_cancel` (`Ctrl+C`) exits.

## Modal Controls & Slash Commands

- **Permission popup:** `Up`/`Down` (or `k`/`j`) + `Enter`, number keys
  `1..9`, or `cancel` (`Esc`) to reject.
- **Mode / Model / Agent / Sandbox / Folder picker:** `Up`/`Down` (or `k`/`j`) + `Enter` to
  apply, or `cancel` (`Esc`) to close.
- **Refs popup:** `refs_picker` (default `Ctrl+R`) or `/refs` opens a read-only
  table of attached reference repositories (name, git state, sandbox mount,
  description); `Up`/`Down` (or `k`/`j`) move the highlight, and `Esc`, `Enter`,
  or `q` close it. When no reference repositories are attached, a notice is
  printed in the chat instead.
- **Memory viewer:** `Up`/`Down`/`j`/`k`/`PgUp`/`PgDn` to scroll,
  `Esc`/`Enter`/`q` to close.
- **Help popup:** `help` (`F1`), `cancel` (`Esc`), `Enter`, or `q` to close.
- **Local slash commands:** `/help`, `/agent`, `/mode`,
  `/model`, `/thoughts`, `/message_format [markdown|raw]`, `/copy [code]`,
  `/repo`, `/refs`, `/diff`, `/rollback [force]`, `/brief`, `/title <text>`,
  `/tag [+|-tag ...]`, `/fork`, `/sessions`, `/memory`, `/clear`, `/quit`
  (`/exit`). Any other `/command` (such as `/plan` or `/compact`) is forwarded
  to the ACP agent.
