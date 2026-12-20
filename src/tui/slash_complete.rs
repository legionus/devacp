// SPDX-License-Identifier: GPL-2.0-or-later

//! Slash-command autocomplete for the chat input.
//!
//! When the user types `/` at the start of the input line, a popup lists the
//! available commands (registered local `command /...` entries plus
//! agent-advertised dynamic commands), kept in alphabetical order. The list is
//! filtered with fuzzy matching (nucleo-matcher) and can be navigated with
//! Up/Down; Tab/Enter substitutes the selected command.

use crate::acp::types::AvailableCommand;
use crate::rc::commands::SlashCommandTable;
use crate::sanitize::sanitize_single_line;
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// A single slash command offered by the autocomplete popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Full command name including the leading `/`, e.g. `/model`.
    pub name: String,
    /// Short human-readable description shown next to the name.
    pub description: String,
    /// Optional argument hint, e.g. `<title>` or `markdown|raw`.
    pub args_hint: String,
    /// Whether this entry originates from the remote ACP agent (`available_commands_update`).
    pub is_agent: bool,
}

/// Build the full command list: registered local `command /...` entries plus
/// dynamic slash commands from `available_commands_update`. Agent-advertised
/// commands that collide with a registered local command are escaped to `//...`.
pub fn all_commands(
    local_table: &SlashCommandTable,
    agent_commands: &[AvailableCommand],
) -> Vec<SlashCommand> {
    let mut cmds: Vec<SlashCommand> = local_table
        .iter()
        .map(|entry| SlashCommand {
            name: entry.name.clone(),
            description: entry.description.clone(),
            args_hint: String::new(),
            is_agent: false,
        })
        .collect();

    for acmd in agent_commands {
        let clean_name = sanitize_single_line(&acmd.name);
        let bare = clean_name.trim().trim_start_matches('/');
        if bare.is_empty() {
            continue;
        }
        let cmd_word = bare.split_whitespace().next().unwrap_or(bare);
        let name = if local_table.contains_bare(cmd_word) {
            format!("//{bare}")
        } else {
            format!("/{bare}")
        };
        let description = sanitize_single_line(&acmd.description);
        let args_hint = acmd
            .input
            .as_ref()
            .map(|inp| sanitize_single_line(&inp.hint))
            .unwrap_or_default();
        cmds.push(SlashCommand {
            name,
            description,
            args_hint,
            is_agent: true,
        });
    }
    cmds
}

fn bare_for_query(name: &str, query_has_slash: bool) -> &str {
    if query_has_slash {
        name.strip_prefix('/').unwrap_or(name)
    } else {
        name.trim_start_matches('/')
    }
}

/// Fuzzy matcher over a command list. The list is kept sorted alphabetically
/// (see [`SlashMatcher::new`]); it is rebuilt when the command set changes and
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
    pub fn new(mut commands: Vec<SlashCommand>) -> Self {
        commands.sort_by_cached_key(|cmd| cmd.name.trim_start_matches('/').to_lowercase());
        Self {
            commands,
            matcher: Matcher::new(Config::DEFAULT),
            needle_buf: Vec::new(),
            haystack_buf: Vec::new(),
        }
    }

    /// Match `query` against commands, preferring strict prefixes over fuzzy hits.
    pub fn match_indices(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return (0..self.commands.len()).collect();
        }

        let query_has_slash = query.starts_with('/');
        let prefix: Vec<usize> = self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, cmd)| bare_for_query(&cmd.name, query_has_slash).starts_with(query))
            .map(|(idx, _)| idx)
            .collect();
        if !prefix.is_empty() {
            return prefix;
        }

        let mut scored: Vec<(u16, usize)> = Vec::new();
        for (idx, cmd) in self.commands.iter().enumerate() {
            let bare = bare_for_query(&cmd.name, query_has_slash);
            let base = bare.split(' ').next().unwrap_or(bare);
            let needle_str = Utf32Str::new(query, &mut self.needle_buf);
            let haystack = Utf32Str::new(base, &mut self.haystack_buf);
            if let Some(score) = self.matcher.fuzzy_match(haystack, needle_str) {
                scored.push((score, idx));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    /// Fuzzy fallback for queries that produced no matches at all.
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

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn command(&self, idx: usize) -> Option<&SlashCommand> {
        self.commands.get(idx)
    }
}

/// Live autocomplete state attached to `AppState` while the popup is visible.
#[derive(Debug, Clone)]
pub struct SlashCompleteState {
    pub query: String,
    pub selected: usize,
    pub matches: Vec<usize>,
}

impl SlashCompleteState {
    pub fn visible_count(&self) -> usize {
        self.matches.len().min(MAX_POPUP_ROWS)
    }
}

pub const MAX_POPUP_ROWS: usize = 8;

/// Determine whether the autocomplete popup should be active for the current
/// input text and cursor position.
pub fn popup_active(input: &str, cursor_chars: usize) -> bool {
    if !input.starts_with('/') {
        return false;
    }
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
    chars[1..end].iter().collect()
}

#[cfg(test)]
#[path = "../../tests/unit/tui_slash_complete.rs"]
mod tests;
