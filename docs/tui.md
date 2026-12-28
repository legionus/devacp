# TUI Guide

Launching `devacp` inside a git repository opens that workspace directly; `--index` (or `:sessions` / `:memories`) opens the Sessions & Memories Index. For default and custom keybindings see [Keybindings & Commands](keybindings.md).

## Layout & Focus Transitions

Every view shares the same 4-band layout:

```text
  ┌────────────────────────────────────────────────────────┐
  │ 1. Content (transcript + floating modals, or table)    │
  ├────────────────────────────────────────────────────────┤
  │ 2. Divider (focus hints, turn spinner, match counter)  │
  ├────────────────────────────────────────────────────────┤
  │ 3. Input / Minibuffer (prompt, ':', '/', '|', Limit:)  │
  ├────────────────────────────────────────────────────────┤
  │ 4. Status Bar (always visible; see status-bar.md)      │
  └────────────────────────────────────────────────────────┘

  Chat Input  ◄─── :focus-transcript / :exit-transcript ───►  Transcript Selection
      ▲                                                               │
      └─────────── :sessions / :memories / :return-to-chat ───────────┴──►  Sessions / Memories Index
```

Canceling (`:cancel`) closes or cancels only the topmost layer (autocomplete popup → minibuffer/modal → active generation → transcript/index back to chat).

## Chat Input Behaviors

| Input | Behavior |
| --- | --- |
| Plain text | Sent directly to the active ACP agent |
| `@path` | Fuzzy repository file picker; attaches selected file to the next prompt |
| `/<skill>` | Local skill expansion when name matches a skill in `skills_dir` |
| `/<other>` | Forwarded verbatim as a remote ACP agent `/slash` command (no escaping needed) |
| `!<cmd> [args...]` | Runs argv directly in the active sandbox as `user` (30s timeout, 32 KiB output logged as a system notice; blocked while generating or read-only) |
| Submit while busy | Queues up to 8 prompts; `:history-prev` pops a queued prompt back into the input for editing |
| Large paste | Collapses pastes of `>= 6` lines or `>= 400` chars into a compact paste chip |
| Clipboard image (`:paste-attachment`) | Pastes clipboard image as a pending prompt attachment (or `:attach <path>`) |

## Minibuffer Modes

Any internal `%`-command can also be run directly via `:` (without the leading `%`).

| Command | Mode | Notes |
| --- | --- | --- |
| `:command-line` | Command (`:`) | Runs aliases (`:q`), `%`-command chains (`:%mark-delete; %expunge`), or `devacprc` directives (`:set mouse = false`); preserves unsent chat draft |
| `:search-transcript` | Search (`/`) | Highlights matching substrings with `ui_search_match`; `:search-next` / `:search-prev` jump between matches |
| `:pipe-selected` | Pipe (`\|`) | Pipes selected message via `stdin` to a shell command (bounded, sanitized, timeout-limited) |
| `:index-limit` | Limit (`Limit:`) | Filters visible sessions or memory rows (syntax below) |
| `:index-tag` | Tags (`Tags:`) | Edits tags on the selected session or memory note |

## Index Filter Modifiers

Tokens are whitespace-separated and combinable:

| Token | Matches | Scope |
| --- | --- | --- |
| `~a <val>` | Agent name | Sessions |
| `~r <val>` | Repository | Sessions & Memories |
| `~m <val>` | Model | Sessions |
| `~b <val>` | Message/note body (FTS5) | Sessions & Memories |
| `~t <val>` | Tag | Sessions & Memories |
| `~k <val>` | Memory key | Memories |
| `~s <val>` | Memory source | Memories |
| `<text>` | Free-text search | Sessions & Memories |

## Modals & Popups

| Modal | Command | Purpose |
| --- | --- | --- |
| Agent Picker | `:agent-popup` | Switch agent, build missing Podman recipe, or upgrade an existing recipe image |
| Sandbox Picker | `:sandbox-popup` | Hot-swap active sandbox (including none) without restarting the agent |
| Mode Picker | `:mode-popup` | Select ACP mode (`:cycle-mode` cycles directly) |
| Model Picker | `:model-popup` | Select ACP model |
| Refs Popup | `:refs-popup` | Inspect attached read-only reference repositories |
| Context Breakdown | `:context` | Token usage, session metadata, and refreshable ACP account quotas/rate limits |
| Permissions Picker | `:permissions-popup` | Inspect configured `sandbox-allow` prefixes; revoke or reset session MCP rules (also `:permissions`) |
| Diff Viewer | `:diff` | In-app multi-file working-tree diff viewer with refresh; `:diff pager` opens external `$PAGER` |
| Rewind Picker | `:rewind` | Interactive checkpoint rollback (`:rollback [force]` rolls back latest) |
| Plans Viewer | `:plan-popup` | View session plans (`:plan-toggle` cycles banner mode: `compact`/`expanded`/`hidden`) |
| Config Picker | `:config-popup` | Inspect or change ACP session config options |
| Folder Picker | `:folder-popup` | Switch repository filter or workspace folder |
| Auth Dialog | `:login` / `:auth` | Authenticate with active ACP agent or launch preset `login-args` in terminal (`:logout` for ACP v2) |
| ACP Elicitation | agent-triggered | Interactive `form` and `url` confirmation dialogs |
| Memory Editor | `:index-edit` / `:index-new` | Create or edit repo memory note (supports opening in `$VISUAL`/`$EDITOR` via `:external-editor`) |

Modal-local controls are shown in each modal's title bar; default and custom keybindings live in [Keybindings & Commands](keybindings.md).

## Mouse Support (`set mouse = true`)

- Scroll wheel scrolls transcript, index tables, minibuffer, and scrollable modals (help, diff, context, viewers).
- Left-click selects transcript messages, index rows, or switches focus.
- Disable with `set mouse = false` if you prefer native terminal text selection.

## Agent Handoff

Switching agents mid-task via `:agent-popup` on the same repository preserves session state:

```text
  :agent-popup (select new agent)
     ├── Stop old agent process / container
     ├── Keep: sandbox, refs, checkpoints, compatible HTTP MCP server
     ├── Start new agent process / container
     └── Inject bounded <agent_handoff_context> brief into new session
```

If the new agent requires an incompatible MCP bind/advertise mode (for example switching between `host` and `bridge` Podman networking or `stdio`), only the MCP server is restarted.
