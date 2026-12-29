// SPDX-License-Identifier: GPL-2.0-or-later

//! Command autocomplete matchers for agent `/slash` commands in Chat input
//! and local `:` commands (`devacprc` directives, aliases, `%`-commands).
//!
//! Entries are kept in alphabetical order and filtered with strict prefix
//! matching followed by fuzzy matching (`nucleo-matcher`).

use crate::acp::types::AvailableCommand;
use crate::rc::commands::{CommandId, CommandTable};
use crate::sanitize::sanitize_single_line;
use crate::skills::SkillRegistry;
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::collections::HashSet;

/// Origin of a command entry shown in the `/` or `:` autocomplete popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlashCommandSource {
    Local,
    Agent,
    Skill,
}

/// A single slash command offered by the autocomplete popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlashCommand {
    /// Full command name including the leading `/`, e.g. `/model`.
    pub name: String,
    /// Short human-readable description shown next to the name.
    pub description: String,
    /// Optional argument hint, e.g. `<title>` or `markdown|raw`.
    pub args_hint: String,
    /// Origin of this command entry (`Local`, `Agent`, or `Skill`).
    pub source: SlashCommandSource,
}

/// Build the Chat `/` command list merging `devacp` skills (taking precedence)
/// with agent-advertised commands (`available_commands_update`).
pub(crate) fn all_commands(
    agent_commands: &[AvailableCommand],
    skills: &SkillRegistry,
) -> Vec<SlashCommand> {
    let mut cmds = Vec::with_capacity(skills.len() + agent_commands.len());
    let mut skill_names: HashSet<&str> = HashSet::new();
    for (name, entry) in skills.iter() {
        skill_names.insert(name);
        cmds.push(SlashCommand {
            name: format!("/{name}"),
            description: entry.description.clone(),
            args_hint: String::new(),
            source: SlashCommandSource::Skill,
        });
    }
    for acmd in agent_commands {
        let clean_name = sanitize_single_line(&acmd.name);
        let bare = clean_name.trim().trim_start_matches('/');
        if bare.is_empty() || skill_names.contains(bare) {
            continue;
        }
        let description = sanitize_single_line(&acmd.description);
        let args_hint = acmd
            .input
            .as_ref()
            .map(|inp| sanitize_single_line(&inp.hint))
            .unwrap_or_default();
        cmds.push(SlashCommand {
            name: format!("/{bare}"),
            description,
            args_hint,
            source: SlashCommandSource::Agent,
        });
    }
    cmds
}

/// Build the `:` command-line completion catalog from registered aliases,
/// `devacprc` directives, and internal `%`-commands.
pub(crate) fn command_line_entries(commands: &CommandTable) -> Vec<SlashCommand> {
    let mut cmds: Vec<SlashCommand> = commands
        .iter()
        .map(|entry| SlashCommand {
            name: entry.name.clone(),
            description: entry.description.clone(),
            args_hint: String::new(),
            source: SlashCommandSource::Local,
        })
        .collect();

    const RC_DIRECTIVES: &[(&str, &str)] = &[
        ("ref", "Add or remove a reference repository"),
        ("sandbox-allow", "Allow a sandbox command prefix"),
        (
            "sandbox-allow-clear",
            "Clear configured sandbox allow rules",
        ),
    ];
    for &(name, desc) in RC_DIRECTIVES {
        if !commands.contains(name) {
            cmds.push(SlashCommand {
                name: name.to_string(),
                description: desc.to_string(),
                args_hint: String::new(),
                source: SlashCommandSource::Local,
            });
        }
    }

    for &(_id, name, desc) in CommandId::all_metadata() {
        cmds.push(SlashCommand {
            name: name.to_string(),
            description: desc.to_string(),
            args_hint: String::new(),
            source: SlashCommandSource::Local,
        });
    }
    cmds
}

fn bare_for_query<'a>(name: &'a str, query: &str) -> &'a str {
    if query.starts_with('/') {
        name.strip_prefix('/').unwrap_or(name)
    } else if query.starts_with('%') {
        name
    } else {
        name.trim_start_matches('/')
    }
}

/// Fuzzy matcher over a command list. The list is kept sorted alphabetically
/// (see [`SlashMatcher::new`]); it is rebuilt when the command set changes and
/// queries are cheap (synchronous, no worker threads).
pub(crate) struct SlashMatcher {
    commands: Vec<SlashCommand>,
    matcher: Matcher,
    /// Scratch buffers for non-ASCII grapheme conversion (needle and haystack
    /// must not share a buffer because both borrows live across the call).
    needle_buf: Vec<char>,
    haystack_buf: Vec<char>,
}

impl SlashMatcher {
    pub(crate) fn new(mut commands: Vec<SlashCommand>) -> Self {
        commands.sort_by_cached_key(|cmd| cmd.name.trim_start_matches('/').to_lowercase());
        Self {
            commands,
            matcher: Matcher::new(Config::DEFAULT),
            needle_buf: Vec::new(),
            haystack_buf: Vec::new(),
        }
    }

    /// Match `query` against commands, preferring strict prefixes over fuzzy hits.
    pub(crate) fn match_indices(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return (0..self.commands.len()).collect();
        }

        let prefix: Vec<usize> = self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, cmd)| bare_for_query(&cmd.name, query).starts_with(query))
            .map(|(idx, _)| idx)
            .collect();
        if !prefix.is_empty() {
            return prefix;
        }

        let mut scored: Vec<(u16, usize)> = Vec::new();
        for (idx, cmd) in self.commands.iter().enumerate() {
            let bare = bare_for_query(&cmd.name, query);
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
    pub(crate) fn fuzzy_fallback(&mut self, query: &str) -> Vec<usize> {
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
    pub(crate) fn len(&self) -> usize {
        self.commands.len()
    }

    pub(crate) fn command(&self, idx: usize) -> Option<&SlashCommand> {
        self.commands.get(idx)
    }
}

/// Live autocomplete state attached to `AppState` while the popup is visible.
#[derive(Debug, Clone)]
pub(crate) struct SlashCompleteState {
    pub query: String,
    pub selected: usize,
    pub matches: Vec<usize>,
}

impl SlashCompleteState {
    pub(crate) fn visible_count(&self) -> usize {
        self.matches.len().min(MAX_POPUP_ROWS)
    }
}

pub(crate) const MAX_POPUP_ROWS: usize = 8;

/// Determine whether the autocomplete popup should be active for the current
/// input text and cursor position.
pub(crate) fn popup_active(input: &str, cursor_chars: usize) -> bool {
    if !input.starts_with('/') {
        return false;
    }
    let first_word_end = input
        .chars()
        .position(char::is_whitespace)
        .unwrap_or_else(|| input.chars().count());
    cursor_chars <= first_word_end
}

/// Extract the filter query: text between `/` and the first whitespace (or
/// end of string), clipped to the cursor position.
pub(crate) fn extract_query(input: &str, cursor_chars: usize) -> String {
    input
        .chars()
        .take(cursor_chars)
        .take_while(|c| !c.is_whitespace())
        .skip(1)
        .collect()
}

/// Determine whether the `:` command-line popup should auto-open for the
/// current buffer text and cursor position (non-empty first token).
pub(crate) fn command_popup_active(input: &str, cursor_chars: usize) -> bool {
    if input.is_empty() {
        return false;
    }
    if input.chars().next().is_some_and(char::is_whitespace) {
        return false;
    }
    let first_word_end = input
        .chars()
        .position(char::is_whitespace)
        .unwrap_or_else(|| input.chars().count());
    cursor_chars <= first_word_end
}

/// Extract the command-name query before the first whitespace, clipped to `cursor_chars`.
pub(crate) fn extract_command_query(input: &str, cursor_chars: usize) -> String {
    input
        .chars()
        .take(cursor_chars)
        .take_while(|c| !c.is_whitespace())
        .collect()
}

#[cfg(test)]
#[path = "../../tests/unit/tui_slash_complete.rs"]
mod tests;
