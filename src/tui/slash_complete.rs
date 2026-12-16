// SPDX-License-Identifier: GPL-2.0-or-later

//! Slash-command autocomplete for the chat input.
//!
//! When the user types `/` at the start of the input line, a popup lists the
//! available commands (local devacp commands plus agent-advertised modes and
//! models). The list is filtered with fuzzy matching (nucleo-matcher) and can
//! be navigated with Up/Down; Tab/Enter substitutes the selected command.

use nucleo_matcher::{Config, Matcher, Utf32Str};

/// A single slash command offered by the autocomplete popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Full command name including the leading `/`, e.g. `/model`.
    pub name: String,
    /// Short human-readable description shown next to the name.
    pub description: String,
    /// Optional argument hint, e.g. `<title>` or `markdown|raw`.
    pub args_hint: &'static str,
}

/// Static list of local devacp slash commands. Kept in sync with the match
/// arms in `AppState::handle_slash_or_prompt` (single source of truth for
/// names; descriptions live here to avoid touching that hot path).
pub fn local_commands() -> Vec<SlashCommand> {
    vec![
        SlashCommand { name: "/quit".into(), description: "Exit devacp".into(), args_hint: "" },
        SlashCommand { name: "/help".into(), description: "Show help overlay".into(), args_hint: "" },
        SlashCommand { name: "/clear".into(), description: "Clear the transcript".into(), args_hint: "" },
        SlashCommand { name: "/copy".into(), description: "Copy last message to clipboard".into(), args_hint: "[code]" },
        SlashCommand { name: "/sessions".into(), description: "Open sessions index".into(), args_hint: "" },
        SlashCommand { name: "/memory".into(), description: "Open memories index".into(), args_hint: "" },
        SlashCommand { name: "/fork".into(), description: "Fork the current session".into(), args_hint: "" },
        SlashCommand { name: "/title".into(), description: "Get or set session title".into(), args_hint: "<title>" },
        SlashCommand { name: "/tag".into(), description: "List or modify session tags".into(), args_hint: "[+tag -tag]" },
        SlashCommand { name: "/thoughts".into(), description: "Toggle reasoning visibility".into(), args_hint: "" },
        SlashCommand { name: "/message_format".into(), description: "Get or set message format".into(), args_hint: "markdown|raw" },
        SlashCommand { name: "/repo".into(), description: "Show repository info".into(), args_hint: "" },
        SlashCommand { name: "/refs".into(), description: "List reference repositories".into(), args_hint: "" },
        SlashCommand { name: "/diff".into(), description: "View current git diff in $PAGER".into(), args_hint: "" },
        SlashCommand { name: "/shell".into(), description: "Open interactive shell in active sandbox".into(), args_hint: "" },
        SlashCommand { name: "/rollback".into(), description: "Roll back last agent checkpoint".into(), args_hint: "[force]" },
        SlashCommand { name: "/permissions".into(), description: "List or revoke MCP permission rules".into(), args_hint: "[reset|remove <N>]" },
        SlashCommand { name: "/brief".into(), description: "Edit task-brief note in $EDITOR".into(), args_hint: "" },
        SlashCommand { name: "/mode".into(), description: "Switch agent mode".into(), args_hint: "[mode-id]" },
        SlashCommand { name: "/model".into(), description: "Switch model".into(), args_hint: "[model-id]" },
        SlashCommand { name: "/config".into(), description: "Inspect or change session config options".into(), args_hint: "" },
        SlashCommand { name: "/agent".into(), description: "Switch agent preset".into(), args_hint: "[agent]" },
        SlashCommand { name: "/login".into(), description: "Authenticate with the active ACP agent".into(), args_hint: "" },
    ]
}

/// Build the full command list: local commands plus agent-advertised modes
/// and models (rendered as `/mode <id>` / `/model <id>` suggestions).
pub fn all_commands(
    modes: &[crate::acp::types::ModeInfo],
    models: &[crate::acp::types::ModelInfo],
) -> Vec<SlashCommand> {
    let mut cmds = local_commands();
    for mode in modes {
        cmds.push(SlashCommand {
            name: format!("/mode {}", mode.id),
            description: mode.description.clone().unwrap_or_else(|| "Switch to agent mode".into()),
            args_hint: "",
        });
    }
    for model in models {
        cmds.push(SlashCommand {
            name: format!("/model {}", model.model_id),
            description: model
                .description
                .clone()
                .unwrap_or_else(|| "Switch to model".into()),
            args_hint: "",
        });
    }
    cmds
}

/// Fuzzy matcher over a command list. Rebuilt when the command set changes;
/// queries are cheap (synchronous, no worker threads).
pub struct SlashMatcher {
    commands: Vec<SlashCommand>,
    matcher: Matcher,
    /// Scratch buffers for non-ASCII grapheme conversion (needle and haystack
    /// must not share a buffer because both borrows live across the call).
    needle_buf: Vec<char>,
    haystack_buf: Vec<char>,
}

impl SlashMatcher {
    pub fn new(commands: Vec<SlashCommand>) -> Self {
        Self {
            commands,
            matcher: Matcher::new(Config::DEFAULT),
            needle_buf: Vec::new(),
            haystack_buf: Vec::new(),
        }
    }

    /// Match `query` against commands, preferring strict prefixes:
    /// 1. If any command name starts with the query, return *only* those
    ///    (original order). Fuzzy results are deliberately excluded here —
    ///    mixing them in made `/mem` list `/message_format` (scattered
    ///    `m…e…m`) and `/mo` append `/memory`, which looked unsorted.
    /// 2. Otherwise fall back to fuzzy matching against the *base* name only
    ///    (the part before any space), so `/cl` never matches
    ///    `/model opencode/big-pickle` via scattered letters in the argument.
    ///
    /// Returns indices into the command slice, best match first. An empty
    /// query returns all commands in their original order.
    pub fn match_indices(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return (0..self.commands.len()).collect();
        }

        // The query is typed after the leading `/`, so compare against the
        // name without it (`"/memory".starts_with("mo")` would never hold).
        let prefix: Vec<usize> = self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, cmd)| {
                let bare = cmd.name.strip_prefix('/').unwrap_or(&cmd.name);
                bare.starts_with(query)
            })
            .map(|(idx, _)| idx)
            .collect();
        if !prefix.is_empty() {
            return prefix;
        }

        // Fuzzy tier: match against the base command name only.
        let mut scored: Vec<(u16, usize)> = Vec::new();
        for (idx, cmd) in self.commands.iter().enumerate() {
            let bare = cmd.name.strip_prefix('/').unwrap_or(&cmd.name);
            let base = bare.split(' ').next().unwrap_or(bare);
            let needle_str = Utf32Str::new(query, &mut self.needle_buf);
            let haystack = Utf32Str::new(base, &mut self.haystack_buf);
            if let Some(score) = self.matcher.fuzzy_match(haystack, needle_str) {
                scored.push((score, idx));
            }
        }
        // Higher score first; stable tie-break by original order.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    /// Fuzzy fallback for queries that produced no matches at all: match the
    /// query against the *full* command name (including arguments), so e.g.
    /// `pickle` can still find `/model opencode/big-pickle`. Only used when
    /// the strict two-tier search returns nothing.
    pub fn fuzzy_fallback(&mut self, query: &str) -> Vec<usize> {
        let needle_str = Utf32Str::new(query, &mut self.needle_buf);
        let mut scored: Vec<(u16, usize)> = Vec::new();
        for (idx, cmd) in self.commands.iter().enumerate() {
            let haystack = Utf32Str::new(&cmd.name, &mut self.haystack_buf);
            if let Some(score) = self.matcher.fuzzy_match(haystack, needle_str) {
                scored.push((score, idx));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    /// Number of commands in the list.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Access a command by index.
    pub fn command(&self, idx: usize) -> Option<&SlashCommand> {
        self.commands.get(idx)
    }
}

/// Live autocomplete state attached to `AppState` while the popup is visible.
#[derive(Debug, Clone)]
pub struct SlashCompleteState {
    /// The text typed after `/` up to the cursor (the filter query).
    pub query: String,
    /// Index into the current match list of the highlighted entry.
    pub selected: usize,
    /// Matched command indices (into the full command list), best first.
    pub matches: Vec<usize>,
}

impl SlashCompleteState {
    /// Number of visible rows in the popup (capped for layout).
    pub fn visible_count(&self) -> usize {
        self.matches.len().min(MAX_POPUP_ROWS)
    }
}

/// Maximum number of rows rendered in the popup before scrolling kicks in.
pub const MAX_POPUP_ROWS: usize = 8;

/// Determine whether the autocomplete popup should be active for the current
/// input text and cursor position. The popup is only active when `/` is the
/// first character of the input and the cursor has not passed a whitespace
/// boundary (i.e. we are still editing the command word). This avoids the
/// opencode bug where a `/` anywhere in the sentence triggered the popup.
pub fn popup_active(input: &str, cursor_chars: usize) -> bool {
    if !input.starts_with('/') {
        return false;
    }
    // Cursor must be within the first word (before any whitespace).
    let first_word_end = input.find(char::is_whitespace).unwrap_or(input.chars().count());
    cursor_chars <= first_word_end
}

/// Extract the filter query: text between `/` and the first whitespace (or
/// end of string), clipped to the cursor position.
pub fn extract_query(input: &str, cursor_chars: usize) -> String {
    let chars: Vec<char> = input.chars().collect();
    let end = chars
        .iter()
        .position(|&c| c.is_whitespace())
        .unwrap_or(chars.len())
        .min(cursor_chars);
    // Skip the leading `/`.
    chars[1..end].iter().collect()
}

#[cfg(test)]
#[path = "../../tests/unit/tui_slash_complete.rs"]
mod tests;



