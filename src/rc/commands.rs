// SPDX-License-Identifier: GPL-2.0-or-later

//! Internal `%`-commands, compiled command sequences, and slash command aliases.

use crate::rc::lexer::{TokenKind, tokenize_line};
use anyhow::{Result, anyhow};
use std::collections::BTreeMap;

/// Default description shown when `bind` or `command` omits the optional description argument.
pub const DEFAULT_DESCRIPTION: &str = "without description";

/// Internal action identifiers executable from keybindings, slash commands, and command chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandId {
    // Global / pickers / runtime configuration
    Quit,
    QuitOrCancel,
    Cancel,
    Help,
    Sessions,
    Memories,
    ToggleIndexMode,
    ReturnToChat,
    Agent,
    Model,
    Mode,
    Sandbox,
    Refs,
    Config,
    Folder,
    Login,
    Set,
    Unset,
    Reset,
    Toggle,
    Bind,
    Unbind,
    Command,
    Uncommand,
    Color,
    Source,

    // Chat / session
    Submit,
    Newline,
    ExternalEditor,
    FocusTranscript,
    ScrollUp,
    ScrollDown,
    HistoryPrev,
    HistoryNext,
    Clear,
    Copy,
    Fork,
    Title,
    Tag,
    Repo,
    Diff,
    Shell,
    Brief,
    Rollback,
    Permissions,
    Attach,
    Thoughts,
    MessageFormat,
    Send,

    // Transcript selection mode
    ExitTranscript,
    SelectPrev,
    SelectNext,
    SelectFirst,
    SelectLast,
    OpenItem,
    SearchTranscript,
    SearchNext,
    SearchPrev,
    CopySelected,
    PipeSelected,
    ForkSelected,
    ToggleExcludeSelected,
    DeleteSelected,

    // Index & Memories
    IndexUp,
    IndexDown,
    IndexPageUp,
    IndexPageDown,
    IndexTop,
    IndexBottom,
    IndexOpen,
    IndexNew,
    IndexEdit,
    IndexFork,
    IndexTag,
    IndexLimit,
    IndexSort,
    MarkDelete,
    UnmarkDelete,
    Expunge,
}

impl CommandId {
    /// Parse an internal `%`-command name (must start with `%`).
    pub fn parse(raw: &str) -> Option<Self> {
        let bare = raw.strip_prefix('%')?;
        match bare {
            "quit" => Some(Self::Quit),
            "quit-or-cancel" => Some(Self::QuitOrCancel),
            "cancel" => Some(Self::Cancel),
            "help" => Some(Self::Help),
            "sessions" => Some(Self::Sessions),
            "memories" => Some(Self::Memories),
            "toggle-index-mode" => Some(Self::ToggleIndexMode),
            "return-to-chat" => Some(Self::ReturnToChat),
            "agent" => Some(Self::Agent),
            "model" => Some(Self::Model),
            "mode" => Some(Self::Mode),
            "sandbox" => Some(Self::Sandbox),
            "refs" => Some(Self::Refs),
            "config" => Some(Self::Config),
            "folder" => Some(Self::Folder),
            "login" => Some(Self::Login),
            "set" => Some(Self::Set),
            "unset" => Some(Self::Unset),
            "reset" => Some(Self::Reset),
            "toggle" => Some(Self::Toggle),
            "bind" => Some(Self::Bind),
            "unbind" => Some(Self::Unbind),
            "command" => Some(Self::Command),
            "uncommand" => Some(Self::Uncommand),
            "color" => Some(Self::Color),
            "source" => Some(Self::Source),

            "submit" => Some(Self::Submit),
            "newline" => Some(Self::Newline),
            "external-editor" => Some(Self::ExternalEditor),
            "focus-transcript" => Some(Self::FocusTranscript),
            "scroll-up" => Some(Self::ScrollUp),
            "scroll-down" => Some(Self::ScrollDown),
            "history-prev" => Some(Self::HistoryPrev),
            "history-next" => Some(Self::HistoryNext),
            "clear" => Some(Self::Clear),
            "copy" => Some(Self::Copy),
            "fork" => Some(Self::Fork),
            "title" => Some(Self::Title),
            "tag" => Some(Self::Tag),
            "repo" => Some(Self::Repo),
            "diff" => Some(Self::Diff),
            "shell" => Some(Self::Shell),
            "brief" => Some(Self::Brief),
            "rollback" => Some(Self::Rollback),
            "permissions" => Some(Self::Permissions),
            "attach" => Some(Self::Attach),
            "thoughts" => Some(Self::Thoughts),
            "message-format" => Some(Self::MessageFormat),
            "send" => Some(Self::Send),

            "exit-transcript" => Some(Self::ExitTranscript),
            "select-prev" => Some(Self::SelectPrev),
            "select-next" => Some(Self::SelectNext),
            "select-first" => Some(Self::SelectFirst),
            "select-last" => Some(Self::SelectLast),
            "open-item" => Some(Self::OpenItem),
            "search-transcript" => Some(Self::SearchTranscript),
            "search-next" => Some(Self::SearchNext),
            "search-prev" => Some(Self::SearchPrev),
            "copy-selected" => Some(Self::CopySelected),
            "pipe-selected" => Some(Self::PipeSelected),
            "fork-selected" => Some(Self::ForkSelected),
            "toggle-exclude-selected" => Some(Self::ToggleExcludeSelected),
            "delete-selected" => Some(Self::DeleteSelected),

            "index-up" => Some(Self::IndexUp),
            "index-down" => Some(Self::IndexDown),
            "index-page-up" => Some(Self::IndexPageUp),
            "index-page-down" => Some(Self::IndexPageDown),
            "index-top" => Some(Self::IndexTop),
            "index-bottom" => Some(Self::IndexBottom),
            "index-open" => Some(Self::IndexOpen),
            "index-new" => Some(Self::IndexNew),
            "index-edit" => Some(Self::IndexEdit),
            "index-fork" => Some(Self::IndexFork),
            "index-tag" => Some(Self::IndexTag),
            "index-limit" => Some(Self::IndexLimit),
            "index-sort" => Some(Self::IndexSort),
            "mark-delete" => Some(Self::MarkDelete),
            "unmark-delete" => Some(Self::UnmarkDelete),
            "expunge" => Some(Self::Expunge),
            _ => None,
        }
    }

    /// Return true for commands whose trailing slash argument should be passed as a single string.
    pub const fn takes_raw_rest_arg(self) -> bool {
        matches!(
            self,
            Self::Title | Self::Send | Self::Tag | Self::Attach | Self::MessageFormat
        )
    }
}

/// A single compiled internal command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandCall {
    pub id: CommandId,
    pub args: Vec<String>,
}

/// One or more internal commands executed sequentially (separated by `;` in config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSeq(pub Vec<CommandCall>);

impl CommandSeq {
    pub fn single_id(&self) -> Option<CommandId> {
        if self.0.len() == 1 {
            Some(self.0[0].id)
        } else {
            None
        }
    }
}

/// Compile a `;`-separated sequence of `%`-commands at config load time.
pub fn parse_command_seq(raw: &str, source_name: &str, line_no: usize) -> Result<CommandSeq> {
    let tokens = tokenize_line(raw, source_name, line_no, true)?;
    if tokens.is_empty() {
        return Err(anyhow!(
            "{source_name}:{line_no}:1: command sequence cannot be empty"
        ));
    }

    let mut calls = Vec::new();
    let mut segment: Vec<(String, usize)> = Vec::new();
    let flush = |seg: &mut Vec<(String, usize)>, out: &mut Vec<CommandCall>| -> Result<()> {
        if seg.is_empty() {
            return Ok(());
        }
        let (head, col) = seg.remove(0);
        let id = CommandId::parse(&head).ok_or_else(|| {
            anyhow!("{source_name}:{line_no}:{col}: unknown internal command '{head}'")
        })?;
        let args = seg.drain(..).map(|(s, _)| s).collect();
        out.push(CommandCall { id, args });
        Ok(())
    };

    for tok in tokens {
        match tok.kind {
            TokenKind::Semicolon => flush(&mut segment, &mut calls)?,
            other => {
                if let Some(arg) = other.into_arg() {
                    segment.push((arg, tok.span.col));
                }
            }
        }
    }
    flush(&mut segment, &mut calls)?;

    if calls.is_empty() {
        return Err(anyhow!(
            "{source_name}:{line_no}:1: command sequence cannot be empty"
        ));
    }
    Ok(CommandSeq(calls))
}

/// A user-visible `/slash` command registered with `command /name "%..." [description]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredSlashCommand {
    /// Leading-slash name, e.g. `/sessions`.
    pub name: String,
    pub commands: CommandSeq,
    pub description: String,
}

/// Registry of `/slash` commands exposed in chat autocomplete and prompt dispatch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlashCommandTable {
    entries: BTreeMap<String, RegisteredSlashCommand>,
}

impl SlashCommandTable {
    pub fn register(&mut self, name: &str, commands: CommandSeq, description: String) -> Result<()> {
        let trimmed = name.trim();
        let bare = trimmed
            .strip_prefix('/')
            .ok_or_else(|| anyhow!("Slash command '{trimmed}' must start with '/'"))?;
        if bare.is_empty() || bare.starts_with('/') {
            return Err(anyhow!(
                "Invalid slash command name '{trimmed}': expected '/<name>'"
            ));
        }
        if bare.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(anyhow!(
                "Invalid slash command name '{trimmed}': whitespace and control characters are forbidden"
            ));
        }
        let key = bare.to_ascii_lowercase();
        let canonical = format!("/{bare}");
        self.entries.insert(
            key,
            RegisteredSlashCommand {
                name: canonical,
                commands,
                description,
            },
        );
        Ok(())
    }

    pub fn unregister(&mut self, name: &str) -> Result<bool> {
        let trimmed = name.trim();
        let bare = trimmed.strip_prefix('/').unwrap_or(trimmed);
        if bare.is_empty() {
            return Err(anyhow!("Slash command name cannot be empty"));
        }
        Ok(self.entries.remove(&bare.to_ascii_lowercase()).is_some())
    }

    pub fn get_bare(&self, bare: &str) -> Option<&RegisteredSlashCommand> {
        self.entries.get(&bare.to_ascii_lowercase())
    }

    pub fn contains_bare(&self, bare: &str) -> bool {
        self.entries.contains_key(&bare.to_ascii_lowercase())
    }

    pub fn iter(&self) -> impl Iterator<Item = &RegisteredSlashCommand> {
        self.entries.values()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/rc_commands.rs"]
mod tests;
