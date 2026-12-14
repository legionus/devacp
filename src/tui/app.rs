// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::protocol::{
    AvailableCommand, InitializeResult, ModeInfo, ModelInfo, PermissionOutcome, PermissionRequest,
    SessionConfigOption, SessionNewResult, SessionPromptResult, SessionUpdate,
};
use crate::config::{McpAccessMode, MessageFormat};
use crate::keybindings::KeyBindings;
use crate::repo::RepoContext;
use crate::sanitize::{TerminalSanitizer, sanitize_single_line, sanitize_terminal_text};
use crate::sandbox::{AtomicSandboxState, SandboxLiveState};
use crate::sessions::{MemoryEntry, ReplayRole, ReplayTurn};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tui::file_complete::{self, FileCompleteState, FileMatcher};
use crate::tui::index::{AppView, IndexState};
use crate::tui::slash_complete::{self, SlashCompleteState, SlashMatcher};
use crate::tui::transcript_cache::TranscriptRenderCache;
use crate::util::truncate_chars;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatFocus {
    #[default]
    Input,
    Transcript,
}

#[derive(Debug, Clone)]
pub enum ChatItem {
    UserMessage {
        seq: Option<i64>,
        excluded: bool,
        ts: Option<u64>,
        text: String,
    },
    AssistantMessage {
        seq: Option<i64>,
        excluded: bool,
        text: String,
    },
    ThoughtBlock {
        seq: Option<i64>,
        text: String,
    },
    ToolCallBlock {
        seq: Option<i64>,
        id: String,
        title: String,
        kind: Option<String>,
        status: String,
        input_preview: Option<String>,
        output_preview: Option<String>,
    },
    PlanBlock(Vec<String>),
    SystemNotice(String),
}

impl ChatItem {
    #[cfg(test)]
    pub fn user(text: String) -> Self {
        Self::UserMessage {
            seq: None,
            excluded: false,
            ts: None,
            text,
        }
    }

    pub fn user_with_ts(text: String, ts: u64) -> Self {
        Self::UserMessage {
            seq: None,
            excluded: false,
            ts: Some(ts),
            text,
        }
    }

    pub fn assistant(text: String) -> Self {
        Self::AssistantMessage {
            seq: None,
            excluded: false,
            text,
        }
    }

    pub fn thought(text: String) -> Self {
        Self::ThoughtBlock { seq: None, text }
    }

    pub fn is_selectable(&self, show_thoughts: bool) -> bool {
        match self {
            Self::UserMessage { .. }
            | Self::AssistantMessage { .. }
            | Self::ToolCallBlock { .. } => true,
            Self::ThoughtBlock { .. } => show_thoughts,
            _ => false,
        }
    }

    pub fn is_in_replay_context(&self) -> bool {
        matches!(
            self,
            Self::UserMessage {
                excluded: false,
                ..
            } | Self::AssistantMessage {
                excluded: false,
                ..
            }
        )
    }

    pub fn event_seq(&self) -> Option<i64> {
        match self {
            Self::UserMessage { seq, .. }
            | Self::AssistantMessage { seq, .. }
            | Self::ThoughtBlock { seq, .. }
            | Self::ToolCallBlock { seq, .. } => *seq,
            _ => None,
        }
    }

    pub fn set_event_seq(&mut self, new_seq: i64) {
        match self {
            Self::UserMessage { seq, .. }
            | Self::AssistantMessage { seq, .. }
            | Self::ThoughtBlock { seq, .. }
            | Self::ToolCallBlock { seq, .. } => {
                *seq = Some(new_seq);
            }
            _ => {}
        }
    }

    pub fn is_excluded(&self) -> bool {
        match self {
            Self::UserMessage { excluded, .. } | Self::AssistantMessage { excluded, .. } => {
                *excluded
            }
            _ => false,
        }
    }

    pub fn set_excluded(&mut self, value: bool) {
        match self {
            Self::UserMessage { excluded, .. } | Self::AssistantMessage { excluded, .. } => {
                *excluded = value;
            }
            _ => {}
        }
    }

    pub fn copyable_text(&self) -> Option<String> {
        match self {
            Self::UserMessage { text, .. }
            | Self::AssistantMessage { text, .. }
            | Self::ThoughtBlock { text, .. } => Some(text.clone()),
            Self::ToolCallBlock {
                title,
                kind,
                status,
                input_preview,
                output_preview,
                ..
            } => {
                let kind_part = kind
                    .as_deref()
                    .map(|k| format!(" [{k}]"))
                    .unwrap_or_default();
                let mut out = format!("{title}{kind_part} ({status})");
                if let Some(inp) = input_preview {
                    out.push_str(&format!("\nin: {inp}"));
                }
                if let Some(outp) = output_preview {
                    out.push_str(&format!("\nout: {outp}"));
                }
                Some(out)
            }
            Self::PlanBlock(entries) => Some(entries.join("\n")),
            Self::SystemNotice(_) => None,
        }
    }
}

pub enum ActiveModal {
    Permission {
        req: PermissionRequest,
        reply: Option<oneshot::Sender<PermissionOutcome>>,
        selected: usize,
        reason_input: Option<TextBuffer>,
    },
    ModePicker {
        selected: usize,
    },
    ModelPicker {
        selected: usize,
    },
    AgentPicker {
        selected: usize,
    },
    SandboxPicker {
        selected: usize,
    },
    FolderPicker {
        selected: usize,
    },
    MemoryViewer {
        entry: MemoryEntry,
        scroll: usize,
    },
    MemoryEditor(MemoryEditorState),
    ErrorDialog {
        title: String,
        summary: String,
        details: String,
        scroll: usize,
    },
    DetailViewer {
        title: String,
        subtitle: String,
        body: String,
        scroll: usize,
    },
    Help,
}

/// Vertical scroll offset (in wrapped lines) for the full-screen help modal.
/// Kept outside `ActiveModal` so opening/closing help always starts at the top.
#[derive(Debug, Default)]
pub struct HelpScroll {
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBuffer {
    pub text: String,
    /// Cursor position measured in Unicode scalar values (chars), NOT bytes.
    pub cursor_chars: usize,
}

impl TextBuffer {
    pub fn new(text: String) -> Self {
        let cursor_chars = text.chars().count();
        Self { text, cursor_chars }
    }

    pub fn set_text(&mut self, text: String) {
        self.cursor_chars = text.chars().count();
        self.text = text;
    }

    pub fn insert_char(&mut self, c: char) {
        buf_insert_char(&mut self.text, &mut self.cursor_chars, c);
    }

    pub fn backspace(&mut self) {
        buf_backspace(&mut self.text, &mut self.cursor_chars);
    }

    pub fn delete_char(&mut self) {
        buf_delete_char(&mut self.text, self.cursor_chars);
    }

    pub fn move_left(&mut self) {
        self.cursor_chars = self.cursor_chars.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let max = self.text.chars().count();
        if self.cursor_chars < max {
            self.cursor_chars += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_chars = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_chars = self.text.chars().count();
    }

    fn line_bounds(&self) -> Vec<(usize, usize)> {
        let mut lines = Vec::new();
        let mut line_start = 0usize;
        let mut count = 0usize;
        for (idx, ch) in self.text.chars().enumerate() {
            count = idx + 1;
            if ch == '\n' {
                lines.push((line_start, idx));
                line_start = idx + 1;
            }
        }
        lines.push((line_start, count));
        lines
    }

    fn current_line_index(&self, lines: &[(usize, usize)]) -> usize {
        for (i, &(start, end)) in lines.iter().enumerate() {
            if self.cursor_chars >= start && self.cursor_chars <= end {
                return i;
            }
        }
        lines.len().saturating_sub(1)
    }

    pub fn move_line_home(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        self.cursor_chars = lines[i].0;
    }

    pub fn move_line_end(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        self.cursor_chars = lines[i].1;
    }

    pub fn move_up_line(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        if i == 0 {
            return;
        }
        let col = self.cursor_chars.saturating_sub(lines[i].0);
        let (prev_start, prev_end) = lines[i - 1];
        self.cursor_chars = (prev_start + col).min(prev_end);
    }

    pub fn move_down_line(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        if i + 1 >= lines.len() {
            return;
        }
        let col = self.cursor_chars.saturating_sub(lines[i].0);
        let (next_start, next_end) = lines[i + 1];
        self.cursor_chars = (next_start + col).min(next_end);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryEditorField {
    Key,
    Title,
    Tags,
    Content,
}

impl MemoryEditorField {
    pub fn next(self) -> Self {
        match self {
            Self::Key => Self::Title,
            Self::Title => Self::Tags,
            Self::Tags => Self::Content,
            Self::Content => Self::Key,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Key => Self::Content,
            Self::Title => Self::Key,
            Self::Tags => Self::Title,
            Self::Content => Self::Tags,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryEditorState {
    pub repo_root: PathBuf,
    pub repo_name: String,
    pub original_key: Option<String>,
    pub key: TextBuffer,
    pub title: TextBuffer,
    pub tags: TextBuffer,
    pub content: TextBuffer,
    pub focus: MemoryEditorField,
    pub error: Option<String>,
}

impl MemoryEditorState {
    pub fn new_blank(repo_root: PathBuf, repo_name: String) -> Self {
        Self {
            repo_root,
            repo_name,
            original_key: None,
            key: TextBuffer::new(String::new()),
            title: TextBuffer::new(String::new()),
            tags: TextBuffer::new(String::new()),
            content: TextBuffer::new(String::new()),
            focus: MemoryEditorField::Key,
            error: None,
        }
    }

    pub fn from_entry(entry: &MemoryEntry) -> Self {
        Self {
            repo_root: PathBuf::from(&entry.summary.repo_root),
            repo_name: entry.summary.repo_name.clone(),
            original_key: Some(entry.summary.key.clone()),
            key: TextBuffer::new(entry.summary.key.clone()),
            title: TextBuffer::new(entry.summary.title.clone()),
            tags: TextBuffer::new(entry.summary.tags.join(", ")),
            content: TextBuffer::new(entry.content.clone()),
            focus: MemoryEditorField::Content,
            error: None,
        }
    }

    pub fn active_buffer_mut(&mut self) -> &mut TextBuffer {
        match self.focus {
            MemoryEditorField::Key => &mut self.key,
            MemoryEditorField::Title => &mut self.title,
            MemoryEditorField::Tags => &mut self.tags,
            MemoryEditorField::Content => &mut self.content,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOption {
    pub name: String,
    pub description: Option<String>,
    pub command_summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxOption {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionsCommand {
    List,
    Reset,
    Remove(usize),
}

pub enum LocalCommandOutcome {
    Handled,
    Clear,
    OpenIndex,
    OpenMemories,
    ForwardToAgent(String),
    SetMode(String),
    SetModel(String),
    SwitchAgent(String),
    SetTitle(String),
    ModifyTags(String),
    CopyLast { code_only: bool },
    ForkSession,
    ViewDiff,
    RollbackCheckpoint { force: bool },
    Permissions(PermissionsCommand),
    EditBrief,
    Quit,
}

pub struct AppState {
    pub view: AppView,
    pub index: IndexState,
    pub agent_status: String,
    pub read_only: bool,
    pub active_repo_root: Option<PathBuf>,
    pub cwd_repo: Option<RepoContext>,
    pub active_parent_session_id: Option<String>,
    pub repo: RepoContext,
    pub agent_label: String,
    pub agent_name: String,
    pub agent_version: String,
    pub available_agents: Vec<AgentOption>,
    pub available_sandboxes: Vec<SandboxOption>,
    pub session_id: String,
    pub devacp_session_id: Option<String>,
    pub session_title: Option<String>,
    pub flushed_item_count: usize,
    pub pending_replay_context: Option<String>,
    pub pending_workspace_hint: Option<String>,
    pub pending_sandbox_notice: Option<String>,
    pub current_mode: String,
    pub available_modes: Vec<ModeInfo>,
    pub current_model: String,
    pub available_models: Vec<ModelInfo>,
    pub config_options: Vec<SessionConfigOption>,
    pub available_commands: Vec<AvailableCommand>,
    pub usage_used: u64,
    pub usage_size: u64,
    pub mcp_mode: String,
    pub mcp_call_count: Option<Arc<AtomicU64>>,
    pub mcp_access: McpAccessMode,
    pub git_status_summary: Option<String>,
    pub sandbox_name: Option<String>,
    pub sandbox_state: SandboxLiveState,
    /// Live handle shared with the active `SandboxSession` (read lock-free on draw).
    pub sandbox_state_handle: Option<AtomicSandboxState>,
    pub refs_count: usize,
    pub checkpoint_count: usize,
    pub keybindings: KeyBindings,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub is_generating: bool,
    pub turn_started_at: Option<std::time::Instant>,
    pub has_unseen_output: bool,
    pub show_thoughts: bool,
    pub message_format: MessageFormat,
    pub tick: usize,
    pub items: Vec<ChatItem>,
    /// Per-item rendered-line cache for the virtualized transcript view.
    pub transcript_cache: TranscriptRenderCache,
    /// Minimum event seq currently resident in `items` (windowed history).
    /// `None` means the full transcript is loaded or no session is attached.
    pub window_start_seq: Option<i64>,
    pub chat_focus: ChatFocus,
    /// Stable selection key: `Some(seq)` for persisted messages, `Some(-(idx+1))`
    /// for unflushed items (negative encoding avoids collision with real seqs).
    pub selected_message_key: Option<i64>,
    /// When `true`, the transcript viewport follows the selected message and
    /// snaps to it on every render. Manual scrolling (PageUp/PageDown) clears
    /// this flag so a tall selected message can be scrolled through; moving
    /// the selection (j/k/Up/Down/g/G) re-pins it.
    pub selection_pinned: bool,
    pub needs_acp_rebuild: bool,
    pub scroll_offset: usize,
    pub max_scroll: usize,
    pub auto_scroll: bool,
    pub input: String,
    /// Cursor position measured in Unicode scalar values (chars), NOT bytes!
    pub cursor_chars: usize,
    pub input_history: Vec<String>,
    pub history_idx: Option<usize>,
    pub pipe_prompt: Option<TextBuffer>,
    pub pipe_history: Vec<String>,
    pub pipe_history_idx: Option<usize>,
    pub transcript_search_prompt: Option<TextBuffer>,
    pub transcript_search_query: String,
    pub transcript_search_matches: Vec<usize>,
    pub modal: Option<ActiveModal>,
    /// Vertical scroll offset of the full-screen help modal (reset on open).
    pub help_scroll: HelpScroll,
    pub should_quit: bool,
    /// Fuzzy matcher for the slash-command popup; rebuilt whenever the
    /// agent's modes/models change (see [`AppState::rebuild_slash_matcher`]).
    pub slash_matcher: SlashMatcher,
    /// Live state of the slash-command autocomplete popup (`None` when closed).
    pub slash_popup: Option<SlashCompleteState>,
    /// Fuzzy matcher for `@path` file autocomplete in chat input.
    pub file_matcher: FileMatcher,
    /// Live state of the `@path` autocomplete popup (`None` when closed).
    pub file_popup: Option<FileCompleteState>,
    /// Cursor position requested by the last render pass (absolute screen
    /// coordinates), or `None` to hide the cursor. The custom render pipeline
    /// applies it after drawing because `Frame::cursor_position` is not
    /// publicly readable; the field is reset at the start of every render.
    pub cursor_pos: Option<(u16, u16)>,
    msg_sanitizer: TerminalSanitizer,
    thought_sanitizer: TerminalSanitizer,
    /// Tracks active `sandbox_job_status` ACP tool calls (`tool_call_id -> known job_id`)
    /// so intermediate poll noise never enters the transcript and updates target `sandbox_exec`.
    hidden_job_status_calls: HashMap<String, Option<String>>,
}

struct SanitizedSessionMeta {
    agent_name: String,
    agent_version: String,
    current_mode: String,
    available_modes: Vec<ModeInfo>,
    current_model: String,
    available_models: Vec<ModelInfo>,
}

fn sanitize_init_and_sess(
    agent_label: &str,
    init: &InitializeResult,
    sess: &SessionNewResult,
) -> SanitizedSessionMeta {
    let agent_name = sanitize_single_line(
        &init
            .agent_info
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| agent_label.to_string()),
    );
    let agent_version = sanitize_single_line(
        &init
            .agent_info
            .as_ref()
            .and_then(|a| a.version.clone())
            .unwrap_or_default(),
    );

    let (raw_mode, raw_modes) = sess.resolved_modes();
    let current_mode = sanitize_single_line(&raw_mode);
    let available_modes = raw_modes
        .into_iter()
        .map(|mode| ModeInfo {
            id: sanitize_single_line(&mode.id),
            name: sanitize_single_line(&mode.name),
            description: mode.description.as_deref().map(sanitize_single_line),
        })
        .collect();

    let (raw_model, raw_models) = sess.resolved_models();
    let current_model = sanitize_single_line(&raw_model);
    let available_models = raw_models
        .into_iter()
        .map(|model| ModelInfo {
            model_id: sanitize_single_line(&model.model_id),
            name: sanitize_single_line(&model.name),
            description: model.description.as_deref().map(sanitize_single_line),
        })
        .collect();

    SanitizedSessionMeta {
        agent_name,
        agent_version,
        current_mode,
        available_modes,
        current_model,
        available_models,
    }
}

impl AppState {
    #[cfg(test)]
    pub fn new(
        repo: RepoContext,
        agent_label: String,
        init: &InitializeResult,
        sess: &SessionNewResult,
        mcp_mode: String,
        keybindings: KeyBindings,
        theme: Theme,
    ) -> Self {
        let meta = sanitize_init_and_sess(&agent_label, init, sess);
        let mcp_mode = sanitize_single_line(&mcp_mode);
        let repo_root = repo.root.clone();
        let slash_commands =
            slash_complete::all_commands(&meta.available_modes, &meta.available_models);
        let git_status_summary = repo.query_worktree_status().and_then(|s| s.format_compact());

        Self {
            view: AppView::Chat,
            index: IndexState::new(Some(repo_root.clone())),
            agent_status: "ready".to_string(),
            read_only: false,
            active_repo_root: Some(repo_root),
            cwd_repo: None,
            active_parent_session_id: None,
            repo,
            agent_label,
            agent_name: meta.agent_name,
            agent_version: meta.agent_version,
            available_agents: Vec::new(),
            available_sandboxes: Vec::new(),
            session_id: sess.session_id.clone(),
            devacp_session_id: None,
            session_title: None,
            flushed_item_count: 0,
            pending_replay_context: None,
            pending_workspace_hint: None,
            pending_sandbox_notice: None,
            current_mode: meta.current_mode,
            available_modes: meta.available_modes,
            current_model: meta.current_model,
            available_models: meta.available_models,
            config_options: sess.config_options.clone(),
            available_commands: Vec::new(),
            usage_used: 0,
            usage_size: 0,
            mcp_mode,
            mcp_call_count: None,
            mcp_access: McpAccessMode::ReadOnly,
            git_status_summary,
            sandbox_name: None,
            sandbox_state: SandboxLiveState::Idle,
            sandbox_state_handle: None,
            refs_count: 0,
            checkpoint_count: 0,
            keybindings,
            theme,
            status_bar: StatusBarConfig::default(),
            is_generating: false,
            turn_started_at: None,
            has_unseen_output: false,
            show_thoughts: true,
            message_format: MessageFormat::Markdown,
            tick: 0,
            items: Vec::new(),
            transcript_cache: TranscriptRenderCache::new(),
            window_start_seq: None,
            chat_focus: ChatFocus::Input,
            selected_message_key: None,
            selection_pinned: true,
            needs_acp_rebuild: false,
            scroll_offset: 0,
            max_scroll: 0,
            auto_scroll: true,
            input: String::new(),
            cursor_chars: 0,
            input_history: Vec::new(),
            history_idx: None,
            pipe_prompt: None,
            pipe_history: Vec::new(),
            pipe_history_idx: None,
            transcript_search_prompt: None,
            transcript_search_query: String::new(),
            transcript_search_matches: Vec::new(),
            modal: None,
            help_scroll: HelpScroll::default(),
            should_quit: false,
            slash_matcher: SlashMatcher::new(slash_commands),
            slash_popup: None,
            file_matcher: FileMatcher::new(),
            file_popup: None,
            cursor_pos: None,
            msg_sanitizer: TerminalSanitizer::new(),
            thought_sanitizer: TerminalSanitizer::new(),
            hidden_job_status_calls: HashMap::new(),
        }
    }

    pub fn new_standalone(
        initial_repo: Option<RepoContext>,
        cwd_repo: Option<RepoContext>,
        agent_label: String,
        mcp_mode: String,
        keybindings: KeyBindings,
        theme: Theme,
        status_bar: StatusBarConfig,
    ) -> Self {
        let initial_filter = initial_repo.as_ref().map(|r| r.root.clone());
        let agent_status = if initial_repo.is_some() {
            "connecting...".to_string()
        } else {
            "idle".to_string()
        };
        let fallback_repo = initial_repo
            .or_else(|| cwd_repo.clone())
            .unwrap_or_else(|| RepoContext {
                root: PathBuf::from("."),
                is_git: false,
                branch: None,
                head_short: None,
                is_worktree: false,
                common_root: None,
            });
        let clean_agent = sanitize_single_line(&agent_label);
        let git_status_summary = fallback_repo
            .query_worktree_status()
            .and_then(|s| s.format_compact());

        Self {
            view: AppView::Index,
            index: IndexState::new(initial_filter.clone()),
            agent_status,
            read_only: false,
            active_repo_root: initial_filter,
            cwd_repo,
            active_parent_session_id: None,
            repo: fallback_repo,
            agent_label,
            agent_name: clean_agent,
            agent_version: String::new(),
            available_agents: Vec::new(),
            available_sandboxes: Vec::new(),
            session_id: String::new(),
            devacp_session_id: None,
            session_title: None,
            flushed_item_count: 0,
            pending_replay_context: None,
            pending_workspace_hint: None,
            pending_sandbox_notice: None,
            current_mode: String::new(),
            available_modes: Vec::new(),
            current_model: String::new(),
            available_models: Vec::new(),
            config_options: Vec::new(),
            available_commands: Vec::new(),
            usage_used: 0,
            usage_size: 0,
            mcp_mode: sanitize_single_line(&mcp_mode),
            mcp_call_count: None,
            mcp_access: McpAccessMode::ReadOnly,
            git_status_summary,
            sandbox_name: None,
            sandbox_state: SandboxLiveState::Idle,
            sandbox_state_handle: None,
            refs_count: 0,
            checkpoint_count: 0,
            keybindings,
            theme,
            status_bar,
            is_generating: false,
            turn_started_at: None,
            has_unseen_output: false,
            show_thoughts: true,
            message_format: MessageFormat::Markdown,
            tick: 0,
            items: Vec::new(),
            transcript_cache: TranscriptRenderCache::new(),
            window_start_seq: None,
            chat_focus: ChatFocus::Input,
            selected_message_key: None,
            selection_pinned: true,
            needs_acp_rebuild: false,
            scroll_offset: 0,
            max_scroll: 0,
            auto_scroll: true,
            input: String::new(),
            cursor_chars: 0,
            input_history: Vec::new(),
            history_idx: None,
            pipe_prompt: None,
            pipe_history: Vec::new(),
            pipe_history_idx: None,
            transcript_search_prompt: None,
            transcript_search_query: String::new(),
            transcript_search_matches: Vec::new(),
            modal: None,
            help_scroll: HelpScroll::default(),
            should_quit: false,
            slash_matcher: SlashMatcher::new(slash_complete::all_commands(&[], &[])),
            slash_popup: None,
            file_matcher: FileMatcher::new(),
            file_popup: None,
            cursor_pos: None,
            msg_sanitizer: TerminalSanitizer::new(),
            thought_sanitizer: TerminalSanitizer::new(),
            hidden_job_status_calls: HashMap::new(),
        }
    }

    pub fn attach_agent_session(
        &mut self,
        repo: RepoContext,
        init: &InitializeResult,
        sess: &SessionNewResult,
        mcp_mode: String,
        mcp_call_count: Option<Arc<AtomicU64>>,
    ) {
        let meta = sanitize_init_and_sess(&self.agent_label, init, sess);
        if self.repo.root != repo.root {
            self.file_matcher.invalidate();
            self.file_popup = None;
        }
        self.active_repo_root = Some(repo.root.clone());
        self.repo = repo;
        self.agent_name = meta.agent_name;
        self.agent_version = meta.agent_version;
        self.session_id = sess.session_id.clone();
        self.current_mode = meta.current_mode;
        self.available_modes = meta.available_modes;
        self.current_model = meta.current_model;
        self.available_models = meta.available_models;
        self.config_options = sess.config_options.clone();
        self.mcp_mode = sanitize_single_line(&mcp_mode);
        self.mcp_call_count = mcp_call_count;
        self.agent_status = "ready".to_string();
        self.read_only = false;
        self.rebuild_slash_matcher();
    }

    pub fn detach_agent_runtime(&mut self, status: String) {
        self.session_id.clear();
        self.available_commands.clear();
        self.mcp_call_count = None;
        self.pending_workspace_hint = None;
        self.pending_sandbox_notice = None;
        self.sandbox_state_handle = None;
        self.sandbox_state = SandboxLiveState::Idle;
        self.agent_status = status;
    }

    pub fn open_folder_picker(&mut self) {
        self.modal = Some(ActiveModal::FolderPicker {
            selected: self.index.selected_folder,
        });
    }

    pub fn current_sandbox_state(&self) -> SandboxLiveState {
        self.sandbox_state_handle
            .as_ref()
            .map_or(self.sandbox_state, |h| h.load())
    }

    pub fn mcp_calls(&self) -> Option<u64> {
        self.mcp_call_count
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
    }

    pub fn start_turn(&mut self) {
        self.is_generating = true;
        self.turn_started_at = Some(std::time::Instant::now());
        self.auto_scroll = true;
        self.has_unseen_output = false;
    }

    pub fn stop_turn(&mut self) {
        self.is_generating = false;
        self.turn_started_at = None;
    }

    pub fn reset_stream_sanitizers(&mut self) {
        self.msg_sanitizer.reset();
        self.thought_sanitizer.reset();
        self.hidden_job_status_calls.clear();
    }

    /// Rebuild the slash-command matcher after the agent's modes/models change.
    pub fn rebuild_slash_matcher(&mut self) {
        let cmds = slash_complete::all_commands(&self.available_modes, &self.available_models);
        self.slash_matcher = SlashMatcher::new(cmds);
        // Re-filter the open popup against the new command set, if any.
        if self.slash_popup.is_some() {
            self.refresh_slash_popup();
        }
    }

    /// Recompute the slash popup state from the current input and cursor.
    /// Closes the popup when the activation rules no longer hold.
    pub fn refresh_slash_popup(&mut self) {
        if !slash_complete::popup_active(&self.input, self.cursor_chars) {
            self.slash_popup = None;
            self.refresh_file_popup();
            return;
        }
        let query = slash_complete::extract_query(&self.input, self.cursor_chars);
        let mut matches = self.slash_matcher.match_indices(&query);
        // Strict search found nothing: fall back to fuzzy matching against
        // full command names (including arguments) so e.g. `pickle` can still
        // find `/model opencode/big-pickle`.
        if matches.is_empty() && !query.is_empty() {
            matches = self.slash_matcher.fuzzy_fallback(&query);
        }
        match self.slash_popup.as_mut() {
            Some(state) => {
                state.query = query;
                // Keep the highlight on a still-matching command when possible.
                let prev_name = state
                    .matches
                    .get(state.selected)
                    .and_then(|&idx| self.slash_matcher.command(idx))
                    .map(|c| c.name.clone());
                state.matches = matches;
                state.selected = match &prev_name {
                    Some(name) => state
                        .matches
                        .iter()
                        .position(|&idx| {
                            self.slash_matcher
                                .command(idx)
                                .is_some_and(|c| &c.name == name)
                        })
                        .unwrap_or(0),
                    None => 0,
                };
            }
            None => {
                self.slash_popup = Some(SlashCompleteState { query, selected: 0, matches });
            }
        }
        self.refresh_file_popup();
    }

    /// Recompute `@path` file autocomplete state from the current input/cursor.
    pub fn refresh_file_popup(&mut self) {
        if self.slash_popup.is_some() {
            self.file_popup = None;
            return;
        }
        let Some((token_start, token_end, query)) =
            file_complete::active_at_token(&self.input, self.cursor_chars)
        else {
            self.file_popup = None;
            return;
        };
        self.file_matcher.ensure_loaded(&self.repo.root);
        let matches = self.file_matcher.match_indices(&query);
        if matches.is_empty() {
            self.file_popup = None;
            return;
        }
        let prev_path = self.file_popup.as_ref().and_then(|state| {
            state
                .matches
                .get(state.selected)
                .and_then(|&idx| self.file_matcher.path(idx))
                .map(str::to_string)
        });
        let selected = match prev_path {
            Some(ref p) => matches
                .iter()
                .position(|&idx| self.file_matcher.path(idx) == Some(p.as_str()))
                .unwrap_or(0),
            None => 0,
        };
        self.file_popup = Some(FileCompleteState {
            token_start,
            token_end,
            selected,
            matches,
        });
    }

    pub fn file_popup_next(&mut self) {
        if let Some(state) = &mut self.file_popup
            && !state.matches.is_empty()
        {
            state.selected = (state.selected + 1) % state.matches.len();
        }
    }

    pub fn file_popup_prev(&mut self) {
        if let Some(state) = &mut self.file_popup
            && !state.matches.is_empty()
        {
            state.selected = if state.selected == 0 {
                state.matches.len() - 1
            } else {
                state.selected - 1
            };
        }
    }

    pub fn file_popup_substitute(&mut self) -> bool {
        let Some(state) = self.file_popup.take() else {
            return false;
        };
        let Some(&file_idx) = state.matches.get(state.selected) else {
            return false;
        };
        let Some(path) = self.file_matcher.path(file_idx).map(str::to_string) else {
            return false;
        };
        let start_byte = char_to_byte(&self.input, state.token_start);
        let end_byte = char_to_byte(&self.input, state.token_end);
        let add_space = !self.input[end_byte..].starts_with(char::is_whitespace);
        let replacement = if add_space {
            format!("{path} ")
        } else {
            path
        };
        self.input.replace_range(start_byte..end_byte, &replacement);
        self.cursor_chars = state.token_start + replacement.chars().count();
        true
    }

    /// Move the popup highlight down (wrapping). No-op when closed.
    pub fn slash_popup_next(&mut self) {
        if let Some(state) = &mut self.slash_popup
            && !state.matches.is_empty()
        {
            state.selected = (state.selected + 1) % state.matches.len();
        }
    }

    /// Move the popup highlight up (wrapping). No-op when closed.
    pub fn slash_popup_prev(&mut self) {
        if let Some(state) = &mut self.slash_popup
            && !state.matches.is_empty()
        {
            state.selected = if state.selected == 0 {
                state.matches.len() - 1
            } else {
                state.selected - 1
            };
        }
    }

    /// The command currently highlighted in the popup, if any.
    pub fn slash_popup_selected(&self) -> Option<&slash_complete::SlashCommand> {
        let state = self.slash_popup.as_ref()?;
        state.matches.get(state.selected).and_then(|&idx| self.slash_matcher.command(idx))
    }

    /// Substitute the highlighted popup command into the input, placing the
    /// cursor after it. Closes the popup.
    pub fn slash_popup_substitute(&mut self) {
        if let Some(cmd) = self.slash_popup_selected().cloned() {
            self.input = cmd.name;
            self.cursor_chars = self.input.chars().count();
        }
        self.slash_popup = None;
    }

    pub fn insert_char(&mut self, c: char) {
        buf_insert_char(&mut self.input, &mut self.cursor_chars, c);
        self.refresh_slash_popup();
    }

    pub fn backspace(&mut self) {
        buf_backspace(&mut self.input, &mut self.cursor_chars);
        self.refresh_slash_popup();
    }

    pub fn delete_char(&mut self) {
        buf_delete_char(&mut self.input, self.cursor_chars);
        self.refresh_slash_popup();
    }

    pub fn move_left(&mut self) {
        self.cursor_chars = self.cursor_chars.saturating_sub(1);
        self.refresh_slash_popup();
    }

    pub fn move_right(&mut self) {
        let max = self.input.chars().count();
        if self.cursor_chars < max {
            self.cursor_chars += 1;
        }
        self.refresh_slash_popup();
    }

    pub fn move_home(&mut self) {
        self.cursor_chars = 0;
        self.refresh_slash_popup();
    }

    pub fn move_end(&mut self) {
        self.cursor_chars = self.input.chars().count();
        self.refresh_slash_popup();
    }

    pub fn take_input(&mut self) -> String {
        let taken = std::mem::take(&mut self.input);
        self.cursor_chars = 0;
        self.history_idx = None;
        self.slash_popup = None;
        self.file_popup = None;
        let trimmed = taken.trim().to_string();
        if !trimmed.is_empty() && self.input_history.last() != Some(&trimmed) {
            self.input_history.push(trimmed);
        }
        taken
    }

    pub fn history_up(&mut self) {
        if let Some(val) = step_history(&self.input_history, &mut self.history_idx, true) {
            self.input = val;
            self.cursor_chars = self.input.chars().count();
        }
        self.refresh_slash_popup();
    }

    pub fn history_down(&mut self) {
        if let Some(val) = step_history(&self.input_history, &mut self.history_idx, false) {
            self.input = val;
            self.cursor_chars = self.input.chars().count();
        }
        self.refresh_slash_popup();
    }

    pub fn open_pipe_prompt(&mut self) {
        self.transcript_search_prompt = None;
        self.pipe_prompt = Some(TextBuffer::new(String::new()));
        self.pipe_history_idx = None;
    }

    pub fn close_pipe_prompt(&mut self) {
        self.pipe_prompt = None;
        self.pipe_history_idx = None;
    }

    pub fn open_transcript_search(&mut self) {
        self.close_pipe_prompt();
        self.transcript_search_prompt = Some(TextBuffer::new(self.transcript_search_query.clone()));
    }

    pub fn close_transcript_search(&mut self) {
        self.transcript_search_prompt = None;
    }

    pub fn recompute_transcript_search_matches(&mut self) {
        self.transcript_search_matches.clear();
        let needle = self.transcript_search_query.trim().to_lowercase();
        if needle.is_empty() {
            return;
        }
        for (idx, item) in self.items.iter().enumerate() {
            if !item.is_selectable(self.show_thoughts) {
                continue;
            }
            if let Some(text) = item.copyable_text()
                && text.to_lowercase().contains(&needle)
            {
                self.transcript_search_matches.push(idx);
            }
        }
    }

    pub fn update_transcript_search(&mut self, query: String) {
        self.transcript_search_query = query;
        self.recompute_transcript_search_matches();
        if self.transcript_search_matches.is_empty() {
            return;
        }
        let cur = self.selected_message_index();
        if cur.is_some_and(|c| self.transcript_search_matches.contains(&c)) {
            return;
        }
        let target = cur
            .and_then(|c| {
                self.transcript_search_matches
                    .iter()
                    .rev()
                    .copied()
                    .find(|&idx| idx <= c)
            })
            .unwrap_or_else(|| *self.transcript_search_matches.last().unwrap());
        self.selected_message_key = self.selection_key_at(target);
        self.selection_pinned = true;
    }

    pub fn jump_transcript_search(&mut self, forward: bool) -> bool {
        self.recompute_transcript_search_matches();
        if self.transcript_search_matches.is_empty() {
            return false;
        }
        let cur = self.selected_message_index();
        let target = if forward {
            cur.and_then(|c| {
                self.transcript_search_matches
                    .iter()
                    .copied()
                    .find(|&idx| idx > c)
            })
            .unwrap_or(self.transcript_search_matches[0])
        } else {
            cur.and_then(|c| {
                self.transcript_search_matches
                    .iter()
                    .rev()
                    .copied()
                    .find(|&idx| idx < c)
            })
            .unwrap_or_else(|| *self.transcript_search_matches.last().unwrap())
        };
        self.selected_message_key = self.selection_key_at(target);
        self.selection_pinned = true;
        true
    }

    pub fn pipe_history_up(&mut self) {
        if let Some(buf) = self.pipe_prompt.as_mut()
            && let Some(val) = step_history(&self.pipe_history, &mut self.pipe_history_idx, true)
        {
            buf.set_text(val);
        }
    }

    pub fn pipe_history_down(&mut self) {
        if let Some(buf) = self.pipe_prompt.as_mut()
            && let Some(val) = step_history(&self.pipe_history, &mut self.pipe_history_idx, false)
        {
            buf.set_text(val);
        }
    }

    pub fn record_pipe_history(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() && self.pipe_history.last().map(String::as_str) != Some(trimmed) {
            self.pipe_history.push(trimmed.to_string());
        }
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.auto_scroll = false;
        // Manual scrolling releases the selection pin so a tall selected
        // message can be scrolled through line by line.
        self.selection_pinned = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.selection_pinned = false;
        self.scroll_offset = self.scroll_offset.saturating_add(lines).min(self.max_scroll);
        if self.scroll_offset >= self.max_scroll {
            self.auto_scroll = true;
            self.has_unseen_output = false;
        }
    }

    /// Prepend older transcript items loaded from the session store.
    ///
    /// `older` must be in ascending seq order and all strictly below the
    /// current window start. Returns the number of items prepended. The
    /// caller is responsible for updating `window_start_seq` and invalidating
    /// the render cache (indices shift by `older.len()`).
    pub fn prepend_window_items(&mut self, older: Vec<ChatItem>) -> usize {
        let n = older.len();
        if n == 0 {
            return 0;
        }
        self.items.splice(0..0, older);
        n
    }

    /// Minimum seq among persisted items currently in memory, or `None` when
    /// no persisted item is resident (full transcript or empty window).
    pub fn min_resident_seq(&self) -> Option<i64> {
        self.items.iter().filter_map(ChatItem::event_seq).min()
    }

    /// Cap the number of ephemeral (non-persisted) items kept in memory.
    ///
    /// `SystemNotice` and `PlanBlock` items are never written to the session
    /// store, so unbounded accumulation would grow memory without limit. When
    /// the count exceeds `MAX_EPHEMERAL_ITEMS`, the oldest ephemeral items are
    /// dropped from the front (they are informational only). Persisted items
    /// and the streaming tail are never touched. Returns the number of items
    /// removed; the caller must invalidate the render cache when > 0.
    pub fn cap_ephemeral_items(&mut self) -> usize {
        const MAX_EPHEMERAL_ITEMS: usize = 50;
        let ephemeral_count = self
            .items
            .iter()
            .filter(|i| matches!(i, ChatItem::SystemNotice(_) | ChatItem::PlanBlock(_)))
            .count();
        if ephemeral_count <= MAX_EPHEMERAL_ITEMS {
            return 0;
        }
        let mut to_remove = ephemeral_count - MAX_EPHEMERAL_ITEMS;
        let mut removed = 0usize;
        self.items.retain(|item| {
            if to_remove > 0 && matches!(item, ChatItem::SystemNotice(_) | ChatItem::PlanBlock(_)) {
                to_remove -= 1;
                removed += 1;
                return false;
            }
            true
        });
        removed
    }

    /// Stable selection key for the item at `idx`: persisted messages use their
    /// event seq; unflushed items use a negative synthetic key `-(idx+1)` that
    /// cannot collide with real (positive) seqs.
    pub fn selection_key_at(&self, idx: usize) -> Option<i64> {
        self.items.get(idx).map(|item| match item.event_seq() {
            Some(seq) => seq,
            None => -(idx as i64 + 1),
        })
    }

    /// Resolve a selection key back to the current item index, or `None` if the
    /// selected message is no longer in memory.
    pub fn selected_message_index(&self) -> Option<usize> {
        let key = self.selected_message_key?;
        if key < 0 {
            let idx = (-key - 1) as usize;
            return (idx < self.items.len()).then_some(idx);
        }
        self.items.iter().position(|item| item.event_seq() == Some(key))
    }

    pub fn selectable_message_indices(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| item.is_selectable(self.show_thoughts).then_some(idx))
            .collect()
    }

    /// Selectable keys in transcript order (same ordering as indices).
    pub fn selectable_message_keys(&self) -> Vec<i64> {
        self.selectable_message_indices()
            .iter()
            .filter_map(|&idx| self.selection_key_at(idx))
            .collect()
    }

    pub fn sync_selection_after_visibility_change(&mut self) {
        if self.chat_focus != ChatFocus::Transcript {
            return;
        }
        let keys = self.selectable_message_keys();
        if keys.is_empty() {
            self.selected_message_key = None;
            self.exit_transcript_focus();
            return;
        }
        if let Some(cur) = self.selected_message_key {
            if keys.contains(&cur) {
                return;
            }
            let next = keys.iter().copied().find(|&k| k > cur).or_else(|| keys.last().copied());
            self.selected_message_key = next;
        } else {
            self.selected_message_key = keys.last().copied();
        }
        // The selection moved to a different message; re-pin the viewport.
        self.selection_pinned = true;
    }

    pub fn enter_transcript_focus(&mut self) -> bool {
        let keys = self.selectable_message_keys();
        if keys.is_empty() {
            return false;
        }
        let preserved = self
            .selected_message_key
            .filter(|k| keys.contains(k));
        self.selected_message_key = preserved.or_else(|| keys.last().copied());
        self.chat_focus = ChatFocus::Transcript;
        // Entering transcript focus always snaps the viewport to the selection.
        self.selection_pinned = true;
        true
    }

    pub fn exit_transcript_focus(&mut self) {
        self.chat_focus = ChatFocus::Input;
        self.close_pipe_prompt();
        self.close_transcript_search();
    }

    fn shift_selected_message(&mut self, delta: isize) {
        let keys = self.selectable_message_keys();
        if keys.is_empty() {
            self.selected_message_key = None;
            return;
        }
        let cur_pos = self
            .selected_message_key
            .and_then(|cur| keys.iter().position(|&k| k == cur))
            .unwrap_or(keys.len() - 1);
        let next_pos = (cur_pos as isize + delta)
            .clamp(0, (keys.len() - 1) as isize) as usize;
        self.selected_message_key = Some(keys[next_pos]);
        // Moving the selection re-pins the viewport to the selected message.
        self.selection_pinned = true;
    }

    pub fn select_prev_message(&mut self) {
        self.shift_selected_message(-1);
    }

    pub fn select_next_message(&mut self) {
        self.shift_selected_message(1);
    }

    pub fn select_first_message(&mut self) {
        self.selected_message_key = self.selectable_message_keys().first().copied();
        self.selection_pinned = true;
    }

    pub fn select_last_message(&mut self) {
        self.selected_message_key = self.selectable_message_keys().last().copied();
        self.selection_pinned = true;
    }

    pub fn active_replay_turns(&self) -> Vec<ReplayTurn> {
        self.items
            .iter()
            .filter_map(|item| match item {
                ChatItem::UserMessage { excluded: false, text, .. } => Some(ReplayTurn {
                    role: ReplayRole::User,
                    text: text.clone(),
                }),
                ChatItem::AssistantMessage { excluded: false, text, .. } => Some(ReplayTurn {
                    role: ReplayRole::Assistant,
                    text: text.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    pub fn handle_slash_or_prompt(&mut self, raw: &str) -> LocalCommandOutcome {
        let trimmed = raw.trim();
        if !trimmed.starts_with('/') {
            return LocalCommandOutcome::ForwardToAgent(raw.to_string());
        }

        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        match cmd {
            "/quit" | "/exit" => LocalCommandOutcome::Quit,
            "/help" => {
                self.modal = Some(ActiveModal::Help);
                LocalCommandOutcome::Handled
            }
            "/clear" => LocalCommandOutcome::Clear,
            "/copy" => {
                if rest.is_empty() {
                    LocalCommandOutcome::CopyLast { code_only: false }
                } else if rest.eq_ignore_ascii_case("code") {
                    LocalCommandOutcome::CopyLast { code_only: true }
                } else {
                    self.items.push(ChatItem::SystemNotice(
                        "Usage: /copy or /copy code".to_string(),
                    ));
                    LocalCommandOutcome::Handled
                }
            }
            "/sessions" => LocalCommandOutcome::OpenIndex,
            "/memory" | "/memories" => LocalCommandOutcome::OpenMemories,
            "/fork" => LocalCommandOutcome::ForkSession,
            "/title" => {
                if rest.is_empty() {
                    let msg = match &self.session_title {
                        Some(t) if !t.is_empty() => format!("Session title: {t}"),
                        _ => "Usage: /title <new session title>".to_string(),
                    };
                    self.items.push(ChatItem::SystemNotice(msg));
                    LocalCommandOutcome::Handled
                } else {
                    LocalCommandOutcome::SetTitle(rest.to_string())
                }
            }
            "/tag" | "/tags" => LocalCommandOutcome::ModifyTags(rest.to_string()),
            "/thoughts" => {
                self.show_thoughts = !self.show_thoughts;
                self.items.push(ChatItem::SystemNotice(format!(
                    "Reasoning/thoughts visibility: {}",
                    if self.show_thoughts { "shown" } else { "hidden" }
                )));
                LocalCommandOutcome::Handled
            }
            "/message_format" => {
                if rest.is_empty() {
                    self.items.push(ChatItem::SystemNotice(format!(
                        "Message format: {} (usage: `/message_format markdown` or `/message_format raw`)",
                        self.message_format.as_str()
                    )));
                } else {
                    match MessageFormat::parse(rest) {
                        Ok(fmt) => {
                            self.message_format = fmt;
                            self.items.push(ChatItem::SystemNotice(format!(
                                "Message format set to '{}'.",
                                fmt.as_str()
                            )));
                        }
                        Err(e) => {
                            self.items.push(ChatItem::SystemNotice(e.to_string()));
                        }
                    }
                }
                LocalCommandOutcome::Handled
            }
            "/repo" => {
                self.repo.refresh_git_meta();
                let info = if self.repo.is_git {
                    let dirty = self
                        .repo
                        .run_git(&["status", "--short"])
                        .unwrap_or_default();
                    let count = dirty.lines().filter(|l| !l.is_empty()).count();
                    format!(
                        "Repo: {} | branch: {} | HEAD: {} | dirty files: {}",
                        self.repo.root.display(),
                        self.repo.branch.as_deref().unwrap_or("?"),
                        self.repo.head_short.as_deref().unwrap_or("?"),
                        count
                    )
                } else {
                    format!("Directory: {} (not a git repo)", self.repo.root.display())
                };
                self.items.push(ChatItem::SystemNotice(info));
                LocalCommandOutcome::Handled
            }
            "/diff" => LocalCommandOutcome::ViewDiff,
            "/brief" => LocalCommandOutcome::EditBrief,
            "/rollback" => {
                let force = rest.eq_ignore_ascii_case("force") || rest == "--force";
                if !rest.is_empty() && !force {
                    self.items.push(ChatItem::SystemNotice(
                        "Usage: /rollback [force]".to_string(),
                    ));
                    LocalCommandOutcome::Handled
                } else {
                    LocalCommandOutcome::RollbackCheckpoint { force }
                }
            }
            "/mode" => {
                if rest.is_empty() {
                    self.open_mode_picker();
                    LocalCommandOutcome::Handled
                } else {
                    LocalCommandOutcome::SetMode(rest.to_string())
                }
            }
            "/model" => {
                if rest.is_empty() {
                    self.open_model_picker();
                    LocalCommandOutcome::Handled
                } else {
                    LocalCommandOutcome::SetModel(rest.to_string())
                }
            }
            "/agent" => {
                if rest.is_empty() {
                    self.open_agent_picker();
                    LocalCommandOutcome::Handled
                } else {
                    LocalCommandOutcome::SwitchAgent(rest.to_string())
                }
            }
            "/permissions" | "/perms" => parse_permissions_command(rest, &mut self.items),
            _ => LocalCommandOutcome::ForwardToAgent(raw.to_string()),
        }
    }

    pub fn open_mode_picker(&mut self) {
        if self.available_modes.is_empty() {
            self.items.push(ChatItem::SystemNotice(
                "No selectable modes advertised by this agent.".to_string(),
            ));
            return;
        }
        let selected = self
            .available_modes
            .iter()
            .position(|m| m.id == self.current_mode)
            .unwrap_or(0);
        self.modal = Some(ActiveModal::ModePicker { selected });
    }

    pub fn open_model_picker(&mut self) {
        if self.available_models.is_empty() {
            self.items.push(ChatItem::SystemNotice(
                "No selectable models advertised by this agent.".to_string(),
            ));
            return;
        }
        let selected = self
            .available_models
            .iter()
            .position(|m| m.model_id == self.current_model)
            .unwrap_or(0);
        self.modal = Some(ActiveModal::ModelPicker { selected });
    }

    pub fn open_agent_picker(&mut self) {
        if self.available_agents.is_empty() {
            let msg = "No agent presets configured.".to_string();
            if self.view == AppView::Index {
                self.index.status_flash = Some(msg);
            } else {
                self.items.push(ChatItem::SystemNotice(msg));
            }
            return;
        }
        let selected = self
            .available_agents
            .iter()
            .position(|a| a.name == self.agent_label)
            .unwrap_or(0);
        self.modal = Some(ActiveModal::AgentPicker { selected });
    }

    pub fn open_sandbox_picker(&mut self) {
        if self.available_sandboxes.is_empty() {
            let msg = "No sandbox presets configured.".to_string();
            if self.view == AppView::Index {
                self.index.status_flash = Some(msg);
            } else {
                self.items.push(ChatItem::SystemNotice(msg));
            }
            return;
        }
        let selected = self
            .available_sandboxes
            .iter()
            .position(|s| s.name.as_deref() == self.sandbox_name.as_deref())
            .unwrap_or(0);
        self.modal = Some(ActiveModal::SandboxPicker { selected });
    }

    pub fn apply_session_update(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(text) => {
                self.thought_sanitizer.reset();
                let clean = self.msg_sanitizer.push(&text);
                if clean.is_empty() {
                    return;
                }
                if !self.auto_scroll {
                    self.has_unseen_output = true;
                }
                if let Some(ChatItem::AssistantMessage { text: buf, .. }) = self.items.last_mut() {
                    buf.push_str(&clean);
                    if let Some(last_idx) = self.items.len().checked_sub(1) {
                        self.transcript_cache.invalidate_item(last_idx);
                    }
                } else {
                    self.items.push(ChatItem::assistant(clean));
                }
            }
            SessionUpdate::AgentThoughtChunk(text) => {
                self.msg_sanitizer.reset();
                let clean = self.thought_sanitizer.push(&text);
                if clean.is_empty() {
                    return;
                }
                if !self.auto_scroll && self.show_thoughts {
                    self.has_unseen_output = true;
                }
                if let Some(ChatItem::ThoughtBlock { text: buf, .. }) = self.items.last_mut() {
                    buf.push_str(&clean);
                    if let Some(last_idx) = self.items.len().checked_sub(1) {
                        self.transcript_cache.invalidate_item(last_idx);
                    }
                } else {
                    self.items.push(ChatItem::thought(clean));
                }
            }
            SessionUpdate::UserMessageChunk(_) => {}
            SessionUpdate::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                raw_output,
            } => {
                let status_str = sanitize_single_line(status.as_deref().unwrap_or("pending"));
                let input_preview = raw_input
                    .as_ref()
                    .map(|v| compact_json_preview_bounded(v, 512, false));
                let output_preview = raw_output
                    .as_ref()
                    .map(|v| compact_json_preview_bounded(v, 4096, true));
                if self.upsert_tool_call(
                    tool_call_id,
                    Some(sanitize_single_line(&title)),
                    kind.as_deref().map(sanitize_single_line),
                    Some(status_str),
                    input_preview,
                    output_preview,
                ) && !self.auto_scroll
                {
                    self.has_unseen_output = true;
                }
            }
            SessionUpdate::ToolCallUpdate {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                raw_output,
                text_content,
            } => {
                let input_preview = raw_input
                    .as_ref()
                    .map(|v| compact_json_preview_bounded(v, 512, false));
                let output_preview = text_content
                    .map(|t| truncate_chars(&sanitize_terminal_text(&t), 4096))
                    .or_else(|| {
                        raw_output
                            .as_ref()
                            .map(|v| compact_json_preview_bounded(v, 4096, true))
                    });
                if self.upsert_tool_call(
                    tool_call_id,
                    title.as_deref().map(sanitize_single_line),
                    kind.as_deref().map(sanitize_single_line),
                    status.as_deref().map(sanitize_single_line),
                    input_preview,
                    output_preview,
                ) && !self.auto_scroll
                {
                    self.has_unseen_output = true;
                }
            }
            SessionUpdate::Plan(entries) => {
                let lines = entries
                    .into_iter()
                    .map(|e| {
                        let mark = match e.status.as_deref() {
                            Some("completed") => "[x]",
                            Some("in_progress") => "[~]",
                            _ => "[ ]",
                        };
                        format!("{mark} {}", sanitize_single_line(&e.content))
                    })
                    .collect();
                if !self.auto_scroll {
                    self.has_unseen_output = true;
                }
                self.items.push(ChatItem::PlanBlock(lines));
            }
            SessionUpdate::UsageUpdate { used, size } => {
                self.usage_used = used;
                self.usage_size = size;
            }
            SessionUpdate::AvailableCommandsUpdate(cmds) => {
                self.available_commands = cmds
                    .into_iter()
                    .map(|c| AvailableCommand {
                        name: sanitize_single_line(&c.name),
                        description: sanitize_single_line(&c.description),
                    })
                    .collect();
            }
            SessionUpdate::SessionInfoUpdate { title } => {
                if let Some(t) = title {
                    let clean = sanitize_single_line(&t);
                    if !clean.is_empty() {
                        self.session_title = Some(clean);
                    }
                }
            }
            SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                let clean = sanitize_single_line(&current_mode_id);
                if !clean.is_empty() {
                    self.current_mode = clean;
                }
            }
            SessionUpdate::ConfigOptionUpdate(opts) => {
                self.config_options = opts;
                for opt in &self.config_options {
                    if opt.id == "mode"
                        && let Some(v) = &opt.current_value
                    {
                        self.current_mode = sanitize_single_line(v);
                    }
                    if opt.id == "model"
                        && let Some(v) = &opt.current_value
                    {
                        self.current_model = sanitize_single_line(v);
                    }
                }
            }
            SessionUpdate::Unknown(_) => {}
        }
    }

    pub fn apply_prompt_finished(&mut self, result: Result<SessionPromptResult, String>) {
        self.stop_turn();
        self.reset_stream_sanitizers();
        self.repo.refresh_git_meta();
        match result {
            Ok(res) => {
                if res.stop_reason != "end_turn" {
                    self.items.push(ChatItem::SystemNotice(format!(
                        "Turn ended: {}",
                        sanitize_single_line(&res.stop_reason)
                    )));
                }
            }
            Err(err) => {
                self.items.push(ChatItem::SystemNotice(format!(
                    "Prompt error: {}",
                    sanitize_terminal_text(&err)
                )));
            }
        }
    }

    fn find_unflushed_job_block_idx(&self, job_id: &str, match_exec: bool) -> Option<usize> {
        let floor = self
            .flushed_item_count
            .max(self.items.len().saturating_sub(64));
        for idx in (floor..self.items.len()).rev() {
            match &self.items[idx] {
                ChatItem::UserMessage { .. } => break,
                ChatItem::ToolCallBlock {
                    title,
                    input_preview,
                    output_preview,
                    ..
                } if (if match_exec {
                    is_sandbox_exec_title(title)
                } else {
                    is_sandbox_job_status_title(title)
                }) && extract_sandbox_job_id(
                    input_preview.as_deref(),
                    output_preview.as_deref(),
                )
                .as_deref()
                    == Some(job_id) =>
                {
                    return Some(idx);
                }
                _ => {}
            }
        }
        None
    }

    fn apply_tool_call_update_at(&mut self, idx: usize, patch: ToolCallPatch) {
        if let ChatItem::ToolCallBlock {
            id: existing_id,
            title: existing_title,
            kind: existing_kind,
            status: existing_status,
            input_preview: existing_in,
            output_preview: existing_out,
            ..
        } = &mut self.items[idx]
        {
            *existing_id = patch.id;
            if let Some(t) = patch.title {
                *existing_title = t;
            }
            if patch.kind.is_some() {
                *existing_kind = patch.kind;
            }
            if let Some(s) = patch.status {
                *existing_status = s;
            }
            if patch.input_preview.is_some() {
                *existing_in = patch.input_preview;
            }
            if patch.output_preview.is_some() {
                *existing_out = patch.output_preview;
            }
        }
        self.transcript_cache.invalidate_item(idx);
    }

    fn upsert_tool_call(
        &mut self,
        id: String,
        title: Option<String>,
        kind: Option<String>,
        mut status: Option<String>,
        input_preview: Option<String>,
        mut output_preview: Option<String>,
    ) -> bool {
        if title.as_deref().is_some_and(is_sandbox_job_status_title)
            || self.hidden_job_status_calls.contains_key(&id)
        {
            if !self.hidden_job_status_calls.contains_key(&id)
                && self.hidden_job_status_calls.len() >= 64
            {
                self.hidden_job_status_calls.clear();
            }
            let discovered_job_id =
                extract_sandbox_job_id(input_preview.as_deref(), output_preview.as_deref())
                    .or_else(|| self.hidden_job_status_calls.get(&id).cloned().flatten());
            self.hidden_job_status_calls
                .insert(id.clone(), discovered_job_id.clone());

            let acp_done = matches!(status.as_deref(), Some("completed" | "failed" | "error"));
            if let Some(out_text) = output_preview.as_deref() {
                if let Some(ref job_id) = discovered_job_id
                    && let Some(exec_idx) = self.find_unflushed_job_block_idx(job_id, true)
                {
                    if let ChatItem::ToolCallBlock {
                        status: exec_status,
                        output_preview: exec_out,
                        ..
                    } = &mut self.items[exec_idx]
                    {
                        match derive_sandbox_job_status(out_text) {
                            Some(st @ ("pending" | "in_progress")) => {
                                let raw_label = if st == "pending" {
                                    "pending_approval"
                                } else {
                                    "running"
                                };
                                *exec_status = st.to_string();
                                *exec_out = Some(match extract_elapsed_token(out_text) {
                                    Some(raw) => {
                                        format!("job_id={job_id} | status={raw_label} | elapsed={raw}")
                                    }
                                    None => out_text.to_string(),
                                });
                            }
                            Some(final_st) => {
                                *exec_status = final_st.to_string();
                                *exec_out = Some(out_text.to_string());
                            }
                            None => {
                                if matches!(status.as_deref(), Some("failed" | "error")) {
                                    *exec_status = "failed".to_string();
                                }
                                *exec_out = Some(out_text.to_string());
                            }
                        }
                    }
                    self.transcript_cache.invalidate_item(exec_idx);
                    if acp_done {
                        self.hidden_job_status_calls.remove(&id);
                    }
                    return true;
                }

                if acp_done {
                    self.hidden_job_status_calls.remove(&id);
                    if let Some(ref job_id) = discovered_job_id
                        && let Some(prev_idx) = self.find_unflushed_job_block_idx(job_id, false)
                    {
                        self.apply_tool_call_update_at(
                            prev_idx,
                            ToolCallPatch {
                                id,
                                title,
                                kind,
                                status,
                                input_preview,
                                output_preview,
                            },
                        );
                    } else {
                        self.items.push(ChatItem::ToolCallBlock {
                            seq: None,
                            id,
                            title: title.unwrap_or_else(|| "sandbox_job_status".to_string()),
                            kind,
                            status: status.unwrap_or_else(|| "completed".to_string()),
                            input_preview,
                            output_preview,
                        });
                    }
                    return true;
                }
            }

            if acp_done {
                self.hidden_job_status_calls.remove(&id);
            }
            return false;
        }

        // Tool calls are updated while active, so the matching block is almost
        // always near the tail. Bound the reverse scan to avoid O(n) walks over
        // a large resident window; if not found in the tail, push a new block.
        const TOOL_SCAN_TAIL: usize = 64;
        let start = self.items.len().saturating_sub(TOOL_SCAN_TAIL);
        for idx in (start..self.items.len()).rev() {
            let matches_block = matches!(
                &self.items[idx],
                ChatItem::ToolCallBlock { id: existing_id, .. } if *existing_id == id
            );
            if !matches_block {
                continue;
            }
            let is_exec = title.as_deref().is_some_and(is_sandbox_exec_title)
                || matches!(
                    &self.items[idx],
                    ChatItem::ToolCallBlock { title: existing_title, .. }
                        if is_sandbox_exec_title(existing_title)
                );
            if is_exec
                && let Some(ref out) = output_preview
                && let Some((derived_st, trimmed)) = normalize_sandbox_exec_launch_output(out)
            {
                output_preview = Some(trimmed);
                status = Some(derived_st.to_string());
            }
            self.apply_tool_call_update_at(
                idx,
                ToolCallPatch {
                    id,
                    title,
                    kind,
                    status,
                    input_preview,
                    output_preview,
                },
            );
            return true;
        }

        if title.as_deref().is_some_and(is_sandbox_exec_title)
            && let Some(ref out) = output_preview
            && let Some((derived_st, trimmed)) = normalize_sandbox_exec_launch_output(out)
        {
            output_preview = Some(trimmed);
            status = Some(derived_st.to_string());
        }

        self.items.push(ChatItem::ToolCallBlock {
            seq: None,
            id,
            title: title.unwrap_or_else(|| "tool".to_string()),
            kind,
            status: status.unwrap_or_else(|| "pending".to_string()),
            input_preview,
            output_preview,
        });
        true
    }

    pub fn open_selected_item_viewer(&mut self) -> bool {
        let Some(idx) = self.selected_message_index() else {
            return false;
        };
        match &self.items[idx] {
            ChatItem::ToolCallBlock {
                title,
                kind,
                status,
                input_preview,
                output_preview,
                ..
            } => {
                let short_title = display_tool_title(title).to_string();
                let mut subtitle = format!("status: {status}");
                if let Some(k) = kind.as_deref().filter(|k| *k != "other") {
                    subtitle.push_str(&format!(" | kind: {k}"));
                }
                let mut body = String::new();
                if let Some(inp) = input_preview {
                    let pretty = serde_json::from_str::<Value>(inp)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or_else(|| inp.clone());
                    body.push_str("[input]\n");
                    body.push_str(&pretty);
                }
                if let Some(out) = output_preview {
                    if !body.is_empty() {
                        body.push_str("\n\n");
                    }
                    body.push_str("[output]\n");
                    body.push_str(out);
                }
                if body.is_empty() {
                    body.push_str("(no input/output captured)");
                }
                self.modal = Some(ActiveModal::DetailViewer {
                    title: short_title,
                    subtitle,
                    body,
                    scroll: 0,
                });
                true
            }
            ChatItem::ThoughtBlock { text, .. } => {
                self.modal = Some(ActiveModal::DetailViewer {
                    title: "Thinking".to_string(),
                    subtitle: String::new(),
                    body: text.clone(),
                    scroll: 0,
                });
                true
            }
            _ => false,
        }
    }
}

struct ToolCallPatch {
    id: String,
    title: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    input_preview: Option<String>,
    output_preview: Option<String>,
}

fn is_mcp_tool_title(title: &str, tool_name: &str) -> bool {
    let base = title.trim();
    if base == tool_name {
        return true;
    }
    base.strip_suffix(tool_name).is_some_and(|prefix| {
        prefix.ends_with(['_', '/', ':', '.', ' '])
    })
}

pub(crate) fn is_sandbox_exec_title(title: &str) -> bool {
    is_mcp_tool_title(title, "sandbox_exec")
}

pub(crate) fn is_sandbox_job_status_title(title: &str) -> bool {
    is_mcp_tool_title(title, "sandbox_job_status")
}

fn extract_elapsed_token(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("elapsed=")?;
    let len = rest
        .bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || b == b'.')
        .count();
    if len < 2 {
        return None;
    }
    let token = &rest[..len];
    if token.as_bytes()[0].is_ascii_digit() && token.ends_with('s') {
        Some(token)
    } else {
        None
    }
}

pub(crate) fn extract_elapsed_label(output_preview: Option<&str>) -> Option<String> {
    let token = extract_elapsed_token(output_preview?)?;
    if let Some(raw_secs) = token.strip_suffix('s')
        && let Ok(secs) = raw_secs.parse::<u64>()
        && secs >= 60
    {
        return Some(crate::util::format_duration_compact(
            std::time::Duration::from_secs(secs),
        ));
    }
    Some(token.to_string())
}

fn derive_sandbox_job_status(output: &str) -> Option<&'static str> {
    if output.contains("status=pending_approval") {
        Some("pending")
    } else if output.contains("status=running") {
        Some("in_progress")
    } else if output.contains("status=cancelled") || output.contains("status=denied") {
        Some("failed")
    } else if output.contains("status=finished") {
        if output.contains("exit_code=0")
            && !output.contains("timed_out=true")
            && !output.contains("error=")
        {
            Some("completed")
        } else {
            Some("failed")
        }
    } else {
        None
    }
}

fn trim_sandbox_exec_hint(output: &str) -> &str {
    output
        .split_once("Waiting for interactive user approval")
        .or_else(|| output.split_once("Poll sandbox_job_status"))
        .map_or(output, |(head, _)| head.trim_end())
}

fn normalize_sandbox_exec_launch_output(out: &str) -> Option<(&'static str, String)> {
    let status = if out.contains("status=pending_approval") {
        "pending"
    } else if out.contains("status=running") {
        "in_progress"
    } else {
        return None;
    };
    Some((status, trim_sandbox_exec_hint(out).to_string()))
}

fn extract_sandbox_job_id(
    input_preview: Option<&str>,
    output_preview: Option<&str>,
) -> Option<String> {
    if let Some(inp) = input_preview
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inp)
        && let Some(Value::String(id)) = map.get("job_id")
        && !id.is_empty()
    {
        return Some(id.clone());
    }
    for text in [input_preview, output_preview].into_iter().flatten() {
        if let Some((_, rest)) = text.split_once("job_id=") {
            let trimmed = rest.trim_start_matches(['\'', '"']);
            let id: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

pub(crate) fn display_tool_title(title: &str) -> &str {
    let trimmed = title.trim();
    for prefix in [
        "mcp__devacp-repo__",
        "devacp-repo_",
        "devacp-repo/",
        "devacp-repo:",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest;
        }
    }
    trimmed
}

pub(crate) fn is_compact_readonly_mcp_tool(title: &str) -> bool {
    matches!(
        display_tool_title(title),
        "repo_overview"
            | "repo_tree"
            | "repo_search"
            | "repo_symbols"
            | "repo_read_context"
            | "repo_git_status"
            | "repo_git_diff"
            | "repo_git_show"
            | "repo_git_log"
            | "repo_related_files"
            | "repo_refs_list"
            | "repo_session_search"
            | "repo_session_read"
            | "repo_memory_list"
            | "repo_memory_search"
    )
}

pub(crate) fn format_tool_arg_summary(title: &str, input_preview: Option<&str>) -> Option<String> {
    fn str_field<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    let raw = input_preview?;
    let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let tool = display_tool_title(title);

    let summary = match tool {
        "sandbox_exec" => {
            let argv: Vec<&str> = map
                .get("argv")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if argv.is_empty() {
                return None;
            }
            let cmd = if argv.len() >= 3
                && matches!(argv[0], "sh" | "/bin/sh" | "bash" | "/bin/bash")
                && matches!(argv[1], "-c" | "-lc" | "-ec" | "-euc" | "-ce")
            {
                argv[2].trim().to_string()
            } else {
                argv.join(" ")
            };
            match str_field(&map, "cwd") {
                Some(cwd) => format!("{cmd} ({cwd})"),
                None => cmd,
            }
        }
        "repo_read_context" => {
            let path = str_field(&map, "path")?;
            let mut out = match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            };
            let start = map.get("start_line").and_then(Value::as_u64);
            let end = map.get("end_line").and_then(Value::as_u64);
            match (start, end) {
                (Some(s), Some(e)) => out.push_str(&format!(":{s}-{e}")),
                (Some(s), None) => out.push_str(&format!(":{s}")),
                _ => {
                    if let Some(sym) = str_field(&map, "symbol") {
                        out.push_str(&format!("::{sym}"));
                    }
                }
            }
            out
        }
        "repo_search" => {
            let query = str_field(&map, "query")?;
            let mut filters = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                filters.push(format!("repo:{repo}"));
            }
            if let Some(path) = str_field(&map, "path") {
                filters.push(path.to_string());
            }
            if let Some(glob) = str_field(&map, "glob") {
                filters.push(glob.to_string());
            }
            if filters.is_empty() {
                format!("\"{query}\"")
            } else {
                format!("\"{query}\" ({})", filters.join(" "))
            }
        }
        "repo_tree" => {
            let path = str_field(&map, "path").unwrap_or(".");
            let mut out = match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            };
            if let Some(depth) = map.get("max_depth").and_then(Value::as_u64) {
                out.push_str(&format!(" depth={depth}"));
            }
            out
        }
        "repo_symbols" | "repo_related_files" | "repo_write_file" | "repo_edit" => {
            let path = str_field(&map, "path")?;
            match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            }
        }
        "repo_git_diff" | "repo_git_show" | "repo_git_log" => {
            let mut parts = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                parts.push(format!("repo:{repo}"));
            }
            if let Some(rev) = str_field(&map, "rev").or_else(|| str_field(&map, "base")) {
                parts.push(rev.to_string());
            }
            if let Some(path) = str_field(&map, "path") {
                parts.push(path.to_string());
            }
            if let Some(grep) = str_field(&map, "grep") {
                parts.push(format!("grep=\"{grep}\""));
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "repo_overview" | "repo_git_status" => {
            let repo = str_field(&map, "repo")?;
            format!("repo={repo}")
        }
        "repo_session_search" | "repo_memory_search" => {
            let q = str_field(&map, "query")?;
            format!("\"{q}\"")
        }
        "repo_session_read" => str_field(&map, "session_id")?.to_string(),
        "repo_memory_save" | "repo_memory_delete" => str_field(&map, "key")?.to_string(),
        _ => return None,
    };

    Some(truncate_chars(&sanitize_single_line(&summary), 180))
}

pub(crate) fn compact_json_preview_bounded(
    val: &Value,
    max_chars: usize,
    multiline_strings: bool,
) -> String {
    match val {
        Value::String(s) if multiline_strings => {
            truncate_chars(&sanitize_terminal_text(s), max_chars)
        }
        Value::String(s) => truncate_chars(&sanitize_single_line(s), max_chars),
        _ => {
            let raw = serde_json::to_string(val).unwrap_or_default();
            truncate_chars(&sanitize_single_line(&raw), max_chars)
        }
    }
}

pub fn compact_json_preview(val: &Value) -> String {
    compact_json_preview_bounded(val, 160, false)
}

fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

fn buf_insert_char(text: &mut String, cursor_chars: &mut usize, c: char) {
    let byte_idx = char_to_byte(text, *cursor_chars);
    text.insert(byte_idx, c);
    *cursor_chars += 1;
}

fn buf_backspace(text: &mut String, cursor_chars: &mut usize) {
    if *cursor_chars == 0 {
        return;
    }
    let end_byte = char_to_byte(text, *cursor_chars);
    let start_byte = char_to_byte(text, *cursor_chars - 1);
    text.drain(start_byte..end_byte);
    *cursor_chars -= 1;
}

fn buf_delete_char(text: &mut String, cursor_chars: usize) {
    let len_chars = text.chars().count();
    if cursor_chars >= len_chars {
        return;
    }
    let start_byte = char_to_byte(text, cursor_chars);
    let end_byte = char_to_byte(text, cursor_chars + 1);
    text.drain(start_byte..end_byte);
}

fn parse_permissions_command(rest: &str, items: &mut Vec<ChatItem>) -> LocalCommandOutcome {
    let mut parts = rest.split_whitespace();
    let Some(sub) = parts.next() else {
        return LocalCommandOutcome::Permissions(PermissionsCommand::List);
    };
    if sub.eq_ignore_ascii_case("list") && parts.next().is_none() {
        return LocalCommandOutcome::Permissions(PermissionsCommand::List);
    }
    if (sub.eq_ignore_ascii_case("reset") || sub.eq_ignore_ascii_case("clear"))
        && parts.next().is_none()
    {
        return LocalCommandOutcome::Permissions(PermissionsCommand::Reset);
    }
    if (sub.eq_ignore_ascii_case("remove") || sub.eq_ignore_ascii_case("rm"))
        && let Some(num_raw) = parts.next()
        && parts.next().is_none()
        && let Ok(n) = num_raw.parse::<usize>()
        && n >= 1
    {
        return LocalCommandOutcome::Permissions(PermissionsCommand::Remove(n));
    }
    items.push(ChatItem::SystemNotice(
        "Usage: /permissions [list | reset | remove <N>]".to_string(),
    ));
    LocalCommandOutcome::Handled
}

#[cfg(test)]
#[path = "../../tests/unit/tui_app.rs"]
mod tests;

fn step_history(history: &[String], idx: &mut Option<usize>, up: bool) -> Option<String> {
    if history.is_empty() {
        return None;
    }
    if up {
        let next = match *idx {
            None => history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        *idx = Some(next);
        Some(history[next].clone())
    } else {
        let cur = (*idx)?;
        if cur + 1 >= history.len() {
            *idx = None;
            Some(String::new())
        } else {
            let next = cur + 1;
            *idx = Some(next);
            Some(history[next].clone())
        }
    }
}
