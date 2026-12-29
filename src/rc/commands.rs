// SPDX-License-Identifier: GPL-2.0-or-later

//! Internal `%`-commands, compiled command sequences, and slash command aliases.

use crate::rc::lexer::{TokenKind, tokenize_line};
use anyhow::{Result, anyhow};
use std::collections::BTreeMap;

/// Default description shown when `bind` or `command` omits the optional description argument.
pub(crate) const DEFAULT_DESCRIPTION: &str = "without description";

/// Internal action identifiers executable from keybindings, slash commands, and command chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CommandId {
    // Global / pickers / runtime configuration
    Quit,
    QuitOrCancel,
    Cancel,
    Help,
    CommandLine,
    Sessions,
    Memories,
    ToggleIndexMode,
    ReturnToChat,
    AgentPopup,
    ModelPopup,
    ModePopup,
    SandboxPopup,
    RefsPopup,
    ConfigPopup,
    FolderPopup,
    Login,
    Logout,
    Reconnect,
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
    HistorySearch,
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
    RewindPopup,
    Permissions,
    PermissionsPopup,
    Attach,
    PasteAttachment,
    Thoughts,
    PlanPopup,
    PlanToggle,
    ContextPopup,
    MessageFormat,
    Send,
    NewChat,
    CycleMode,
    StashPrompt,

    // Prompt / text editing
    MoveLeft,
    MoveRight,
    MoveWordLeft,
    MoveWordRight,
    MoveLineStart,
    MoveLineEnd,
    MoveInputStart,
    MoveInputEnd,
    Backspace,
    DeleteChar,
    DeleteWordBackward,
    DeleteSubwordBackward,
    DeleteWordForward,
    KillLineEnd,
    KillLineStart,
    ClearInput,
    TransposeChars,
    Yank,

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
    CopyCodeSelected,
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
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let bare = raw.strip_prefix('%')?;
        match bare {
            "quit" => Some(Self::Quit),
            "quit-or-cancel" => Some(Self::QuitOrCancel),
            "cancel" => Some(Self::Cancel),
            "help" => Some(Self::Help),
            "command-line" => Some(Self::CommandLine),
            "sessions" => Some(Self::Sessions),
            "memories" => Some(Self::Memories),
            "toggle-index-mode" => Some(Self::ToggleIndexMode),
            "return-to-chat" => Some(Self::ReturnToChat),
            "agent-popup" => Some(Self::AgentPopup),
            "model-popup" => Some(Self::ModelPopup),
            "mode-popup" => Some(Self::ModePopup),
            "sandbox-popup" => Some(Self::SandboxPopup),
            "refs-popup" => Some(Self::RefsPopup),
            "config-popup" => Some(Self::ConfigPopup),
            "folder-popup" => Some(Self::FolderPopup),
            "login" => Some(Self::Login),
            "logout" => Some(Self::Logout),
            "reconnect" => Some(Self::Reconnect),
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
            "history-search" => Some(Self::HistorySearch),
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
            "rewind-popup" => Some(Self::RewindPopup),
            "permissions" => Some(Self::Permissions),
            "permissions-popup" => Some(Self::PermissionsPopup),
            "attach" => Some(Self::Attach),
            "paste-attachment" => Some(Self::PasteAttachment),
            "thoughts" => Some(Self::Thoughts),
            "plan-popup" => Some(Self::PlanPopup),
            "plan-toggle" => Some(Self::PlanToggle),
            "context-popup" => Some(Self::ContextPopup),
            "message-format" => Some(Self::MessageFormat),
            "send" => Some(Self::Send),
            "new-chat" => Some(Self::NewChat),
            "cycle-mode" => Some(Self::CycleMode),
            "stash-prompt" => Some(Self::StashPrompt),

            "move-left" => Some(Self::MoveLeft),
            "move-right" => Some(Self::MoveRight),
            "move-word-left" => Some(Self::MoveWordLeft),
            "move-word-right" => Some(Self::MoveWordRight),
            "move-line-start" => Some(Self::MoveLineStart),
            "move-line-end" => Some(Self::MoveLineEnd),
            "move-input-start" => Some(Self::MoveInputStart),
            "move-input-end" => Some(Self::MoveInputEnd),
            "backspace" => Some(Self::Backspace),
            "delete-char" => Some(Self::DeleteChar),
            "delete-word-backward" => Some(Self::DeleteWordBackward),
            "delete-subword-backward" => Some(Self::DeleteSubwordBackward),
            "delete-word-forward" => Some(Self::DeleteWordForward),
            "kill-line-end" => Some(Self::KillLineEnd),
            "kill-line-start" => Some(Self::KillLineStart),
            "clear-input" => Some(Self::ClearInput),
            "transpose-chars" => Some(Self::TransposeChars),
            "yank" => Some(Self::Yank),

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
            "copy-code-selected" => Some(Self::CopyCodeSelected),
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

    /// Return metadata `(id, name, description)` for every internal `%`-command,
    /// used to populate `:` command-line autocomplete.
    pub(crate) const fn all_metadata() -> &'static [(Self, &'static str, &'static str)] {
        &[
            (Self::Quit, "%quit", "Exit devacp"),
            (
                Self::QuitOrCancel,
                "%quit-or-cancel",
                "Cancel active turn or quit",
            ),
            (
                Self::Cancel,
                "%cancel",
                "Cancel active turn or exit transcript",
            ),
            (Self::Help, "%help", "Toggle keybindings & help overlay"),
            (Self::CommandLine, "%command-line", "Open command input"),
            (Self::Sessions, "%sessions", "Open sessions index"),
            (Self::Memories, "%memories", "Open memories index"),
            (
                Self::ToggleIndexMode,
                "%toggle-index-mode",
                "Toggle sessions / memories view",
            ),
            (
                Self::ReturnToChat,
                "%return-to-chat",
                "Return to active chat session",
            ),
            (Self::AgentPopup, "%agent-popup", "Open ACP agent selector"),
            (Self::ModelPopup, "%model-popup", "Open ACP model selector"),
            (Self::ModePopup, "%mode-popup", "Open ACP mode selector"),
            (
                Self::SandboxPopup,
                "%sandbox-popup",
                "Open sandbox preset selector",
            ),
            (
                Self::RefsPopup,
                "%refs-popup",
                "Show reference repositories popup",
            ),
            (
                Self::ConfigPopup,
                "%config-popup",
                "Inspect or change session config options",
            ),
            (
                Self::FolderPopup,
                "%folder-popup",
                "Open repository folder picker",
            ),
            (Self::Login, "%login", "Authenticate with active ACP agent"),
            (Self::Logout, "%logout", "Log out from active ACP v2 agent"),
            (
                Self::Reconnect,
                "%reconnect",
                "Reconnect or restart active runtime [agent|sandbox|all]",
            ),
            (Self::Set, "%set", "Set a configuration option"),
            (Self::Unset, "%unset", "Unset a configuration option"),
            (
                Self::Reset,
                "%reset",
                "Reset a configuration option to default",
            ),
            (
                Self::Toggle,
                "%toggle",
                "Toggle a boolean configuration option",
            ),
            (Self::Bind, "%bind", "Bind a key or chord"),
            (Self::Unbind, "%unbind", "Unbind a key, chord, or '*'"),
            (Self::Command, "%command", "Register a command alias"),
            (
                Self::Uncommand,
                "%uncommand",
                "Remove a registered command alias",
            ),
            (Self::Color, "%color", "Set a theme color"),
            (
                Self::Source,
                "%source",
                "Source a devacprc configuration file",
            ),
            (Self::Submit, "%submit", "Submit chat prompt"),
            (Self::Newline, "%newline", "Insert newline in chat prompt"),
            (
                Self::ExternalEditor,
                "%external-editor",
                "Edit prompt in $VISUAL / $EDITOR",
            ),
            (
                Self::FocusTranscript,
                "%focus-transcript",
                "Focus transcript for selection",
            ),
            (Self::ScrollUp, "%scroll-up", "Scroll transcript up"),
            (Self::ScrollDown, "%scroll-down", "Scroll transcript down"),
            (
                Self::HistoryPrev,
                "%history-prev",
                "Previous input line or history entry",
            ),
            (
                Self::HistoryNext,
                "%history-next",
                "Next input line or history entry",
            ),
            (
                Self::HistorySearch,
                "%history-search",
                "Reverse search prompt history",
            ),
            (Self::Clear, "%clear", "Clear the transcript"),
            (Self::Copy, "%copy", "Copy last message or code block"),
            (Self::Fork, "%fork", "Fork the current session"),
            (Self::Title, "%title", "Get or set session title"),
            (Self::Tag, "%tag", "List or modify session tags"),
            (Self::Repo, "%repo", "Show repository info"),
            (Self::Diff, "%diff", "View working tree git diff in $PAGER"),
            (
                Self::Shell,
                "%shell",
                "Open interactive shell in active sandbox",
            ),
            (
                Self::Brief,
                "%brief",
                "Edit task brief note in $VISUAL / $EDITOR",
            ),
            (
                Self::Rollback,
                "%rollback",
                "Roll back last agent checkpoint",
            ),
            (
                Self::RewindPopup,
                "%rewind-popup",
                "Open interactive checkpoint rewind picker",
            ),
            (
                Self::Permissions,
                "%permissions",
                "List or revoke MCP permission rules",
            ),
            (
                Self::PermissionsPopup,
                "%permissions-popup",
                "Open interactive MCP permissions picker",
            ),
            (
                Self::Attach,
                "%attach",
                "Attach repository file/image to prompt",
            ),
            (
                Self::PasteAttachment,
                "%paste-attachment",
                "Paste clipboard image as attachment",
            ),
            (Self::Thoughts, "%thoughts", "Toggle reasoning visibility"),
            (Self::PlanPopup, "%plan-popup", "Open session plans viewer"),
            (Self::PlanToggle, "%plan-toggle", "Cycle plan banner mode"),
            (
                Self::ContextPopup,
                "%context-popup",
                "Open context window usage breakdown",
            ),
            (
                Self::MessageFormat,
                "%message-format",
                "Get or set message format markdown|raw",
            ),
            (Self::Send, "%send", "Send prompt text to active agent"),
            (Self::NewChat, "%new-chat", "Open a new empty chat session"),
            (Self::CycleMode, "%cycle-mode", "Cycle to next ACP mode"),
            (
                Self::StashPrompt,
                "%stash-prompt",
                "Stash or restore chat prompt draft",
            ),
            (
                Self::MoveLeft,
                "%move-left",
                "Move cursor one character left",
            ),
            (
                Self::MoveRight,
                "%move-right",
                "Move cursor one character right",
            ),
            (
                Self::MoveWordLeft,
                "%move-word-left",
                "Move cursor one word left",
            ),
            (
                Self::MoveWordRight,
                "%move-word-right",
                "Move cursor one word right",
            ),
            (
                Self::MoveLineStart,
                "%move-line-start",
                "Move cursor to start of line",
            ),
            (
                Self::MoveLineEnd,
                "%move-line-end",
                "Move cursor to end of line",
            ),
            (
                Self::MoveInputStart,
                "%move-input-start",
                "Move cursor to start of input",
            ),
            (
                Self::MoveInputEnd,
                "%move-input-end",
                "Move cursor to end of input",
            ),
            (
                Self::Backspace,
                "%backspace",
                "Delete character before cursor",
            ),
            (
                Self::DeleteChar,
                "%delete-char",
                "Delete character at cursor",
            ),
            (
                Self::DeleteWordBackward,
                "%delete-word-backward",
                "Kill whitespace-delimited word before cursor",
            ),
            (
                Self::DeleteSubwordBackward,
                "%delete-subword-backward",
                "Kill word segment before cursor",
            ),
            (
                Self::DeleteWordForward,
                "%delete-word-forward",
                "Kill word after cursor",
            ),
            (
                Self::KillLineEnd,
                "%kill-line-end",
                "Kill from cursor to end of line",
            ),
            (
                Self::KillLineStart,
                "%kill-line-start",
                "Kill from start of line to cursor",
            ),
            (Self::ClearInput, "%clear-input", "Kill entire input buffer"),
            (
                Self::TransposeChars,
                "%transpose-chars",
                "Transpose characters around cursor",
            ),
            (Self::Yank, "%yank", "Paste text from kill buffer"),
            (
                Self::ExitTranscript,
                "%exit-transcript",
                "Return focus to chat input",
            ),
            (
                Self::SelectPrev,
                "%select-prev",
                "Select previous transcript message",
            ),
            (
                Self::SelectNext,
                "%select-next",
                "Select next transcript message",
            ),
            (
                Self::SelectFirst,
                "%select-first",
                "Select first transcript message",
            ),
            (
                Self::SelectLast,
                "%select-last",
                "Select last transcript message",
            ),
            (
                Self::OpenItem,
                "%open-item",
                "View selected message details",
            ),
            (
                Self::SearchTranscript,
                "%search-transcript",
                "Search transcript messages",
            ),
            (
                Self::SearchNext,
                "%search-next",
                "Jump to next search match",
            ),
            (
                Self::SearchPrev,
                "%search-prev",
                "Jump to previous search match",
            ),
            (
                Self::CopySelected,
                "%copy-selected",
                "Copy selected message to clipboard",
            ),
            (
                Self::CopyCodeSelected,
                "%copy-code-selected",
                "Copy code block from selected message",
            ),
            (
                Self::PipeSelected,
                "%pipe-selected",
                "Pipe selected message to shell command",
            ),
            (
                Self::ForkSelected,
                "%fork-selected",
                "Fork session up to selected message",
            ),
            (
                Self::ToggleExcludeSelected,
                "%toggle-exclude-selected",
                "Exclude/include message in context",
            ),
            (
                Self::DeleteSelected,
                "%delete-selected",
                "Delete selected message",
            ),
            (Self::IndexUp, "%index-up", "Move index cursor up"),
            (Self::IndexDown, "%index-down", "Move index cursor down"),
            (
                Self::IndexPageUp,
                "%index-page-up",
                "Move index cursor one page up",
            ),
            (
                Self::IndexPageDown,
                "%index-page-down",
                "Move index cursor one page down",
            ),
            (Self::IndexTop, "%index-top", "Jump to first index row"),
            (Self::IndexBottom, "%index-bottom", "Jump to last index row"),
            (
                Self::IndexOpen,
                "%index-open",
                "Open selected session or memory",
            ),
            (
                Self::IndexNew,
                "%index-new",
                "Create new session or memory note",
            ),
            (Self::IndexEdit, "%index-edit", "Edit selected memory note"),
            (Self::IndexFork, "%index-fork", "Fork selected session"),
            (Self::IndexTag, "%index-tag", "Edit tags on selected item"),
            (Self::IndexLimit, "%index-limit", "Filter index rows"),
            (Self::IndexSort, "%index-sort", "Cycle index sort order"),
            (
                Self::MarkDelete,
                "%mark-delete",
                "Mark selected item for deletion",
            ),
            (Self::UnmarkDelete, "%unmark-delete", "Unmark selected item"),
            (
                Self::Expunge,
                "%expunge",
                "Expunge marked items from SQLite",
            ),
        ]
    }

    /// Return true for commands whose trailing slash argument should be passed as a single string.
    pub(crate) const fn takes_raw_rest_arg(self) -> bool {
        matches!(
            self,
            Self::Title | Self::Send | Self::Tag | Self::Attach | Self::MessageFormat
        )
    }

    /// Return true for commands that edit or navigate an active text input buffer.
    pub(crate) const fn is_text_edit(self) -> bool {
        matches!(
            self,
            Self::MoveLeft
                | Self::MoveRight
                | Self::MoveWordLeft
                | Self::MoveWordRight
                | Self::MoveLineStart
                | Self::MoveLineEnd
                | Self::MoveInputStart
                | Self::MoveInputEnd
                | Self::Backspace
                | Self::DeleteChar
                | Self::DeleteWordBackward
                | Self::DeleteSubwordBackward
                | Self::DeleteWordForward
                | Self::KillLineEnd
                | Self::KillLineStart
                | Self::ClearInput
                | Self::TransposeChars
                | Self::Yank
        )
    }
}

/// A single compiled internal command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandCall {
    pub id: CommandId,
    pub args: Vec<String>,
}

/// One or more internal commands executed sequentially (separated by `;` in config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandSeq(pub Vec<CommandCall>);

impl CommandSeq {
    pub(crate) fn single_id(&self) -> Option<CommandId> {
        match self.0.as_slice() {
            [only] => Some(only.id),
            _ => None,
        }
    }
}

/// Compile a `;`-separated sequence of `%`-commands at config load time.
pub(crate) fn parse_command_seq(
    raw: &str,
    source_name: &str,
    line_no: usize,
) -> Result<CommandSeq> {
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
        let text = match tok.kind {
            TokenKind::Semicolon => {
                flush(&mut segment, &mut calls)?;
                continue;
            }
            TokenKind::Word(s) | TokenKind::Quoted(s) => s,
            TokenKind::Equals => "=".to_string(),
            TokenKind::LBrace => "{".to_string(),
            TokenKind::RBrace => "}".to_string(),
        };
        if tok.adjacent
            && let Some((last, _)) = segment.last_mut()
        {
            last.push_str(&text);
        } else {
            segment.push((text, tok.span.col));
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

/// Quote an argument for safe inclusion in a `devacprc` directive string.
pub(crate) fn quote_rc_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Parsed action from the interactive `:` command minibuffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommandLineAction {
    Empty,
    EvalRc(String),
    RunCommands(CommandSeq),
}

fn append_command_rest_args(seq: &mut CommandSeq, rest: &str) {
    if !rest.is_empty()
        && let Some(last) = seq.0.last_mut()
    {
        if last.id.takes_raw_rest_arg() {
            last.args.push(rest.to_string());
        } else if let Ok(words) = crate::rc::lexer::split_words(rest) {
            last.args.extend(words);
        } else {
            last.args
                .extend(rest.split_whitespace().map(str::to_string));
        }
    }
}

/// Parse a `:` command-line input into a direct `devacprc` directive, an internal
/// `%`-command sequence, or a registered bare command alias.
pub(crate) fn parse_command_line(raw: &str, commands: &CommandTable) -> Result<CommandLineAction> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(CommandLineAction::Empty);
    }
    if trimmed.starts_with('%') {
        let seq = parse_command_seq(trimmed, "<command>", 1)?;
        return Ok(CommandLineAction::RunCommands(seq));
    }

    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    let is_rc_directive = matches!(
        head,
        "set"
            | "unset"
            | "reset"
            | "bind"
            | "unbind"
            | "command"
            | "uncommand"
            | "color"
            | "source"
            | "ref"
            | "sandbox-allow"
            | "sandbox-allow-clear"
    ) || (matches!(head, "agent" | "sandbox" | "project")
        && rest.starts_with("remove "));

    if is_rc_directive {
        let has_equals = crate::rc::lexer::tokenize_line(rest, "<command>", 1, true)
            .is_ok_and(|toks| toks.iter().any(|t| t.kind == TokenKind::Equals));
        if head == "set"
            && !has_equals
            && let Ok(words) = crate::rc::lexer::split_words(rest)
            && let [key, val] = words.as_slice()
        {
            return Ok(CommandLineAction::EvalRc(format!(
                "set {} = {}",
                quote_rc_arg(key),
                quote_rc_arg(val)
            )));
        }
        return Ok(CommandLineAction::EvalRc(trimmed.to_string()));
    }

    if let Some(entry) = commands.get(head) {
        let mut seq = entry.commands.clone();
        append_command_rest_args(&mut seq, rest);
        return Ok(CommandLineAction::RunCommands(seq));
    }

    if let Some(id) = CommandId::parse(&format!("%{head}")) {
        let mut seq = CommandSeq(vec![CommandCall {
            id,
            args: Vec::new(),
        }]);
        append_command_rest_args(&mut seq, rest);
        return Ok(CommandLineAction::RunCommands(seq));
    }

    Err(anyhow!("Unknown command: '{head}'"))
}

/// A user-visible `:` command registered with `command <name> "%..." [description]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredCommand {
    /// Bare command name without leading prefix, e.g. `sessions`.
    pub name: String,
    pub commands: CommandSeq,
    pub description: String,
}

/// Registry of bare commands exposed in `:` command-line completion and dispatch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CommandTable {
    entries: BTreeMap<String, RegisteredCommand>,
}

impl CommandTable {
    pub(crate) fn register(
        &mut self,
        name: &str,
        commands: CommandSeq,
        description: String,
    ) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Command name cannot be empty"));
        }
        if trimmed.starts_with('/') {
            return Err(anyhow!(
                "Invalid command name '{trimmed}': omit leading '/' (commands are invoked via ':')"
            ));
        }
        if trimmed.starts_with(':') || trimmed.starts_with('%') {
            return Err(anyhow!(
                "Invalid command name '{trimmed}': omit leading ':' or '%'"
            ));
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(anyhow!(
                "Invalid command name '{trimmed}': whitespace and control characters are forbidden"
            ));
        }
        let key = trimmed.to_ascii_lowercase();
        self.entries.insert(
            key,
            RegisteredCommand {
                name: trimmed.to_string(),
                commands,
                description,
            },
        );
        Ok(())
    }

    pub(crate) fn unregister(&mut self, name: &str) -> Result<bool> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Command name cannot be empty"));
        }
        if trimmed.starts_with('/') {
            return Err(anyhow!(
                "Invalid command name '{trimmed}': omit leading '/' (commands are invoked via ':')"
            ));
        }
        Ok(self.entries.remove(&trimmed.to_ascii_lowercase()).is_some())
    }

    pub(crate) fn get(&self, name: &str) -> Option<&RegisteredCommand> {
        self.entries.get(&name.to_ascii_lowercase())
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(&name.to_ascii_lowercase())
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &RegisteredCommand> {
        self.entries.values()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/rc_commands.rs"]
mod tests;
