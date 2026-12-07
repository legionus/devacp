# Keybindings & Commands

TUI shortcuts are configured under the `[keybindings]` table in
`./devacp.toml` or `~/.config/devacp/config.toml` (see also
[Configuration](configuration.md)).

## TOML Syntax

Each action accepts:

- a single key string (`help = "F2"`),
- an array of keys (`newline = ["Shift+Enter", "Alt+Enter", "Ctrl+J"]`), or
- an empty array to unbind (`toggle_thoughts = []`).

Partial `[keybindings]` overrides keep built-in defaults for all omitted
actions. At config load time, `devacp` validates that no two actions share the
same normalized key combination.

## Actions & Defaults

| Action | Default | Description |
|---|---|---|
| `quit_or_cancel` | `"Ctrl+C"` | Cancel active generation, or quit when idle (also active in modals) |
| `cancel` | `"Esc"` | Cancel active generation, or close active modal / cancel permission request |
| `help` | `"F1"` | Toggle the keybindings & help popup |
| `submit` | `"Enter"` | Send prompt or run local slash command |
| `newline` | `["Shift+Enter", "Alt+Enter", "Ctrl+J"]` | Insert a newline into the prompt |
| `scroll_up` | `"PgUp"` | Scroll transcript up (10 lines); mouse wheel also scrolls |
| `scroll_down` | `"PgDn"` | Scroll transcript down (10 lines); mouse wheel also scrolls |
| `history_prev` | `"Up"` | Previous prompt in input history |
| `history_next` | `"Down"` | Next prompt in input history |
| `mode_picker` | `"Ctrl+M"` | Open ACP mode selector popup |
| `model_picker` | `"Ctrl+O"` | Open ACP model selector popup |
| `toggle_thoughts` | `"Ctrl+T"` | Show/hide agent thinking blocks |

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

## Modal Controls & Slash Commands

- **Permission popup:** `Up`/`Down` (or `k`/`j`) + `Enter`, number keys
  `1..9`, or `cancel` (`Esc`) to reject.
- **Mode / Model picker:** `Up`/`Down` (or `k`/`j`) + `Enter` to apply, or
  `cancel` (`Esc`) to close.
- **Help popup:** `help` (`F1`), `cancel` (`Esc`), `Enter`, or `q` to close.
- **Local slash commands:** `/help`, `/mode [id]`, `/model [id]`, `/thoughts`,
  `/repo`, `/sessions`, `/clear`, `/quit` (`/exit`). Any other `/command` (such
  as `/plan` or `/compact`) is forwarded to the ACP agent.
