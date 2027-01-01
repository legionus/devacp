// SPDX-License-Identifier: GPL-2.0-or-later

//! Central TUI application state, input handling, and transcript management.

mod elicitation;
mod text_buffer;
mod tool_calls;

pub(crate) use elicitation::{
    ElicitationAction, ElicitationFormState, ElicitationModalKind, ElicitationModalState,
    ElicitationUrlState, FormFieldInput, FormFocus,
};
pub(crate) use text_buffer::{KillBuffer, TextBuffer, TextEditOptions, apply_text_edit_command};
use text_buffer::{
    buf_backspace, buf_delete_char, buf_insert_char, buf_insert_str, buf_move_line_end,
    buf_move_line_start, char_to_byte, move_wrapped_vertical, next_grapheme_char_pos,
    prev_grapheme_char_pos,
};
pub(crate) use tool_calls::compact_json_preview;
pub(crate) use tool_calls::{ToolCallIncoming, compact_json_preview_bounded, display_tool_title};

use crate::acp::elicitation::{ElicitationOutcome, ElicitationRequest};
use crate::acp::types::{
    AcpDiffContent, AgentInfo, AuthMethod, AuthMethodKind, AvailableCommand, AvailableCommandInput,
    ConfigOptionValue, InitializeResult, ModeInfo, ModelInfo, PermissionOptionKind,
    PermissionOutcome, PermissionRequest, PlanState, PromptBlock, PromptUsage, QuotaExceededInfo,
    QuotaSnapshot, RateLimitInfo, SessionConfigOption, SessionConfigOptionEntry,
    SessionConfigSelectGroup, SessionInitState, SessionUpdate, SetSessionConfigOptionResult,
    ToolCallLocation, TurnOutcome, UsageCost, apply_plan_removed, apply_plan_update,
    find_select_config_option, select_config_option_id,
};
use crate::agents::probe::AgentAvailability;
use crate::config::{AgentRuntime, AppConfig, McpAccessMode, MessageFormat};
use crate::keybindings::{ChordMatcher, KeyMap};
use crate::loop_guard::{LoopGuardConfig, ReadOnlyLoopTracker};
use crate::rc::commands::CommandTable;
use crate::repo::RepoContext;
use crate::sandbox::{
    AtomicSandboxState, SandboxDriverKind, SandboxLiveState, SandboxPlatform, SharedSandboxPlatform,
};
use crate::sanitize::{TerminalSanitizer, sanitize_single_line, sanitize_terminal_text};
use crate::sessions::{MemoryEntry, ReplayRole, ReplayTurn};
use crate::skills::SkillRegistry;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tool_display::{
    DiffPreviewLine, McpToolEvent, ToolDisplay, ToolDisplayBody, build_lcs_edit_diff,
    build_write_file_diff, fingerprint_json_args, fingerprint_output_prefix,
    format_generic_json_summary, parse_search_call_display, parse_search_call_display_from_obj,
};
use crate::tui::file_complete::{self, FileCompleteState, FileMatcher};
use crate::tui::index::{AppView, IndexState};
use crate::tui::picker_filter::PickerFilter;
use crate::tui::slash_complete::{self, SlashCompleteState, SlashMatcher};
use crate::tui::transcript_cache::{TranscriptRenderCache, UiRenderCaches};
use crate::util::truncate_chars;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ChatFocus {
    #[default]
    Input,
    Transcript,
}

/// Cached geometry and vertical scroll state for the chat prompt input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputViewport {
    pub scroll: usize,
    pub max_scroll: usize,
    pub follow_cursor: bool,
    pub text_width: usize,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Default for InputViewport {
    fn default() -> Self {
        Self {
            scroll: 0,
            max_scroll: 0,
            follow_cursor: true,
            text_width: 80,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }
}

impl InputViewport {
    pub(crate) fn contains(&self, col: u16, row: u16) -> bool {
        self.width > 0
            && self.height > 0
            && col >= self.x
            && col < self.x.saturating_add(self.width)
            && row >= self.y
            && row < self.y.saturating_add(self.height)
    }
}

pub(crate) use crate::config::PlanBannerMode;

#[derive(Debug, Clone)]
pub(crate) enum ChatItem {
    UserMessage {
        seq: Option<i64>,
        excluded: bool,
        ts: Option<u64>,
        text: String,
    },
    AssistantMessage {
        seq: Option<i64>,
        excluded: bool,
        message_id: Option<String>,
        text: String,
    },
    ThoughtBlock {
        seq: Option<i64>,
        message_id: Option<String>,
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
        display: Option<Box<ToolDisplay>>,
        job_id: Option<String>,
        location: Option<String>,
        mime_type: Option<String>,
    },
    SystemNotice(String),
}

impl ChatItem {
    #[cfg(test)]
    pub(crate) fn user(text: String) -> Self {
        Self::UserMessage {
            seq: None,
            excluded: false,
            ts: None,
            text,
        }
    }

    pub(crate) fn user_with_ts(text: String, ts: u64) -> Self {
        Self::UserMessage {
            seq: None,
            excluded: false,
            ts: Some(ts),
            text,
        }
    }

    #[cfg(test)]
    pub(crate) fn assistant(text: String) -> Self {
        Self::AssistantMessage {
            seq: None,
            excluded: false,
            message_id: None,
            text,
        }
    }

    #[cfg(test)]
    pub(crate) fn thought(text: String) -> Self {
        Self::ThoughtBlock {
            seq: None,
            message_id: None,
            text,
        }
    }

    pub(crate) fn is_selectable(&self, show_thoughts: bool) -> bool {
        match self {
            Self::UserMessage { .. }
            | Self::AssistantMessage { .. }
            | Self::ToolCallBlock { .. }
            | Self::SystemNotice(_) => true,
            Self::ThoughtBlock { .. } => show_thoughts,
        }
    }

    pub(crate) fn is_in_replay_context(&self) -> bool {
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

    pub(crate) fn event_seq(&self) -> Option<i64> {
        match self {
            Self::UserMessage { seq, .. }
            | Self::AssistantMessage { seq, .. }
            | Self::ThoughtBlock { seq, .. }
            | Self::ToolCallBlock { seq, .. } => *seq,
            _ => None,
        }
    }

    pub(crate) fn set_event_seq(&mut self, new_seq: i64) {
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

    pub(crate) fn is_excluded(&self) -> bool {
        match self {
            Self::UserMessage { excluded, .. } | Self::AssistantMessage { excluded, .. } => {
                *excluded
            }
            _ => false,
        }
    }

    pub(crate) fn set_excluded(&mut self, value: bool) {
        match self {
            Self::UserMessage { excluded, .. } | Self::AssistantMessage { excluded, .. } => {
                *excluded = value;
            }
            _ => {}
        }
    }

    pub(crate) fn copyable_text(&self) -> Option<String> {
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
                display,
                ..
            } => {
                let kind_part = kind
                    .as_deref()
                    .map(|k| format!(" [{k}]"))
                    .unwrap_or_default();
                let mut out = if display.is_none()
                    && let Some(search) =
                        parse_search_call_display(kind.as_deref(), input_preview.as_deref())
                {
                    let mut text = format!("{} ({status})", search.subject);
                    for (label, value) in &search.fields {
                        text.push_str(&format!("\n{label}: {value}"));
                    }
                    text
                } else {
                    let mut text = format!("{title}{kind_part} ({status})");
                    if let Some(inp) = input_preview {
                        text.push_str(&format!("\nin: {inp}"));
                    }
                    text
                };
                if let Some(outp) = output_preview {
                    out.push_str(&format!("\nout: {outp}"));
                }
                Some(out)
            }
            Self::SystemNotice(text) => Some(text.clone()),
        }
    }
}

pub(crate) fn is_collapsible_read_only_tool(item: &ChatItem) -> bool {
    use crate::mcp::tools::{
        McpCallEffect, TuiToolClass, canonical_mcp_tool_name, classify_mcp_call,
        classify_tui_tool_label,
    };

    let ChatItem::ToolCallBlock {
        title,
        kind,
        status,
        input_preview,
        display,
        ..
    } = item
    else {
        return false;
    };
    if status != "completed" {
        return false;
    }
    if matches!(kind.as_deref(), Some("read" | "search")) {
        return true;
    }
    if let Some(disp) = display.as_deref() {
        return matches!(
            classify_tui_tool_label(&disp.tool),
            TuiToolClass::Read | TuiToolClass::Search | TuiToolClass::OtherReadOnly
        );
    }
    if let Some(canonical) = canonical_mcp_tool_name(title) {
        let args = input_preview
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        return classify_mcp_call(canonical, &args) == McpCallEffect::ReadOnly;
    }
    false
}

pub(crate) fn is_folded_tool_member(items: &[ChatItem], idx: usize, collapse_tools: bool) -> bool {
    if !collapse_tools || idx == 0 {
        return false;
    }
    let (Some(prev), Some(curr)) = (items.get(idx - 1), items.get(idx)) else {
        return false;
    };
    is_collapsible_read_only_tool(prev) && is_collapsible_read_only_tool(curr)
}

pub(crate) const MAX_PENDING_ACP_PERMISSIONS: usize = 32;
pub(crate) const MAX_PENDING_ACP_ELICITATIONS: usize = 32;
pub(crate) const MAX_QUEUED_PROMPTS: usize = 8;
pub(crate) const PASTE_CHIP_MIN_LINES: usize = 6;
pub(crate) const PASTE_CHIP_MIN_CHARS: usize = 400;
pub(crate) const MAX_PASTED_CHIPS: usize = 16;
const MAX_ACTIVE_URL_ELICITATIONS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PastedChunk {
    pub token: String,
    pub content: String,
}

pub(crate) fn expand_pasted_chunks(raw: &str, chunks: &[PastedChunk]) -> String {
    if chunks.is_empty() {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let matched = chunks
            .iter()
            .find_map(|c| rest.strip_prefix(c.token.as_str()).map(|after| (c, after)));
        if let Some((chunk, after)) = matched {
            out.push_str(&chunk.content);
            rest = after;
        } else {
            let mut chars = rest.chars();
            if let Some(ch) = chars.next() {
                out.push(ch);
            }
            rest = chars.as_str();
        }
    }
    out
}

pub(crate) struct PendingAcpPermission {
    pub req: PermissionRequest,
    pub reply: oneshot::Sender<PermissionOutcome>,
}

pub(crate) struct PendingAcpElicitation {
    pub req: ElicitationRequest,
    pub reply: oneshot::Sender<ElicitationOutcome>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ConfigPickerState {
    pub selected_option: usize,
    pub selecting_value: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RewindAction {
    FilesOnly,
    FilesAndTruncateChat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RewindOption {
    pub checkpoint_id: u64,
    pub created_ts: u64,
    pub label: String,
    pub modified_files: Vec<String>,
    pub added_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RewindModalState {
    pub options: Vec<RewindOption>,
    pub selected: usize,
    pub action: RewindAction,
    pub force: bool,
    pub error: Option<String>,
}

pub(crate) enum ActiveModal {
    Permission {
        req: PermissionRequest,
        reply: Option<oneshot::Sender<PermissionOutcome>>,
        selected: usize,
        scroll: usize,
        reason_input: Option<TextBuffer>,
        is_acp: bool,
    },
    Elicitation(Box<ElicitationModalState>),
    ModePicker {
        filter: PickerFilter,
    },
    ModelPicker {
        filter: PickerFilter,
    },
    ConfigPicker(ConfigPickerState),
    AgentPicker {
        filter: PickerFilter,
    },
    AgentBuild(AgentBuildModalState),
    SandboxPicker {
        filter: PickerFilter,
    },
    RefsPicker {
        filter: PickerFilter,
    },
    FolderPicker {
        filter: PickerFilter,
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
    SandboxError {
        name: String,
        message: String,
        scroll: usize,
    },
    DetailViewer {
        title: String,
        subtitle: String,
        body: String,
        scroll: usize,
    },
    PlanViewer {
        selected_plan: usize,
        scroll: usize,
    },
    AuthDialog {
        methods: Vec<AuthMethod>,
        selected: usize,
        has_terminal_login: bool,
        in_progress: Option<String>,
        auth_url: Option<String>,
        output_lines: Vec<String>,
        error: Option<String>,
        empty_message: Option<String>,
        scroll: usize,
    },
    RewindPicker(RewindModalState),
    ContextViewer {
        scroll: usize,
    },
    PermissionsPicker {
        rules: Vec<PermissionRuleEntry>,
        selected: usize,
        notice: Option<String>,
    },
    DiffViewer(DiffViewerState),
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffFileEntry {
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffViewerState {
    pub files: Vec<DiffFileEntry>,
    pub selected_file: usize,
    pub scroll: usize,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionRuleEntry {
    Configured {
        label: String,
    },
    Session {
        one_based_index: usize,
        label: String,
    },
}

/// Vertical scroll offset (in wrapped lines) for the full-screen help modal.
/// Kept outside `ActiveModal` so opening/closing help always starts at the top.
#[derive(Debug, Default)]
pub(crate) struct HelpScroll {
    pub offset: usize,
}

/// One titled section of entries displayed inside the `%help` modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelpSection {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

/// Live search state for the full-screen `%help` modal.
#[derive(Debug, Default)]
pub(crate) struct HelpSearchState {
    pub editing: bool,
    pub input: TextBuffer,
    pub current_match: usize,
    pub total_matches: usize,
    pub scroll_to_match: bool,
}

impl HelpSearchState {
    pub(crate) fn query(&self) -> &str {
        self.input.text.trim()
    }

    pub(crate) fn has_active_query(&self) -> bool {
        !self.query().is_empty()
    }

    pub(crate) fn is_bar_visible(&self) -> bool {
        self.editing || self.has_active_query()
    }

    pub(crate) fn start_editing(&mut self) {
        self.editing = true;
        self.input = TextBuffer::default();
        self.current_match = 0;
        self.total_matches = 0;
        self.scroll_to_match = false;
    }

    pub(crate) fn reset(&mut self) {
        self.editing = false;
        self.input = TextBuffer::default();
        self.current_match = 0;
        self.total_matches = 0;
        self.scroll_to_match = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryEditorField {
    Key,
    Title,
    Tags,
    Content,
}

impl MemoryEditorField {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Key => Self::Title,
            Self::Title => Self::Tags,
            Self::Tags => Self::Content,
            Self::Content => Self::Key,
        }
    }

    pub(crate) fn prev(self) -> Self {
        match self {
            Self::Key => Self::Content,
            Self::Title => Self::Key,
            Self::Tags => Self::Title,
            Self::Content => Self::Tags,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MemoryEditorState {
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
    pub(crate) fn new_blank(repo_root: PathBuf, repo_name: String) -> Self {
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

    pub(crate) fn from_entry(entry: &MemoryEntry) -> Self {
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

    pub(crate) fn active_buffer_mut(&mut self) -> &mut TextBuffer {
        match self.focus {
            MemoryEditorField::Key => &mut self.key,
            MemoryEditorField::Title => &mut self.title,
            MemoryEditorField::Tags => &mut self.tags,
            MemoryEditorField::Content => &mut self.content,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentBuildPhase {
    Confirm,
    Building,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentBuildModalState {
    pub recipe_id: &'static str,
    pub preset_name: String,
    pub image: String,
    pub containerfile_source: String,
    pub upgrade: bool,
    pub phase: AgentBuildPhase,
    pub log_path: PathBuf,
    pub output_lines: Vec<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentOption {
    pub name: String,
    pub runtime: AgentRuntime,
    pub status: AgentAvailability,
    pub configured: bool,
    pub recipe_id: Option<&'static str>,
    pub description: Option<String>,
    pub command_summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxOption {
    pub name: Option<String>,
    pub driver: Option<SandboxDriverKind>,
    pub platform: Option<String>,
    pub description: Option<String>,
}

/// One row of the read-only reference-repositories popup (`:refs-popup`, Ctrl+R).
/// Snapshotted from the `RefRepoRegistry` when the picker opens so rendering
/// never touches the registry lock and all strings are pre-sanitized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefOption {
    pub name: String,
    pub description: Option<String>,
    /// Git summary line, e.g. `git branch=main HEAD=abc1234` or `not a git repo`.
    pub git_summary: String,
    /// Sandbox mount path when `mount_in_sandbox` is set, otherwise empty.
    pub mount: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionsCommand {
    List,
    Reset,
    Remove(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PendingAttachment {
    pub label: String,
    pub block: PromptBlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MinibufferKind {
    Command,
    TranscriptSearch,
    HistorySearch,
    Pipe,
    IndexLimit,
    IndexTag,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HistorySearchState {
    /// Deduplicated candidate prompts ordered newest-first.
    pub entries: Vec<String>,
    /// Indices into `entries` matching the current query (newest-first).
    pub matches: Vec<usize>,
    /// Selected index inside `matches` (0 = most recent match).
    pub selected: usize,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct MouseLayoutCache {
    pub transcript_area: Option<ratatui::layout::Rect>,
    pub transcript_row_items: Vec<(u16, usize)>,
    pub plan_banner_area: Option<ratatui::layout::Rect>,
    pub input_area: Option<ratatui::layout::Rect>,
    pub index_table_area: Option<ratatui::layout::Rect>,
    pub index_scroll_offset: usize,
}

/// Map a mouse click inside the wrapped chat input box to a global char index.
pub(crate) fn cursor_char_at_click(
    text: &str,
    width: usize,
    scroll_top: usize,
    rel_row: usize,
    rel_col: usize,
) -> usize {
    crate::tui::text_width::wrap_editor_text(text, width)
        .char_at_pos(scroll_top.saturating_add(rel_row), rel_col)
}

#[derive(Debug, Clone)]
pub(crate) struct MinibufferState {
    pub kind: MinibufferKind,
    pub buf: TextBuffer,
    pub viewport: InputViewport,
    pub history_idx: Option<usize>,
}

impl MinibufferState {
    pub(crate) fn new(kind: MinibufferKind, text: String) -> Self {
        Self {
            kind,
            buf: TextBuffer::new(text),
            viewport: InputViewport::default(),
            history_idx: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuotaNotice {
    pub severity: crate::acp::types::NoticeSeverity,
    pub summary: String,
}

fn is_quota_related_notice(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("usage limit")
        || lower.contains("credit")
}

pub(crate) struct AppState {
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
    pub agent_probe_requested: bool,
    pub pending_agent_build_start: Option<(&'static str, bool)>,
    pub cancel_agent_build: bool,
    pub available_sandboxes: Vec<SandboxOption>,
    /// Snapshot of the reference-repository registry for the `:refs-popup` popup.
    pub ref_options: Vec<RefOption>,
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
    pub skills: Arc<SkillRegistry>,
    pub pending_attachments: Vec<PendingAttachment>,
    pub queued_prompts: VecDeque<String>,
    pub deferred_queued_prompt_dispatch: bool,
    pub usage_used: u64,
    pub usage_size: u64,
    pub usage_cost: Option<UsageCost>,
    pub turn_received_usage_update: bool,
    pub agent_supports_quota: bool,
    pub quota_loading: bool,
    pub quota_snapshot: Option<QuotaSnapshot>,
    pub quota_error: Option<String>,
    pub quota_exceeded: Option<QuotaExceededInfo>,
    pub rate_limits: Vec<RateLimitInfo>,
    pub quota_notice: Option<QuotaNotice>,
    pub mcp_mode: String,
    pub mcp_call_count: Option<Arc<AtomicU64>>,
    pub mcp_access: McpAccessMode,
    pub git_status_summary: Option<String>,
    pub sandbox_name: Option<String>,
    pub sandbox_state: SandboxLiveState,
    /// Live handle shared with the active `SandboxSession` (read lock-free on draw).
    pub sandbox_state_handle: Option<AtomicSandboxState>,
    pub sandbox_platform: SandboxPlatform,
    /// Shared handle reflecting runtime-inspected sandbox `(os, arch)`.
    pub sandbox_platform_handle: Option<SharedSandboxPlatform>,
    pub refs_count: usize,
    pub checkpoint_count: usize,
    pub keymap: KeyMap,
    pub commands: CommandTable,
    pub chord_matcher: ChordMatcher,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub is_generating: bool,
    pub turn_started_at: Option<std::time::Instant>,
    pub has_unseen_output: bool,
    pub show_thoughts: bool,
    pub collapse_tools: bool,
    pub notify_mode: crate::config::NotifyMode,
    pub window_title: bool,
    pub mouse: bool,
    pub last_mouse_capture: Option<bool>,
    pub mouse_layout: MouseLayoutCache,
    pub last_transcript_click: Option<(usize, std::time::Instant)>,
    pub terminal_focused: bool,
    pub last_window_title: Option<String>,
    pub message_format: MessageFormat,
    pub edit_preview_lines: usize,
    pub search_preview_lines: usize,
    pub tick: usize,
    pub items: Vec<ChatItem>,
    pub plans: Vec<PlanState>,
    pub last_updated_plan_id: Option<String>,
    pub plan_banner_mode: PlanBannerMode,
    /// Per-item rendered-line cache for the virtualized transcript view.
    pub transcript_cache: TranscriptRenderCache,
    /// Cached rendered diffs, markdown blocks, and wrapped help sections.
    pub(crate) ui_caches: UiRenderCaches,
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
    pub pasted_chunks: Vec<PastedChunk>,
    pub next_paste_id: usize,
    pub stashed_prompt: Option<(String, Vec<PastedChunk>)>,
    /// Cursor position measured in Unicode scalar values (chars), NOT bytes!
    pub cursor_chars: usize,
    pub kill_buffer: KillBuffer,
    pub input_viewport: InputViewport,
    pub input_history: Vec<String>,
    pub history_idx: Option<usize>,
    pub history_search: Option<HistorySearchState>,
    pub minibuffer: Option<MinibufferState>,
    pub command_history: Vec<String>,
    pub command_matcher: SlashMatcher,
    pub command_popup: Option<SlashCompleteState>,
    pub pipe_history: Vec<String>,
    pub transcript_search_query: String,
    pub transcript_search_matches: Vec<usize>,
    pub modal: Option<ActiveModal>,
    pub pending_acp_permissions: VecDeque<PendingAcpPermission>,
    pub pending_acp_elicitations: VecDeque<PendingAcpElicitation>,
    pub active_url_elicitations: HashSet<String>,
    pub pending_sandbox_error: Option<crate::sandbox::SandboxStartError>,
    /// Vertical scroll offset of the full-screen help modal (reset on open).
    pub help_scroll: HelpScroll,
    /// Inline `/` search state for the full-screen help modal (reset on open/close).
    pub help_search: HelpSearchState,
    pub should_quit: bool,
    /// Fuzzy matcher for the slash-command popup; rebuilt whenever the
    /// agent's modes/models change (see [`AppState::rebuild_slash_matcher`]).
    pub slash_matcher: SlashMatcher,
    /// Live state of the slash-command autocomplete popup (`None` when closed).
    pub slash_popup: Option<SlashCompleteState>,
    /// Fuzzy matcher for `@path` file autocomplete in chat input.
    pub file_matcher: FileMatcher,
    /// Async completion channel for background `FileMatcher` indexing.
    pub(crate) file_index_tx: Option<tokio::sync::mpsc::Sender<file_complete::FileIndexResult>>,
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
    pub(super) hidden_job_status_calls: crate::util::BoundedFifoMap<String, Option<String>>,
    /// Unclaimed `McpToolEvent`s received from the embedded MCP server before ACP reports them.
    pub(super) pending_mcp_events: VecDeque<McpToolEvent>,
    /// Tracks `(args_hash, output_hash)` for seen ACP `tool_call_id`s to match late `McpToolEvent`s.
    pub(super) tool_call_hashes:
        crate::util::BoundedFifoMap<String, (Option<String>, Option<String>)>,
    pub loop_guard: LoopGuardConfig,
    pub(super) loop_tracker: ReadOnlyLoopTracker,
    pub loop_warning: Option<String>,
    pub(super) counted_loop_ids: crate::util::BoundedFifoSet<String>,
}

const MAX_HIDDEN_JOB_STATUS_CALLS: usize = 64;
const MAX_TRACKED_HASHES: usize = 128;
const MAX_COUNTED_LOOP_IDS: usize = 256;
pub(crate) const MAX_STREAMING_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const STREAMING_TRUNCATION_MARKER: &str = "\n… [message truncated at 2 MiB limit]";
pub(crate) const MAX_RESIDENT_ITEMS: usize = 2000;
const MAX_INPUT_HISTORY: usize = 200;
const MAX_INPUT_HISTORY_ENTRY_BYTES: usize = 16 * 1024;
const MAX_COMMAND_HISTORY: usize = 200;
const MAX_PIPE_HISTORY: usize = 200;
const MAX_ACP_DIFF_FILES: usize = 16;
const MAX_ACP_DIFF_LINES: usize = 200;

fn push_bounded_history(history: &mut Vec<String>, entry: String, max_entries: usize) {
    if entry.is_empty() || history.last() == Some(&entry) {
        return;
    }
    if history.len() >= max_entries {
        let drop_n = history.len() + 1 - max_entries;
        history.drain(..drop_n);
    }
    history.push(entry);
}

fn append_bounded_stream(buf: &mut String, chunk: &str) -> bool {
    if buf.len() >= MAX_STREAMING_MESSAGE_BYTES {
        if !buf.ends_with(STREAMING_TRUNCATION_MARKER) {
            buf.push_str(STREAMING_TRUNCATION_MARKER);
            return true;
        }
        return false;
    }
    let remaining = MAX_STREAMING_MESSAGE_BYTES - buf.len();
    if chunk.len() <= remaining {
        buf.push_str(chunk);
    } else {
        buf.push_str(crate::util::truncate_utf8_bytes(chunk, remaining));
        buf.push_str(STREAMING_TRUNCATION_MARKER);
    }
    true
}

fn clamp_stream_text(text: String) -> String {
    if text.len() <= MAX_STREAMING_MESSAGE_BYTES {
        text
    } else {
        format!(
            "{}{STREAMING_TRUNCATION_MARKER}",
            crate::util::truncate_utf8_bytes(&text, MAX_STREAMING_MESSAGE_BYTES)
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AppliedConfigOptions {
    pub updated_mode: bool,
    pub updated_model: bool,
}

fn sanitize_permission_request(mut req: PermissionRequest) -> PermissionRequest {
    req.tool_call.tool_call_id = req
        .tool_call
        .tool_call_id
        .as_deref()
        .map(sanitize_single_line);
    req.tool_call.title = req.tool_call.title.as_deref().map(sanitize_single_line);
    req.tool_call.kind = req.tool_call.kind.as_deref().map(sanitize_single_line);
    req.tool_call.status = req.tool_call.status.as_deref().map(sanitize_single_line);
    for loc in &mut req.tool_call.locations {
        loc.path = sanitize_single_line(&loc.path);
    }
    req.tool_call.text_content = req
        .tool_call
        .text_content
        .as_deref()
        .map(sanitize_terminal_text);
    for diff in &mut req.tool_call.diffs {
        diff.path = sanitize_single_line(&diff.path);
        diff.old_text = diff.old_text.as_deref().map(sanitize_terminal_text);
        diff.new_text = sanitize_terminal_text(&diff.new_text);
    }
    for opt in &mut req.options {
        opt.name = sanitize_single_line(&opt.name);
        if let Some(PermissionOptionKind::Unknown(raw)) = &mut opt.kind {
            *raw = sanitize_single_line(raw);
        }
    }
    req
}

struct SanitizedSessionMeta {
    agent_name: String,
    agent_version: String,
    current_mode: String,
    available_modes: Vec<ModeInfo>,
    current_model: String,
    available_models: Vec<ModelInfo>,
}

fn sanitize_config_options(opts: Vec<SessionConfigOption>) -> Vec<SessionConfigOption> {
    let sanitize_select = |mut s: crate::acp::types::SessionConfigSelectOption| {
        s.name = sanitize_single_line(&s.name);
        s.description = s.description.as_deref().map(sanitize_single_line);
        s
    };
    opts.into_iter()
        .map(|mut opt| {
            opt.name = sanitize_single_line(&opt.name);
            opt.category = opt.category.as_deref().map(sanitize_single_line);
            opt.description = opt.description.as_deref().map(sanitize_single_line);
            opt.options = opt
                .options
                .into_iter()
                .map(|entry| match entry {
                    SessionConfigOptionEntry::Option(s) => {
                        SessionConfigOptionEntry::Option(sanitize_select(s))
                    }
                    SessionConfigOptionEntry::Group(g) => {
                        SessionConfigOptionEntry::Group(SessionConfigSelectGroup {
                            group: g.group.as_deref().map(sanitize_single_line),
                            name: sanitize_single_line(&g.name),
                            options: g.options.into_iter().map(&sanitize_select).collect(),
                        })
                    }
                })
                .collect();
            opt
        })
        .collect()
}

fn sanitize_modes(modes: Vec<ModeInfo>) -> Vec<ModeInfo> {
    modes
        .into_iter()
        .map(|mode| ModeInfo {
            id: sanitize_single_line(&mode.id),
            name: sanitize_single_line(&mode.name),
            description: mode.description.as_deref().map(sanitize_single_line),
        })
        .collect()
}

fn sanitize_models(models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    models
        .into_iter()
        .map(|model| ModelInfo {
            model_id: sanitize_single_line(&model.model_id),
            name: sanitize_single_line(&model.name),
            description: model.description.as_deref().map(sanitize_single_line),
        })
        .collect()
}

fn sanitize_init_and_sess(
    agent_label: &str,
    init: &InitializeResult,
    sess: &SessionInitState,
) -> SanitizedSessionMeta {
    let agent_name = init
        .agent_info
        .as_ref()
        .and_then(AgentInfo::display_name)
        .unwrap_or_else(|| sanitize_single_line(agent_label));
    let agent_version = sanitize_single_line(
        &init
            .agent_info
            .as_ref()
            .and_then(|a| a.version.clone())
            .unwrap_or_default(),
    );

    let current_mode = sanitize_single_line(&sess.current_mode);
    let available_modes = sanitize_modes(sess.available_modes.clone());

    let current_model = sanitize_single_line(&sess.current_model);
    let available_models = sanitize_models(sess.available_models.clone());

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
    pub(crate) fn new(
        repo: RepoContext,
        agent_label: String,
        init: &InitializeResult,
        sess: &SessionInitState,
        mcp_mode: String,
        keymap: KeyMap,
        theme: Theme,
    ) -> Self {
        let mut app = Self::new_standalone(
            Some(repo.clone()),
            None,
            agent_label,
            mcp_mode.clone(),
            keymap,
            theme,
            StatusBarConfig::default(),
        );
        app.view = AppView::Chat;
        app.attach_agent_session(repo, init, sess, mcp_mode, None);
        app
    }

    pub(crate) fn new_standalone(
        initial_repo: Option<RepoContext>,
        cwd_repo: Option<RepoContext>,
        agent_label: String,
        mcp_mode: String,
        keymap: KeyMap,
        theme: Theme,
        status_bar: StatusBarConfig,
    ) -> Self {
        let commands = AppConfig::default().commands;
        let command_matcher = SlashMatcher::new(slash_complete::command_line_entries(&commands));
        let skills = Arc::new(SkillRegistry::default());
        let slash_matcher = SlashMatcher::new(slash_complete::all_commands(&[], &skills));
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
                display_root: None,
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
            agent_probe_requested: false,
            pending_agent_build_start: None,
            cancel_agent_build: false,
            available_sandboxes: Vec::new(),
            ref_options: Vec::new(),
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
            skills,
            pending_attachments: Vec::new(),
            queued_prompts: VecDeque::new(),
            deferred_queued_prompt_dispatch: false,
            usage_used: 0,
            usage_size: 0,
            usage_cost: None,
            turn_received_usage_update: false,
            agent_supports_quota: false,
            quota_loading: false,
            quota_snapshot: None,
            quota_error: None,
            quota_exceeded: None,
            rate_limits: Vec::new(),
            quota_notice: None,
            mcp_mode: sanitize_single_line(&mcp_mode),
            mcp_call_count: None,
            mcp_access: McpAccessMode::ReadOnly,
            git_status_summary,
            sandbox_name: None,
            sandbox_state: SandboxLiveState::Idle,
            sandbox_state_handle: None,
            sandbox_platform: SandboxPlatform::default(),
            sandbox_platform_handle: None,
            refs_count: 0,
            checkpoint_count: 0,
            chord_matcher: ChordMatcher::new(std::time::Duration::from_millis(
                keymap.chord_timeout_ms,
            )),
            keymap,
            commands,
            theme,
            status_bar,
            is_generating: false,
            turn_started_at: None,
            has_unseen_output: false,
            show_thoughts: true,
            collapse_tools: false,
            notify_mode: crate::config::NotifyMode::default(),
            window_title: true,
            mouse: true,
            last_mouse_capture: None,
            mouse_layout: MouseLayoutCache::default(),
            last_transcript_click: None,
            terminal_focused: true,
            last_window_title: None,
            message_format: MessageFormat::Markdown,
            edit_preview_lines: crate::config::DEFAULT_EDIT_PREVIEW_LINES,
            search_preview_lines: crate::config::DEFAULT_SEARCH_PREVIEW_LINES,
            tick: 0,
            items: Vec::new(),
            plans: Vec::new(),
            last_updated_plan_id: None,
            plan_banner_mode: PlanBannerMode::default(),
            transcript_cache: TranscriptRenderCache::new(),
            ui_caches: UiRenderCaches::default(),
            window_start_seq: None,
            chat_focus: ChatFocus::Input,
            selected_message_key: None,
            selection_pinned: true,
            needs_acp_rebuild: false,
            scroll_offset: 0,
            max_scroll: 0,
            auto_scroll: true,
            input: String::new(),
            pasted_chunks: Vec::new(),
            next_paste_id: 1,
            stashed_prompt: None,
            cursor_chars: 0,
            kill_buffer: KillBuffer::default(),
            input_viewport: InputViewport::default(),
            input_history: Vec::new(),
            history_idx: None,
            history_search: None,
            minibuffer: None,
            command_history: Vec::new(),
            command_matcher,
            command_popup: None,
            pipe_history: Vec::new(),
            transcript_search_query: String::new(),
            transcript_search_matches: Vec::new(),
            modal: None,
            pending_acp_permissions: VecDeque::new(),
            pending_acp_elicitations: VecDeque::new(),
            active_url_elicitations: HashSet::new(),
            pending_sandbox_error: None,
            help_scroll: HelpScroll::default(),
            help_search: HelpSearchState::default(),
            should_quit: false,
            slash_matcher,
            slash_popup: None,
            file_matcher: FileMatcher::new(),
            file_index_tx: None,
            file_popup: None,
            cursor_pos: None,
            msg_sanitizer: TerminalSanitizer::new(),
            thought_sanitizer: TerminalSanitizer::new(),
            hidden_job_status_calls: crate::util::BoundedFifoMap::new(MAX_HIDDEN_JOB_STATUS_CALLS),
            pending_mcp_events: VecDeque::new(),
            tool_call_hashes: crate::util::BoundedFifoMap::new(MAX_TRACKED_HASHES),
            loop_guard: LoopGuardConfig::default(),
            loop_tracker: ReadOnlyLoopTracker::new(LoopGuardConfig::default()),
            loop_warning: None,
            counted_loop_ids: crate::util::BoundedFifoSet::new(MAX_COUNTED_LOOP_IDS),
        }
    }

    pub(crate) fn set_loop_guard(&mut self, cfg: LoopGuardConfig) {
        self.loop_guard = cfg.clone();
        self.loop_tracker.update_config(cfg);
    }

    pub(crate) fn attach_agent_session(
        &mut self,
        repo: RepoContext,
        init: &InitializeResult,
        sess: &SessionInitState,
        mcp_mode: String,
        mcp_call_count: Option<Arc<AtomicU64>>,
    ) {
        if self.repo.root != repo.root {
            self.file_matcher.invalidate();
            self.file_popup = None;
        }
        self.active_repo_root = Some(repo.root.clone());
        self.repo = repo;
        self.mcp_mode = sanitize_single_line(&mcp_mode);
        self.mcp_call_count = mcp_call_count;
        self.agent_status = "ready".to_string();
        self.read_only = false;
        self.apply_session_metadata(init, sess);
    }

    pub(crate) fn apply_session_metadata(
        &mut self,
        init: &InitializeResult,
        sess: &SessionInitState,
    ) {
        self.stop_turn();
        self.reset_stream_sanitizers();
        self.cancel_acp_interactions();
        let meta = sanitize_init_and_sess(&self.agent_label, init, sess);
        self.agent_name = meta.agent_name;
        self.agent_version = meta.agent_version;
        self.agent_supports_quota = init.supports_quota();
        self.session_id = sess.session_id.clone();
        self.current_mode = meta.current_mode;
        self.available_modes = meta.available_modes;
        self.current_model = meta.current_model;
        self.available_models = meta.available_models;
        self.config_options = sanitize_config_options(sess.config_options.clone());
        self.available_commands = sanitize_available_commands(sess.available_commands.clone());
        self.pending_attachments.clear();
        self.queued_prompts.clear();
        self.deferred_queued_prompt_dispatch = false;
        self.pasted_chunks.clear();
        self.next_paste_id = 1;
        self.reset_usage();
        self.rebuild_slash_matcher();
    }

    pub(crate) fn config_option_id(&self, category: &str) -> Option<&str> {
        select_config_option_id(&self.config_options, category)
    }

    fn set_current_model_clean(&mut self, clean: String) {
        if !self.current_model.is_empty() && !clean.is_empty() && clean != self.current_model {
            self.usage_size = 0;
        }
        self.current_model = clean;
    }

    pub(crate) fn apply_config_options(
        &mut self,
        opts: Vec<SessionConfigOption>,
    ) -> AppliedConfigOptions {
        self.config_options = sanitize_config_options(opts);
        let mut applied = AppliedConfigOptions::default();
        let mut catalog_changed = false;

        if let Some(opt) = find_select_config_option(&self.config_options, "mode") {
            if let Some(v) = opt
                .current_value
                .as_ref()
                .and_then(ConfigOptionValue::as_str)
            {
                self.current_mode = sanitize_single_line(v);
                applied.updated_mode = true;
            }
            let modes = sanitize_modes(opt.to_mode_infos());
            if !modes.is_empty() {
                self.available_modes = modes;
                catalog_changed = true;
            }
        }

        if let Some(opt) = find_select_config_option(&self.config_options, "model") {
            let next_model = opt
                .current_value
                .as_ref()
                .and_then(ConfigOptionValue::as_str)
                .map(sanitize_single_line);
            let models = sanitize_models(opt.to_model_infos());
            if let Some(clean) = next_model {
                self.set_current_model_clean(clean);
                applied.updated_model = true;
            }
            if !models.is_empty() {
                self.available_models = models;
                catalog_changed = true;
            }
        }

        if catalog_changed {
            self.rebuild_slash_matcher();
        }
        applied
    }

    pub(crate) fn apply_mode_result(
        &mut self,
        requested_mode: &str,
        result: Option<SetSessionConfigOptionResult>,
    ) {
        let updated = result
            .filter(|res| !res.config_options.is_empty())
            .map(|res| self.apply_config_options(res.config_options))
            .is_some_and(|applied| applied.updated_mode);
        if !updated {
            self.current_mode = sanitize_single_line(requested_mode);
        }
    }

    pub(crate) fn apply_model_result(
        &mut self,
        requested_model: &str,
        result: Option<SetSessionConfigOptionResult>,
    ) {
        let updated = result
            .filter(|res| !res.config_options.is_empty())
            .map(|res| self.apply_config_options(res.config_options))
            .is_some_and(|applied| applied.updated_model);
        if !updated {
            self.set_current_model_clean(sanitize_single_line(requested_model));
        }
    }

    pub(crate) fn apply_config_option_result(
        &mut self,
        config_id: &str,
        value: &ConfigOptionValue,
        result: SetSessionConfigOptionResult,
    ) {
        if !result.config_options.is_empty() {
            self.apply_config_options(result.config_options);
            return;
        }
        let Some(opt) = self.config_options.iter_mut().find(|o| o.id == config_id) else {
            return;
        };
        opt.current_value = Some(value.clone());
        let is_mode = !opt.is_boolean()
            && (opt.category.as_deref() == Some("mode")
                || (opt.category.as_deref().is_none_or(str::is_empty) && opt.id == "mode"));
        let is_model = !opt.is_boolean()
            && (opt.category.as_deref() == Some("model")
                || (opt.category.as_deref().is_none_or(str::is_empty) && opt.id == "model"));
        if is_mode && let Some(v) = value.as_str() {
            self.current_mode = sanitize_single_line(v);
        } else if is_model && let Some(v) = value.as_str() {
            self.set_current_model_clean(sanitize_single_line(v));
        }
    }

    pub(crate) fn detach_agent_runtime(&mut self, status: String) {
        self.cancel_acp_interactions();
        self.session_id.clear();
        self.available_commands.clear();
        self.pending_attachments.clear();
        self.queued_prompts.clear();
        self.deferred_queued_prompt_dispatch = false;
        self.pasted_chunks.clear();
        self.next_paste_id = 1;
        self.stashed_prompt = None;
        self.rebuild_slash_matcher();
        self.mcp_call_count = None;
        self.pending_workspace_hint = None;
        self.pending_sandbox_notice = None;
        self.sandbox_state_handle = None;
        self.sandbox_state = SandboxLiveState::Idle;
        self.sandbox_platform_handle = None;
        self.sandbox_platform = SandboxPlatform::default();
        self.reset_usage();
        self.reset_quota();
        self.agent_status = status;
    }

    pub(crate) fn matches_active_session(&self, session_id: Option<&str>) -> bool {
        if self.session_id.is_empty() {
            return false;
        }
        match session_id.filter(|s| !s.is_empty()) {
            Some(sid) => sid == self.session_id,
            None => true,
        }
    }

    fn prune_stale_acp_permissions(&mut self) {
        let drained = std::mem::take(&mut self.pending_acp_permissions);
        for pending in drained {
            if pending.reply.is_closed() {
                continue;
            }
            if !self.matches_active_session(pending.req.session_id.as_deref()) {
                let _ = pending.reply.send(PermissionOutcome::Cancelled);
                continue;
            }
            self.pending_acp_permissions.push_back(pending);
        }
    }

    pub(crate) fn enqueue_acp_permission(
        &mut self,
        req: PermissionRequest,
        reply: oneshot::Sender<PermissionOutcome>,
    ) {
        if reply.is_closed() {
            return;
        }
        if !self.matches_active_session(req.session_id.as_deref()) {
            tracing::debug!(
                "Ignoring permission request for inactive session '{:?}' (active='{}')",
                req.session_id,
                self.session_id
            );
            let _ = reply.send(PermissionOutcome::Cancelled);
            return;
        }
        let req = sanitize_permission_request(req);
        if self.modal.is_none() {
            self.modal = Some(ActiveModal::Permission {
                req,
                reply: Some(reply),
                selected: 0,
                scroll: 0,
                reason_input: None,
                is_acp: true,
            });
            return;
        }
        self.prune_stale_acp_permissions();
        if self.pending_acp_permissions.len() >= MAX_PENDING_ACP_PERMISSIONS {
            let title = req.tool_call.title.as_deref().unwrap_or("tool").to_string();
            let _ = reply.send(PermissionOutcome::Cancelled);
            self.push_notice(format!(
                "Permission request queue full (limit {MAX_PENDING_ACP_PERMISSIONS}); cancelled: {title}"
            ));
            return;
        }
        self.pending_acp_permissions
            .push_back(PendingAcpPermission { req, reply });
    }

    pub(crate) fn promote_next_acp_permission(&mut self) -> bool {
        if self.modal.is_some() {
            return false;
        }
        while let Some(pending) = self.pending_acp_permissions.pop_front() {
            if pending.reply.is_closed() {
                continue;
            }
            if !self.matches_active_session(pending.req.session_id.as_deref()) {
                let _ = pending.reply.send(PermissionOutcome::Cancelled);
                continue;
            }
            self.modal = Some(ActiveModal::Permission {
                req: pending.req,
                reply: Some(pending.reply),
                selected: 0,
                scroll: 0,
                reason_input: None,
                is_acp: true,
            });
            return true;
        }
        false
    }

    pub(crate) fn pending_acp_permission_count(&self) -> usize {
        self.pending_acp_permissions
            .iter()
            .filter(|p| !p.reply.is_closed())
            .count()
    }

    pub(crate) fn pending_acp_elicitation_count(&self) -> usize {
        self.pending_acp_elicitations
            .iter()
            .filter(|p| !p.reply.is_closed())
            .count()
    }

    pub(crate) fn promote_pending_sandbox_error(&mut self) -> bool {
        if self.modal.is_some() {
            return false;
        }
        let Some(err) = self.pending_sandbox_error.take() else {
            return false;
        };
        if self.sandbox_name.as_deref() == Some(err.name.as_str()) {
            self.modal = Some(ActiveModal::SandboxError {
                name: sanitize_single_line(&err.name),
                message: sanitize_terminal_text(&err.message),
                scroll: 0,
            });
            return true;
        }
        false
    }

    pub(crate) fn matches_elicitation_scope(&self, req: &ElicitationRequest) -> bool {
        if req.session_id.as_deref().is_some_and(|s| !s.is_empty()) {
            self.matches_active_session(req.session_id.as_deref())
        } else if req.request_id.is_some() {
            true
        } else {
            !self.session_id.is_empty()
        }
    }

    fn prune_stale_acp_elicitations(&mut self) {
        let drained = std::mem::take(&mut self.pending_acp_elicitations);
        for pending in drained {
            if pending.reply.is_closed() {
                continue;
            }
            if !self.matches_elicitation_scope(&pending.req) {
                let _ = pending.reply.send(ElicitationOutcome::Cancel);
                continue;
            }
            self.pending_acp_elicitations.push_back(pending);
        }
    }

    pub(crate) fn enqueue_acp_elicitation(
        &mut self,
        req: ElicitationRequest,
        reply: oneshot::Sender<ElicitationOutcome>,
    ) {
        if reply.is_closed() {
            return;
        }
        if !self.matches_elicitation_scope(&req) {
            tracing::debug!(
                "Ignoring elicitation request for inactive session '{:?}' (active='{}')",
                req.session_id,
                self.session_id
            );
            let _ = reply.send(ElicitationOutcome::Cancel);
            return;
        }
        if self.modal.is_none() {
            self.modal = Some(ActiveModal::Elicitation(Box::new(
                ElicitationModalState::from_request(req, reply),
            )));
            return;
        }
        self.prune_stale_acp_elicitations();
        if self.pending_acp_elicitations.len() >= MAX_PENDING_ACP_ELICITATIONS {
            let _ = reply.send(ElicitationOutcome::Cancel);
            self.push_notice(format!(
                "Elicitation request queue full (limit {MAX_PENDING_ACP_ELICITATIONS}); cancelled request."
            ));
            return;
        }
        self.pending_acp_elicitations
            .push_back(PendingAcpElicitation { req, reply });
    }

    pub(crate) fn promote_next_acp_elicitation(&mut self) -> bool {
        if self.modal.is_some() {
            return false;
        }
        while let Some(pending) = self.pending_acp_elicitations.pop_front() {
            if pending.reply.is_closed() {
                continue;
            }
            if !self.matches_elicitation_scope(&pending.req) {
                let _ = pending.reply.send(ElicitationOutcome::Cancel);
                continue;
            }
            self.modal = Some(ActiveModal::Elicitation(Box::new(
                ElicitationModalState::from_request(pending.req, pending.reply),
            )));
            return true;
        }
        false
    }

    pub(crate) fn promote_next_acp_modal(&mut self) -> bool {
        self.promote_next_acp_permission() || self.promote_next_acp_elicitation()
    }

    pub(crate) fn cancel_acp_elicitations(&mut self) {
        for pending in self.pending_acp_elicitations.drain(..) {
            let _ = pending.reply.send(ElicitationOutcome::Cancel);
        }
        if matches!(&self.modal, Some(ActiveModal::Elicitation(_)))
            && let Some(ActiveModal::Elicitation(mut state)) = self.modal.take()
        {
            state.submit_outcome(ElicitationOutcome::Cancel);
        }
    }

    pub(crate) fn cancel_acp_interactions(&mut self) {
        self.cancel_acp_permissions();
        self.cancel_acp_elicitations();
        self.active_url_elicitations.clear();
    }

    pub(crate) fn record_accepted_url_elicitation(&mut self, elicitation_id: String) {
        if elicitation_id.is_empty() {
            return;
        }
        if self.active_url_elicitations.len() >= MAX_ACTIVE_URL_ELICITATIONS
            && let Some(evict) = self.active_url_elicitations.iter().next().cloned()
        {
            self.active_url_elicitations.remove(&evict);
        }
        self.active_url_elicitations.insert(elicitation_id);
    }

    pub(crate) fn handle_elicitation_complete(&mut self, elicitation_id: &str) {
        let clean = crate::acp::elicitation::sanitize_elicitation_id(elicitation_id);
        if clean.is_empty() {
            return;
        }
        if let Some(ActiveModal::Elicitation(state)) = &mut self.modal
            && let ElicitationModalKind::Url(url_state) = &mut state.kind
            && url_state.elicitation_id == clean
        {
            url_state.completed = true;
            return;
        }
        if self.active_url_elicitations.remove(&clean) {
            self.push_notice(format!("Elicitation completed ({clean})."));
        } else {
            tracing::debug!("Ignoring elicitation/complete for unknown id '{clean}'");
        }
    }

    pub(crate) fn cancel_acp_permissions(&mut self) {
        for pending in self.pending_acp_permissions.drain(..) {
            let _ = pending.reply.send(PermissionOutcome::Cancelled);
        }
        if matches!(
            &self.modal,
            Some(ActiveModal::Permission { is_acp: true, .. })
        ) && let Some(ActiveModal::Permission { mut reply, .. }) = self.modal.take()
            && let Some(tx) = reply.take()
        {
            let _ = tx.send(PermissionOutcome::Cancelled);
        }
    }

    /// Clear cached context-window token usage counters.
    pub(crate) fn reset_usage(&mut self) {
        self.usage_used = 0;
        self.usage_size = 0;
        self.usage_cost = None;
        self.turn_received_usage_update = false;
    }

    /// Clear connection-scoped account quota and rate-limit state.
    pub(crate) fn reset_quota(&mut self) {
        self.agent_supports_quota = false;
        self.quota_loading = false;
        self.quota_snapshot = None;
        self.quota_error = None;
        self.quota_exceeded = None;
        self.rate_limits.clear();
        self.quota_notice = None;
    }

    pub(crate) fn apply_quota_snapshot(&mut self, snap: QuotaSnapshot) {
        self.quota_loading = false;
        self.quota_error = None;
        self.quota_snapshot = Some(snap);
    }

    pub(crate) fn apply_quota_status_result(&mut self, result: Result<QuotaSnapshot, String>) {
        match result {
            Ok(snap) => self.apply_quota_snapshot(snap),
            Err(err) => {
                self.quota_loading = false;
                self.quota_error = Some(crate::util::truncate_chars(
                    &sanitize_single_line(&err),
                    240,
                ));
            }
        }
    }

    pub(crate) fn apply_rate_limits(&mut self, limits: Vec<RateLimitInfo>) {
        for entry in limits {
            crate::acp::wire::upsert_rate_limit(&mut self.rate_limits, entry);
        }
    }

    pub(crate) fn apply_quota_exceeded(&mut self, info: QuotaExceededInfo) {
        self.quota_exceeded = Some(info);
    }

    pub(crate) fn agent_advertises_usage_command(&self) -> bool {
        self.available_commands.iter().any(|c| {
            c.name
                .trim()
                .trim_start_matches('/')
                .eq_ignore_ascii_case("usage")
        })
    }

    pub(crate) fn push_notice(&mut self, msg: String) {
        if self.view == AppView::Index {
            self.index.status_flash = Some(msg);
        } else {
            self.items.push(ChatItem::SystemNotice(msg));
        }
    }

    pub(crate) fn open_folder_picker(&mut self) {
        let total = self.index.folder_count();
        let mut filter = PickerFilter::new(total);
        filter.selected = self.index.selected_folder.min(total.saturating_sub(1));
        self.modal = Some(ActiveModal::FolderPicker { filter });
    }

    pub(crate) fn current_sandbox_state(&self) -> SandboxLiveState {
        self.sandbox_state_handle
            .as_ref()
            .map_or(self.sandbox_state, |h| h.load())
    }

    pub(crate) fn current_sandbox_platform(&self) -> SandboxPlatform {
        self.sandbox_platform_handle
            .as_ref()
            .map_or_else(|| self.sandbox_platform.clone(), |h| h.load())
    }

    pub(crate) fn mcp_calls(&self) -> Option<u64> {
        self.mcp_call_count
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
    }

    pub(crate) fn start_turn(&mut self) {
        self.is_generating = true;
        self.turn_started_at = Some(std::time::Instant::now());
        self.auto_scroll = true;
        self.has_unseen_output = false;
        self.turn_received_usage_update = false;
        self.deferred_queued_prompt_dispatch = false;
        self.reset_loop_guard();
    }

    pub(crate) fn stop_turn(&mut self) {
        self.is_generating = false;
        self.turn_started_at = None;
        self.reset_loop_guard();
    }

    pub(crate) fn active_turn_phase(&self) -> String {
        if matches!(self.modal, Some(ActiveModal::Permission { .. })) {
            return "Waiting for permission…".to_string();
        }
        if matches!(self.modal, Some(ActiveModal::Elicitation(_))) {
            return "Waiting for input…".to_string();
        }
        let mut last_non_user: Option<&ChatItem> = None;
        for item in self.items.iter().rev() {
            match item {
                ChatItem::UserMessage { .. } => break,
                ChatItem::ToolCallBlock {
                    title,
                    kind,
                    status,
                    input_preview,
                    display,
                    ..
                } if matches!(status.as_str(), "in_progress" | "pending") => {
                    let search_subject = display
                        .is_none()
                        .then(|| {
                            parse_search_call_display(kind.as_deref(), input_preview.as_deref())
                        })
                        .flatten();
                    let raw_name = match &search_subject {
                        Some(search) => search.subject.as_str(),
                        None => display
                            .as_deref()
                            .map(|d| d.tool.as_str())
                            .unwrap_or_else(|| display_tool_title(title)),
                    };
                    let short = truncate_chars(&sanitize_single_line(raw_name), 28);
                    return format!("Running {short}…");
                }
                other => {
                    if last_non_user.is_none() {
                        last_non_user = Some(other);
                    }
                }
            }
        }
        match last_non_user {
            Some(ChatItem::ThoughtBlock { .. }) => "Thinking…".to_string(),
            Some(ChatItem::AssistantMessage { .. }) => "Responding…".to_string(),
            _ => "Working…".to_string(),
        }
    }

    pub(super) fn reset_loop_guard(&mut self) {
        self.loop_tracker.reset();
        self.counted_loop_ids.clear();
        self.loop_warning = None;
    }

    pub(crate) fn reset_stream_sanitizers(&mut self) {
        self.msg_sanitizer.reset();
        self.thought_sanitizer.reset();
        self.hidden_job_status_calls.clear();
        self.pending_mcp_events.clear();
        self.tool_call_hashes.clear();
    }

    pub(crate) fn set_commands(&mut self, table: CommandTable) {
        self.commands = table;
        self.command_matcher =
            SlashMatcher::new(slash_complete::command_line_entries(&self.commands));
        if self.command_popup.is_some() {
            self.refresh_command_popup();
        }
    }

    /// Update the active `devacp` skill registry and rebuild `/` autocomplete.
    pub(crate) fn set_skills(&mut self, skills: Arc<SkillRegistry>) {
        self.skills = skills;
        self.rebuild_slash_matcher();
    }

    /// Rebuild the slash-command matcher after skills or agent commands change.
    pub(crate) fn rebuild_slash_matcher(&mut self) {
        let cmds = slash_complete::all_commands(&self.available_commands, &self.skills);
        self.slash_matcher = SlashMatcher::new(cmds);
        // Re-filter the open popup against the new command set, if any.
        if self.slash_popup.is_some() {
            self.refresh_slash_popup();
        }
    }

    /// Recompute the slash popup state from the current input and cursor.
    /// Closes the popup when the activation rules no longer hold.
    pub(crate) fn refresh_slash_popup(&mut self) {
        if !slash_complete::popup_active(&self.input, self.cursor_chars) {
            self.slash_popup = None;
            self.refresh_file_popup();
            return;
        }
        let query = slash_complete::extract_query(&self.input, self.cursor_chars);
        let mut matches = self.slash_matcher.match_indices(&query);
        // Strict search found nothing: fall back to fuzzy matching against
        // the full command names (including any arguments).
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
                self.slash_popup = Some(SlashCompleteState {
                    query,
                    selected: 0,
                    matches,
                });
            }
        }
        self.refresh_file_popup();
    }

    /// Recompute `@path` file autocomplete state from the current input/cursor.
    pub(crate) fn refresh_file_popup(&mut self) {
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
        if let Some(tx) = self.file_index_tx.clone() {
            if let Some((root, generation)) = self.file_matcher.begin_async_load(&self.repo.root) {
                let root_clone = root.clone();
                tokio::spawn(async move {
                    let files = tokio::task::spawn_blocking(move || {
                        file_complete::build_indexed_files(
                            &root_clone,
                            file_complete::MAX_INDEXED_FILES,
                        )
                    })
                    .await
                    .unwrap_or_default();
                    let _ = tx
                        .send(file_complete::FileIndexResult {
                            root,
                            generation,
                            files,
                        })
                        .await;
                });
            }
        } else {
            self.file_matcher.ensure_loaded(&self.repo.root);
        }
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

    pub(crate) fn file_popup_next(&mut self) {
        if let Some(state) = &mut self.file_popup
            && !state.matches.is_empty()
        {
            state.selected = (state.selected + 1) % state.matches.len();
        }
    }

    pub(crate) fn file_popup_prev(&mut self) {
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

    pub(crate) fn file_popup_substitute(&mut self) -> bool {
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
        let add_space = !self
            .input
            .get(end_byte..)
            .is_some_and(|rest| rest.starts_with(char::is_whitespace));
        let replacement = if add_space { format!("{path} ") } else { path };
        self.input.replace_range(start_byte..end_byte, &replacement);
        self.cursor_chars = state.token_start + replacement.chars().count();
        self.prune_unused_pasted_chunks();
        self.input_viewport.follow_cursor = true;
        true
    }

    /// Move the popup highlight down (wrapping). No-op when closed.
    pub(crate) fn slash_popup_next(&mut self) {
        if let Some(state) = &mut self.slash_popup
            && !state.matches.is_empty()
        {
            state.selected = (state.selected + 1) % state.matches.len();
        }
    }

    /// Move the popup highlight up (wrapping). No-op when closed.
    pub(crate) fn slash_popup_prev(&mut self) {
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
    pub(crate) fn slash_popup_selected(&self) -> Option<&slash_complete::SlashCommand> {
        let state = self.slash_popup.as_ref()?;
        state
            .matches
            .get(state.selected)
            .and_then(|&idx| self.slash_matcher.command(idx))
    }

    /// Substitute the highlighted popup command into the input, placing the
    /// cursor after it. Closes the popup.
    pub(crate) fn slash_popup_substitute(&mut self) {
        if let Some(cmd) = self.slash_popup_selected().cloned() {
            self.input = cmd.name;
            self.cursor_chars = self.input.chars().count();
            self.prune_unused_pasted_chunks();
            self.input_viewport.follow_cursor = true;
        }
        self.slash_popup = None;
    }

    pub(crate) fn insert_char(&mut self, c: char) {
        self.kill_buffer.break_chain();
        buf_insert_char(&mut self.input, &mut self.cursor_chars, c);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn insert_str(&mut self, s: &str) {
        self.kill_buffer.break_chain();
        buf_insert_str(&mut self.input, &mut self.cursor_chars, s);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn insert_pasted_text(&mut self, sanitized: &str) {
        let current_expanded_bytes = self.input.len()
            + self
                .pasted_chunks
                .iter()
                .map(|c| c.content.len())
                .sum::<usize>();
        let remaining =
            crate::tui::editor::MAX_CHAT_EDITOR_BYTES.saturating_sub(current_expanded_bytes);
        let bounded = crate::util::truncate_utf8_bytes(sanitized, remaining);
        if bounded.is_empty() {
            return;
        }
        let line_count = bounded.lines().count();
        let char_count = bounded.chars().count();
        if (line_count >= PASTE_CHIP_MIN_LINES || char_count >= PASTE_CHIP_MIN_CHARS)
            && self.pasted_chunks.len() < MAX_PASTED_CHIPS
        {
            let id = self.next_paste_id;
            self.next_paste_id = self.next_paste_id.saturating_add(1);
            let token = if line_count > 1 {
                format!("[Pasted #{id} +{line_count}L]")
            } else {
                format!("[Pasted #{id} {char_count}c]")
            };
            self.pasted_chunks.push(PastedChunk {
                token: token.clone(),
                content: bounded.to_string(),
            });
            self.insert_str(&token);
        } else {
            self.insert_str(bounded);
        }
    }

    fn try_delete_paste_chip_before_cursor(&mut self) -> bool {
        if self.pasted_chunks.is_empty() || self.cursor_chars == 0 {
            return false;
        }
        let cursor_byte = char_to_byte(&self.input, self.cursor_chars);
        let Some(prefix) = self.input.get(..cursor_byte) else {
            return false;
        };
        let found = self
            .pasted_chunks
            .iter()
            .find(|c| prefix.ends_with(c.token.as_str()))
            .map(|c| (c.token.len(), c.token.chars().count()));
        let Some((token_bytes, token_chars)) = found else {
            return false;
        };
        let start_byte = cursor_byte.saturating_sub(token_bytes);
        self.input.replace_range(start_byte..cursor_byte, "");
        self.cursor_chars = self.cursor_chars.saturating_sub(token_chars);
        self.prune_unused_pasted_chunks();
        self.input_viewport.follow_cursor = true;
        self.history_idx = None;
        self.refresh_slash_popup();
        true
    }

    pub(crate) fn prune_unused_pasted_chunks(&mut self) {
        if self.pasted_chunks.is_empty() {
            return;
        }
        let input = &self.input;
        self.pasted_chunks
            .retain(|c| input.contains(c.token.as_str()));
        if self.pasted_chunks.is_empty() {
            self.next_paste_id = 1;
        }
    }

    fn sync_next_paste_id(&mut self) {
        let max_id = self
            .pasted_chunks
            .iter()
            .filter_map(|c| {
                let rest = c.token.strip_prefix("[Pasted #")?;
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                digits.parse::<usize>().ok()
            })
            .max();
        self.next_paste_id = max_id.map_or(1, |id| id.saturating_add(1));
    }

    pub(crate) fn backspace(&mut self) {
        self.kill_buffer.break_chain();
        if self.try_delete_paste_chip_before_cursor() {
            return;
        }
        buf_backspace(&mut self.input, &mut self.cursor_chars);
        self.prune_unused_pasted_chunks();
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn delete_char(&mut self) {
        self.kill_buffer.break_chain();
        buf_delete_char(&mut self.input, self.cursor_chars);
        self.prune_unused_pasted_chunks();
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn move_left(&mut self) {
        self.kill_buffer.break_chain();
        self.cursor_chars = prev_grapheme_char_pos(&self.input, self.cursor_chars);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn move_right(&mut self) {
        self.kill_buffer.break_chain();
        self.cursor_chars = next_grapheme_char_pos(&self.input, self.cursor_chars);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    #[cfg(test)]
    pub(crate) fn move_home(&mut self) {
        self.kill_buffer.break_chain();
        self.cursor_chars = 0;
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn move_line_start(&mut self) {
        self.kill_buffer.break_chain();
        buf_move_line_start(&self.input, &mut self.cursor_chars);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn move_line_end(&mut self) {
        self.kill_buffer.break_chain();
        buf_move_line_end(&self.input, &mut self.cursor_chars);
        self.input_viewport.follow_cursor = true;
        self.refresh_slash_popup();
    }

    pub(crate) fn apply_input_edit(&mut self, id: crate::rc::commands::CommandId) -> bool {
        if id == crate::rc::commands::CommandId::Backspace {
            self.kill_buffer.break_chain();
            if self.try_delete_paste_chip_before_cursor() {
                return true;
            }
        }
        let outcome = apply_text_edit_command(
            &mut self.input,
            &mut self.cursor_chars,
            &mut self.kill_buffer,
            id,
            TextEditOptions {
                multiline: true,
                max_bytes: Some(crate::tui::editor::MAX_CHAT_EDITOR_BYTES),
            },
        );
        if outcome.handled {
            self.input_viewport.follow_cursor = true;
            if outcome.changed {
                self.history_idx = None;
                self.prune_unused_pasted_chunks();
            }
            self.refresh_slash_popup();
        }
        outcome.handled
    }

    /// Move the input cursor up by one wrapped visual row. Returns `false` when
    /// already on the top visual row so callers can fall back to history.
    pub(crate) fn move_input_up(&mut self) -> bool {
        self.kill_buffer.break_chain();
        if !move_wrapped_vertical(
            &self.input,
            &mut self.cursor_chars,
            &mut self.input_viewport,
            -1,
        ) {
            return false;
        }
        self.refresh_slash_popup();
        true
    }

    /// Move the input cursor down by one wrapped visual row. Returns `false`
    /// when already on the bottom visual row so callers can fall back to history.
    pub(crate) fn move_input_down(&mut self) -> bool {
        self.kill_buffer.break_chain();
        if !move_wrapped_vertical(
            &self.input,
            &mut self.cursor_chars,
            &mut self.input_viewport,
            1,
        ) {
            return false;
        }
        self.refresh_slash_popup();
        true
    }

    pub(crate) fn scroll_input_up(&mut self, lines: usize) {
        self.input_viewport.scroll = self.input_viewport.scroll.saturating_sub(lines);
        self.input_viewport.follow_cursor = false;
    }

    pub(crate) fn scroll_input_down(&mut self, lines: usize) {
        self.input_viewport.scroll = self
            .input_viewport
            .scroll
            .saturating_add(lines)
            .min(self.input_viewport.max_scroll);
        self.input_viewport.follow_cursor = false;
    }

    pub(crate) fn take_input(&mut self) -> String {
        self.kill_buffer.break_chain();
        let taken = std::mem::take(&mut self.input);
        let chunks = std::mem::take(&mut self.pasted_chunks);
        self.next_paste_id = 1;
        let expanded = if chunks.is_empty() {
            taken
        } else {
            expand_pasted_chunks(&taken, &chunks)
        };
        self.cursor_chars = 0;
        self.input_viewport.scroll = 0;
        self.input_viewport.max_scroll = 0;
        self.input_viewport.follow_cursor = true;
        self.history_idx = None;
        self.slash_popup = None;
        self.file_popup = None;
        let trimmed = expanded.trim();
        if !trimmed.is_empty() {
            let entry = crate::util::truncate_utf8_bytes(trimmed, MAX_INPUT_HISTORY_ENTRY_BYTES)
                .to_string();
            push_bounded_history(&mut self.input_history, entry, MAX_INPUT_HISTORY);
        }
        expanded
    }

    pub(crate) fn enqueue_prompt(&mut self, text: String) -> bool {
        if self.queued_prompts.len() >= MAX_QUEUED_PROMPTS {
            return false;
        }
        self.queued_prompts.push_back(text);
        true
    }

    pub(crate) fn pop_queued_prompt_front(&mut self) -> Option<String> {
        self.queued_prompts.pop_front()
    }

    pub(crate) fn pop_queued_prompt_back_into_input(&mut self) -> bool {
        let Some(text) = self.queued_prompts.pop_back() else {
            return false;
        };
        self.kill_buffer.break_chain();
        self.input = text;
        self.prune_unused_pasted_chunks();
        self.cursor_chars = self.input.chars().count();
        self.input_viewport.scroll = 0;
        self.input_viewport.follow_cursor = true;
        self.history_idx = None;
        self.refresh_slash_popup();
        true
    }

    pub(crate) fn clear_queued_prompts(&mut self) -> usize {
        let n = self.queued_prompts.len();
        self.queued_prompts.clear();
        self.deferred_queued_prompt_dispatch = false;
        n
    }

    pub(crate) fn clear_active_session_state(&mut self) {
        self.devacp_session_id = None;
        self.active_parent_session_id = None;
        self.session_title = None;
        self.items.clear();
        self.flushed_item_count = 0;
        self.clear_plans();
        self.transcript_cache.invalidate_all();
        self.window_start_seq = None;
        self.pending_replay_context = None;
        self.pending_workspace_hint = None;
        self.pending_sandbox_notice = None;
        self.needs_acp_rebuild = false;
        self.read_only = false;
        self.selected_message_key = None;
        self.selection_pinned = true;
        self.transcript_search_query.clear();
        self.transcript_search_matches.clear();
        self.scroll_offset = 0;
        self.auto_scroll = true;
        self.has_unseen_output = false;
        self.deferred_queued_prompt_dispatch = false;
        self.stop_turn();
        self.reset_stream_sanitizers();
    }

    pub(crate) fn restore_input_if_empty(&mut self, prompt: String) {
        if self.input.is_empty() {
            self.input = prompt;
            self.prune_unused_pasted_chunks();
            self.cursor_chars = self.input.chars().count();
            self.input_viewport.follow_cursor = true;
        }
    }

    pub(crate) fn stash_or_restore_prompt(&mut self) -> bool {
        if !self.input.is_empty() {
            let cur = (
                std::mem::take(&mut self.input),
                std::mem::take(&mut self.pasted_chunks),
            );
            let (next_input, next_chunks) = self.stashed_prompt.replace(cur).unwrap_or_default();
            self.input = next_input;
            self.pasted_chunks = next_chunks;
        } else if let Some((prev_input, prev_chunks)) = self.stashed_prompt.take() {
            self.input = prev_input;
            self.pasted_chunks = prev_chunks;
        } else {
            return false;
        }
        self.prune_unused_pasted_chunks();
        self.sync_next_paste_id();
        self.kill_buffer.break_chain();
        self.cursor_chars = self.input.chars().count();
        self.input_viewport.scroll = 0;
        self.input_viewport.follow_cursor = true;
        self.history_idx = None;
        self.refresh_slash_popup();
        true
    }

    pub(crate) fn restore_stashed_prompt_if_empty(&mut self) -> bool {
        if !self.input.is_empty() {
            return false;
        }
        let Some((prev_input, prev_chunks)) = self.stashed_prompt.take() else {
            return false;
        };
        self.kill_buffer.break_chain();
        self.input = prev_input;
        self.pasted_chunks = prev_chunks;
        self.prune_unused_pasted_chunks();
        self.sync_next_paste_id();
        self.cursor_chars = self.input.chars().count();
        self.input_viewport.scroll = 0;
        self.input_viewport.follow_cursor = true;
        self.history_idx = None;
        self.refresh_slash_popup();
        true
    }

    pub(crate) fn next_mode_candidate(&self) -> Option<(String, String)> {
        if self.available_modes.len() < 2 {
            return None;
        }
        let cur_idx = self
            .available_modes
            .iter()
            .position(|m| m.id == self.current_mode);
        let next_idx = cur_idx.map_or(0, |i| (i + 1) % self.available_modes.len());
        self.available_modes
            .get(next_idx)
            .map(|m| (m.id.clone(), m.name.clone()))
    }

    pub(crate) fn history_up(&mut self) {
        self.kill_buffer.break_chain();
        if let Some(val) = step_history(&self.input_history, &mut self.history_idx, true) {
            self.input = val;
            self.prune_unused_pasted_chunks();
            self.cursor_chars = self.input.chars().count();
            self.input_viewport.follow_cursor = true;
        }
        self.refresh_slash_popup();
    }

    pub(crate) fn history_down(&mut self) {
        self.kill_buffer.break_chain();
        if let Some(val) = step_history(&self.input_history, &mut self.history_idx, false) {
            self.input = val;
            self.prune_unused_pasted_chunks();
            self.cursor_chars = self.input.chars().count();
            self.input_viewport.follow_cursor = true;
        }
        self.refresh_slash_popup();
    }

    pub(crate) fn open_command_minibuffer(&mut self) {
        self.slash_popup = None;
        self.file_popup = None;
        self.command_popup = None;
        self.index.status_flash = None;
        self.minibuffer = Some(MinibufferState::new(MinibufferKind::Command, String::new()));
    }

    pub(crate) fn open_pipe_prompt(&mut self) {
        self.command_popup = None;
        self.minibuffer = Some(MinibufferState::new(MinibufferKind::Pipe, String::new()));
    }

    pub(crate) fn open_transcript_search(&mut self) {
        self.command_popup = None;
        self.minibuffer = Some(MinibufferState::new(
            MinibufferKind::TranscriptSearch,
            self.transcript_search_query.clone(),
        ));
    }

    pub(crate) fn open_index_limit(&mut self) {
        self.command_popup = None;
        self.index.status_flash = None;
        self.minibuffer = Some(MinibufferState::new(
            MinibufferKind::IndexLimit,
            self.index.limit_query.clone(),
        ));
    }

    pub(crate) fn open_index_tag(&mut self) -> bool {
        let Some(draft) = self.index.selected_tags_draft() else {
            return false;
        };
        self.command_popup = None;
        self.index.status_flash = None;
        self.minibuffer = Some(MinibufferState::new(MinibufferKind::IndexTag, draft));
        true
    }

    pub(crate) fn close_minibuffer(&mut self) {
        self.minibuffer = None;
        self.command_popup = None;
        self.history_search = None;
    }

    pub(crate) fn open_history_search(&mut self, repo_prompts: Vec<String>) {
        self.slash_popup = None;
        self.file_popup = None;
        self.command_popup = None;
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for raw in self
            .input_history
            .iter()
            .rev()
            .map(String::as_str)
            .chain(repo_prompts.iter().map(String::as_str))
        {
            let trimmed = raw.trim();
            if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                continue;
            }
            entries.push(trimmed.to_string());
        }
        self.history_search = Some(HistorySearchState {
            entries,
            matches: Vec::new(),
            selected: 0,
        });
        self.minibuffer = Some(MinibufferState::new(
            MinibufferKind::HistorySearch,
            String::new(),
        ));
        self.update_history_search("");
    }

    pub(crate) fn update_history_search(&mut self, query: &str) {
        let Some(hs) = self.history_search.as_mut() else {
            return;
        };
        let terms: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty())
            .collect();
        hs.matches = hs
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if terms.is_empty() {
                    return true;
                }
                let lower = entry.to_lowercase();
                terms.iter().all(|t| lower.contains(t))
            })
            .map(|(i, _)| i)
            .collect();
        hs.selected = 0;
    }

    pub(crate) fn history_search_next(&mut self) {
        if let Some(hs) = self.history_search.as_mut()
            && !hs.matches.is_empty()
        {
            hs.selected = (hs.selected + 1) % hs.matches.len();
        }
    }

    pub(crate) fn history_search_prev(&mut self) {
        if let Some(hs) = self.history_search.as_mut()
            && !hs.matches.is_empty()
        {
            hs.selected = (hs.selected + hs.matches.len() - 1) % hs.matches.len();
        }
    }

    pub(crate) fn history_search_selected(&self) -> Option<&str> {
        let hs = self.history_search.as_ref()?;
        let &entry_idx = hs.matches.get(hs.selected)?;
        hs.entries.get(entry_idx).map(String::as_str)
    }

    pub(crate) fn record_command_history(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() {
            push_bounded_history(
                &mut self.command_history,
                trimmed.to_string(),
                MAX_COMMAND_HISTORY,
            );
        }
    }

    pub(crate) fn minibuffer_move_up(&mut self) -> bool {
        let Some(mb) = self.minibuffer.as_mut() else {
            return false;
        };
        let moved =
            move_wrapped_vertical(&mb.buf.text, &mut mb.buf.cursor_chars, &mut mb.viewport, -1);
        let is_cmd = mb.kind == MinibufferKind::Command;
        if moved && is_cmd {
            self.refresh_command_popup();
        }
        moved
    }

    pub(crate) fn minibuffer_move_down(&mut self) -> bool {
        let Some(mb) = self.minibuffer.as_mut() else {
            return false;
        };
        let moved =
            move_wrapped_vertical(&mb.buf.text, &mut mb.buf.cursor_chars, &mut mb.viewport, 1);
        let is_cmd = mb.kind == MinibufferKind::Command;
        if moved && is_cmd {
            self.refresh_command_popup();
        }
        moved
    }

    pub(crate) fn scroll_minibuffer_up(&mut self, lines: usize) {
        if let Some(mb) = self.minibuffer.as_mut() {
            mb.viewport.scroll = mb.viewport.scroll.saturating_sub(lines);
            mb.viewport.follow_cursor = false;
        }
    }

    pub(crate) fn scroll_minibuffer_down(&mut self, lines: usize) {
        if let Some(mb) = self.minibuffer.as_mut() {
            mb.viewport.scroll = mb
                .viewport
                .scroll
                .saturating_add(lines)
                .min(mb.viewport.max_scroll);
            mb.viewport.follow_cursor = false;
        }
    }

    pub(crate) fn minibuffer_history_up(&mut self) {
        self.step_minibuffer_history(true);
    }

    pub(crate) fn minibuffer_history_down(&mut self) {
        self.step_minibuffer_history(false);
    }

    fn step_minibuffer_history(&mut self, older: bool) {
        let Some(mb) = self.minibuffer.as_mut() else {
            return;
        };
        let history = match mb.kind {
            MinibufferKind::Command => &self.command_history,
            MinibufferKind::Pipe => &self.pipe_history,
            _ => return,
        };
        let is_cmd = mb.kind == MinibufferKind::Command;
        if let Some(val) = step_history(history, &mut mb.history_idx, older) {
            mb.buf.set_text(val);
            mb.viewport.follow_cursor = true;
            if is_cmd {
                self.refresh_command_popup();
            }
        }
    }

    pub(crate) fn refresh_command_popup(&mut self) {
        let Some(mb) = self
            .minibuffer
            .as_ref()
            .filter(|m| m.kind == MinibufferKind::Command)
        else {
            self.command_popup = None;
            return;
        };
        if !slash_complete::command_popup_active(&mb.buf.text, mb.buf.cursor_chars) {
            self.command_popup = None;
            return;
        }
        let query = slash_complete::extract_command_query(&mb.buf.text, mb.buf.cursor_chars);
        let mut matches = self.command_matcher.match_indices(&query);
        if matches.is_empty() && !query.is_empty() {
            matches = self.command_matcher.fuzzy_fallback(&query);
        }
        if matches.is_empty() {
            self.command_popup = None;
            return;
        }
        match self.command_popup.as_mut() {
            Some(state) => {
                state.query = query;
                let prev_name = state
                    .matches
                    .get(state.selected)
                    .and_then(|&idx| self.command_matcher.command(idx))
                    .map(|c| c.name.clone());
                state.matches = matches;
                state.selected = match &prev_name {
                    Some(name) => state
                        .matches
                        .iter()
                        .position(|&idx| {
                            self.command_matcher
                                .command(idx)
                                .is_some_and(|c| &c.name == name)
                        })
                        .unwrap_or(0),
                    None => 0,
                };
            }
            None => {
                self.command_popup = Some(SlashCompleteState {
                    query,
                    selected: 0,
                    matches,
                });
            }
        }
    }

    pub(crate) fn open_command_popup_all(&mut self) {
        let matches = self.command_matcher.match_indices("");
        if matches.is_empty() {
            self.command_popup = None;
            return;
        }
        self.command_popup = Some(SlashCompleteState {
            query: String::new(),
            selected: 0,
            matches,
        });
    }

    pub(crate) fn command_popup_next(&mut self) {
        if let Some(state) = &mut self.command_popup
            && !state.matches.is_empty()
        {
            state.selected = (state.selected + 1) % state.matches.len();
        }
    }

    pub(crate) fn command_popup_prev(&mut self) {
        if let Some(state) = &mut self.command_popup
            && !state.matches.is_empty()
        {
            state.selected = if state.selected == 0 {
                state.matches.len() - 1
            } else {
                state.selected - 1
            };
        }
    }

    pub(crate) fn command_popup_selected(&self) -> Option<&slash_complete::SlashCommand> {
        let state = self.command_popup.as_ref()?;
        state
            .matches
            .get(state.selected)
            .and_then(|&idx| self.command_matcher.command(idx))
    }

    pub(crate) fn command_popup_substitute(&mut self) {
        if let Some(cmd) = self.command_popup_selected().cloned()
            && let Some(mb) = self
                .minibuffer
                .as_mut()
                .filter(|m| m.kind == MinibufferKind::Command)
        {
            let first_end_char = mb
                .buf
                .text
                .chars()
                .position(char::is_whitespace)
                .unwrap_or_else(|| mb.buf.text.chars().count());
            let end_byte = char_to_byte(&mb.buf.text, first_end_char);
            mb.buf.text.replace_range(0..end_byte, &cmd.name);
            mb.buf.cursor_chars = cmd.name.chars().count();
            mb.viewport.follow_cursor = true;
        }
        self.command_popup = None;
    }

    pub(crate) fn recompute_transcript_search_matches(&mut self) {
        self.transcript_search_matches.clear();
        let needle = self.transcript_search_query.trim().to_lowercase();
        if needle.is_empty() {
            return;
        }
        for (idx, item) in self.items.iter().enumerate() {
            if !item.is_selectable(self.show_thoughts)
                || is_folded_tool_member(&self.items, idx, self.collapse_tools)
            {
                continue;
            }
            if let Some(text) = item.copyable_text()
                && text.to_lowercase().contains(&needle)
            {
                self.transcript_search_matches.push(idx);
            }
        }
    }

    pub(crate) fn update_transcript_search(&mut self, query: String) {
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
            .or_else(|| self.transcript_search_matches.last().copied())
            .unwrap_or(0);
        self.selected_message_key = self.selection_key_at(target);
        self.selection_pinned = true;
    }

    pub(crate) fn jump_transcript_search(&mut self, forward: bool) -> bool {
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
            .or_else(|| self.transcript_search_matches.first().copied())
            .unwrap_or(0)
        } else {
            cur.and_then(|c| {
                self.transcript_search_matches
                    .iter()
                    .rev()
                    .copied()
                    .find(|&idx| idx < c)
            })
            .or_else(|| self.transcript_search_matches.last().copied())
            .unwrap_or(0)
        };
        self.selected_message_key = self.selection_key_at(target);
        self.selection_pinned = true;
        true
    }

    pub(crate) fn active_help_context(&self) -> crate::keybindings::BindContext {
        use crate::keybindings::BindContext;
        match self.view {
            AppView::Index => match self.index.mode {
                crate::tui::index::IndexMode::Sessions => BindContext::Index,
                crate::tui::index::IndexMode::Memories => BindContext::Memories,
            },
            AppView::Chat => match self.chat_focus {
                ChatFocus::Input => BindContext::Chat,
                ChatFocus::Transcript => BindContext::Transcript,
            },
        }
    }

    pub(crate) fn build_help_sections(
        &self,
    ) -> (crate::keybindings::BindContext, Vec<HelpSection>) {
        use crate::keybindings::BindContext;
        let active_ctx = self.active_help_context();
        let mut sections: Vec<HelpSection> = Vec::new();

        let ctx_rows: Vec<(String, String)> = self
            .keymap
            .entries_for(active_ctx)
            .iter()
            .map(|b| (format!("`{}`", b.chord), b.description.clone()))
            .collect();
        if !ctx_rows.is_empty() {
            sections.push(HelpSection {
                title: format!("Keybindings ({}):", active_ctx.as_str()),
                rows: ctx_rows,
            });
        }

        let global_rows: Vec<(String, String)> = self
            .keymap
            .entries_for(BindContext::Global)
            .iter()
            .map(|b| (format!("`{}`", b.chord), b.description.clone()))
            .collect();
        if !global_rows.is_empty() {
            sections.push(HelpSection {
                title: "Global Keybindings:".to_string(),
                rows: global_rows,
            });
        }

        let cmd_rows: Vec<(String, String)> = self
            .commands
            .iter()
            .map(|c| (format!(":{}", c.name), c.description.clone()))
            .collect();
        if !cmd_rows.is_empty() {
            sections.push(HelpSection {
                title: "Commands (:):".to_string(),
                rows: cmd_rows,
            });
        }

        if !self.available_commands.is_empty() {
            let agent_cmds: Vec<(String, String)> = self
                .available_commands
                .iter()
                .map(|cmd| {
                    let hint = cmd
                        .input
                        .as_ref()
                        .map(|i| sanitize_single_line(&i.hint))
                        .map(|h| h.trim().to_string())
                        .filter(|h| !h.is_empty())
                        .map(|h| format!(" [{h}]"))
                        .unwrap_or_default();
                    let clean_name = sanitize_single_line(&cmd.name);
                    let bare = clean_name.trim().trim_start_matches('/');
                    (
                        format!("/{bare}{hint}"),
                        sanitize_single_line(&cmd.description),
                    )
                })
                .collect();
            sections.push(HelpSection {
                title: "Agent Slash Commands (forwarded to ACP agent):".to_string(),
                rows: agent_cmds,
            });
        }

        (active_ctx, sections)
    }

    pub(crate) fn count_help_search_matches(&self, needle_folded: &[char]) -> usize {
        if needle_folded.is_empty() {
            return 0;
        }
        let (_, sections) = self.build_help_sections();
        let mut count = 0usize;
        for section in &sections {
            if crate::tui::ui::contains_case_insensitive(&section.title, needle_folded) {
                count += 1;
            }
            for (key, desc) in &section.rows {
                if crate::tui::ui::contains_case_insensitive(key, needle_folded)
                    || crate::tui::ui::contains_case_insensitive(desc, needle_folded)
                {
                    count += 1;
                }
            }
        }
        count
    }

    pub(crate) fn refresh_help_search_matches(&mut self, reset_cursor: bool) {
        let needle_folded = crate::tui::ui::fold_search_needle(self.help_search.query());
        if needle_folded.is_empty() {
            self.help_search.total_matches = 0;
            self.help_search.current_match = 0;
            self.help_search.scroll_to_match = false;
            return;
        }
        let total = self.count_help_search_matches(&needle_folded);
        self.help_search.total_matches = total;
        if total == 0 {
            self.help_search.current_match = 0;
            self.help_search.scroll_to_match = false;
        } else if reset_cursor {
            self.help_search.current_match = 0;
            self.help_search.scroll_to_match = true;
        } else {
            self.help_search.current_match = self.help_search.current_match.min(total - 1);
        }
    }

    pub(crate) fn step_help_search_match(&mut self, forward: bool) {
        let needle_folded = crate::tui::ui::fold_search_needle(self.help_search.query());
        let total = self.count_help_search_matches(&needle_folded);
        self.help_search.total_matches = total;
        if total == 0 {
            self.help_search.current_match = 0;
            self.help_search.scroll_to_match = false;
            return;
        }
        let cur = self.help_search.current_match.min(total - 1);
        self.help_search.current_match = if forward {
            (cur + 1) % total
        } else if cur == 0 {
            total - 1
        } else {
            cur - 1
        };
        self.help_search.scroll_to_match = true;
    }

    pub(crate) fn record_pipe_history(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() {
            push_bounded_history(
                &mut self.pipe_history,
                trimmed.to_string(),
                MAX_PIPE_HISTORY,
            );
        }
    }

    pub(crate) fn scroll_up(&mut self, lines: usize) {
        // Manual scrolling releases the selection pin so a tall selected
        // message can be scrolled through line by line.
        self.selection_pinned = false;
        if self.max_scroll == 0 {
            return;
        }
        self.auto_scroll = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    pub(crate) fn scroll_down(&mut self, lines: usize) {
        self.selection_pinned = false;
        self.scroll_offset = self
            .scroll_offset
            .saturating_add(lines)
            .min(self.max_scroll);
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
    pub(crate) fn prepend_window_items(&mut self, older: Vec<ChatItem>) -> usize {
        let n = older.len();
        if n == 0 {
            return 0;
        }
        self.items.splice(0..0, older);
        if let Some(k) = self.selected_message_key
            && k < 0
        {
            self.selected_message_key = Some(k.saturating_sub(n as i64));
        }
        self.transcript_search_matches.clear();
        self.flushed_item_count = self
            .flushed_item_count
            .saturating_add(n)
            .min(self.items.len());
        n
    }

    /// Minimum seq among persisted items currently in memory, or `None` when
    /// no persisted item is resident (full transcript or empty window).
    #[cfg(test)]
    pub(crate) fn min_resident_seq(&self) -> Option<i64> {
        self.items.iter().filter_map(ChatItem::event_seq).min()
    }

    /// Cap the number of ephemeral (non-persisted) items kept in memory.
    ///
    /// `SystemNotice` items are never written to the session store, so
    /// unbounded accumulation would grow memory without limit. When the count
    /// exceeds `MAX_EPHEMERAL_ITEMS`, the oldest ephemeral items are dropped
    /// from the front (they are informational only). Persisted items and the
    /// streaming tail are never touched. Returns the number of items removed;
    /// the caller must invalidate the render cache when > 0.
    pub(crate) fn cap_ephemeral_items(&mut self) -> usize {
        const MAX_EPHEMERAL_ITEMS: usize = 50;
        let ephemeral_count = self
            .items
            .iter()
            .filter(|i| matches!(i, ChatItem::SystemNotice(_)))
            .count();
        if ephemeral_count <= MAX_EPHEMERAL_ITEMS {
            return 0;
        }
        let mut to_remove = ephemeral_count - MAX_EPHEMERAL_ITEMS;
        let flushed = self.flushed_item_count;
        let selected_idx = self
            .selected_message_key
            .and_then(|k| if k < 0 { Some((-k - 1) as usize) } else { None });
        let mut removed = 0usize;
        let mut removed_before = 0usize;
        let mut removed_before_flushed = 0usize;
        let mut selected_dropped = false;
        let mut idx = 0usize;
        self.items.retain(|item| {
            let cur_idx = idx;
            idx += 1;
            if to_remove > 0 && matches!(item, ChatItem::SystemNotice(_)) {
                to_remove -= 1;
                removed += 1;
                if cur_idx < flushed {
                    removed_before_flushed += 1;
                }
                if let Some(sel) = selected_idx {
                    if cur_idx < sel {
                        removed_before += 1;
                    } else if cur_idx == sel {
                        selected_dropped = true;
                    }
                }
                return false;
            }
            true
        });
        self.flushed_item_count = self
            .flushed_item_count
            .saturating_sub(removed_before_flushed)
            .min(self.items.len());
        if selected_dropped {
            self.selected_message_key = None;
            if self.chat_focus == ChatFocus::Transcript {
                self.sync_selection_after_visibility_change();
            }
        } else if let Some(sel) = selected_idx
            && removed_before > 0
        {
            self.selected_message_key = Some(-((sel - removed_before) as i64 + 1));
        }
        removed
    }

    /// Evict oldest flushed persisted items when the in-memory transcript
    /// exceeds [`MAX_RESIDENT_ITEMS`] (doubled while the user is scrolled up).
    /// Returns the number of dropped items; the caller must invalidate the
    /// render cache when > 0.
    pub(crate) fn evict_oldest_persisted_items(&mut self) -> usize {
        if self.devacp_session_id.is_none() {
            return 0;
        }
        let limit = if self.auto_scroll {
            MAX_RESIDENT_ITEMS
        } else {
            MAX_RESIDENT_ITEMS * 2
        };
        if self.items.len() <= limit {
            return 0;
        }
        let drop_count = (self.items.len() - limit).min(self.flushed_item_count);
        if drop_count == 0 {
            return 0;
        }
        let Some(new_start_seq) = self
            .items
            .get(drop_count..)
            .and_then(|rest| rest.iter().filter_map(ChatItem::event_seq).min())
        else {
            return 0;
        };
        self.items.drain(..drop_count);
        self.flushed_item_count = self.flushed_item_count.saturating_sub(drop_count);
        self.window_start_seq = Some(new_start_seq);
        let mut selection_dropped = false;
        match self.selected_message_key {
            Some(k) if k < 0 => {
                let sel = (-k - 1) as usize;
                if sel < drop_count {
                    self.selected_message_key = None;
                    selection_dropped = true;
                } else {
                    self.selected_message_key = Some(-((sel - drop_count) as i64 + 1));
                }
            }
            Some(k) if k > 0 && k < new_start_seq => {
                self.selected_message_key = None;
                selection_dropped = true;
            }
            _ => {}
        }
        if selection_dropped && self.chat_focus == ChatFocus::Transcript {
            self.sync_selection_after_visibility_change();
        }
        self.transcript_search_matches.clear();
        drop_count
    }

    /// Stable selection key for the item at `idx`: persisted messages use their
    /// event seq; unflushed items use a negative synthetic key `-(idx+1)` that
    /// cannot collide with real (positive) seqs.
    pub(crate) fn selection_key_at(&self, idx: usize) -> Option<i64> {
        self.items.get(idx).map(|item| match item.event_seq() {
            Some(seq) => seq,
            None => -(idx as i64 + 1),
        })
    }

    /// Resolve a selection key back to the current item index, or `None` if the
    /// selected message is no longer in memory.
    pub(crate) fn selected_message_index(&self) -> Option<usize> {
        let key = self.selected_message_key?;
        if key < 0 {
            let idx = (-key - 1) as usize;
            return (idx < self.items.len()).then_some(idx);
        }
        self.items
            .iter()
            .position(|item| item.event_seq() == Some(key))
    }

    pub(crate) fn selectable_message_indices(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                (item.is_selectable(self.show_thoughts)
                    && !is_folded_tool_member(&self.items, idx, self.collapse_tools))
                .then_some(idx)
            })
            .collect()
    }

    /// Selectable keys in transcript order (same ordering as indices).
    pub(crate) fn selectable_message_keys(&self) -> Vec<i64> {
        self.selectable_message_indices()
            .iter()
            .filter_map(|&idx| self.selection_key_at(idx))
            .collect()
    }

    pub(crate) fn sync_selection_after_visibility_change(&mut self) {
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
            let next = keys
                .iter()
                .copied()
                .find(|&k| k > cur)
                .or_else(|| keys.last().copied());
            self.selected_message_key = next;
        } else {
            self.selected_message_key = keys.last().copied();
        }
        // The selection moved to a different message; re-pin the viewport.
        self.selection_pinned = true;
    }

    pub(crate) fn enter_transcript_focus(&mut self) -> bool {
        let keys = self.selectable_message_keys();
        if keys.is_empty() {
            return false;
        }
        let preserved = self.selected_message_key.filter(|k| keys.contains(k));
        self.selected_message_key = preserved.or_else(|| keys.last().copied());
        self.chat_focus = ChatFocus::Transcript;
        // Entering transcript focus always snaps the viewport to the selection.
        self.selection_pinned = true;
        true
    }

    pub(crate) fn exit_transcript_focus(&mut self) {
        self.chat_focus = ChatFocus::Input;
        self.auto_scroll = true;
        self.has_unseen_output = false;
        self.close_minibuffer();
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
        let next_pos = (cur_pos as isize + delta).clamp(0, (keys.len() - 1) as isize) as usize;
        if let Some(&key) = keys.get(next_pos) {
            self.selected_message_key = Some(key);
        }
        // Moving the selection re-pins the viewport to the selected message.
        self.selection_pinned = true;
    }

    pub(crate) fn select_prev_message(&mut self) {
        self.shift_selected_message(-1);
    }

    pub(crate) fn select_next_message(&mut self) {
        self.shift_selected_message(1);
    }

    pub(crate) fn select_first_message(&mut self) {
        self.selected_message_key = self.selectable_message_keys().first().copied();
        self.selection_pinned = true;
    }

    pub(crate) fn select_last_message(&mut self) {
        self.selected_message_key = self.selectable_message_keys().last().copied();
        self.selection_pinned = true;
    }

    pub(crate) fn active_replay_turns(&self) -> Vec<ReplayTurn> {
        self.items
            .iter()
            .filter_map(|item| match item {
                ChatItem::UserMessage {
                    excluded: false,
                    text,
                    ..
                } => Some(ReplayTurn {
                    role: ReplayRole::User,
                    text: text.clone(),
                }),
                ChatItem::AssistantMessage {
                    excluded: false,
                    text,
                    ..
                } => Some(ReplayTurn {
                    role: ReplayRole::Assistant,
                    text: text.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn open_mode_picker(&mut self) {
        let selected = self
            .available_modes
            .iter()
            .position(|m| m.id == self.current_mode)
            .unwrap_or(0);
        let mut filter = PickerFilter::new(self.available_modes.len());
        filter.selected = selected.min(self.available_modes.len().saturating_sub(1));
        self.modal = Some(ActiveModal::ModePicker { filter });
    }

    pub(crate) fn open_model_picker(&mut self) {
        let selected = self
            .available_models
            .iter()
            .position(|m| m.model_id == self.current_model)
            .unwrap_or(0);
        let mut filter = PickerFilter::new(self.available_models.len());
        filter.selected = selected.min(self.available_models.len().saturating_sub(1));
        self.modal = Some(ActiveModal::ModelPicker { filter });
    }

    pub(crate) fn open_config_picker(&mut self) {
        self.modal = Some(ActiveModal::ConfigPicker(ConfigPickerState::default()));
    }

    pub(crate) fn open_agent_picker(&mut self) {
        self.agent_probe_requested = true;
        let selected = self
            .available_agents
            .iter()
            .position(|a| !self.agent_label.is_empty() && a.name == self.agent_label)
            .unwrap_or(0);
        let mut filter = PickerFilter::new(self.available_agents.len());
        filter.selected = selected.min(self.available_agents.len().saturating_sub(1));
        self.modal = Some(ActiveModal::AgentPicker { filter });
    }

    pub(crate) fn open_sandbox_picker(&mut self) {
        let selected = self
            .available_sandboxes
            .iter()
            .position(|s| s.name.as_deref() == self.sandbox_name.as_deref())
            .unwrap_or(0);
        let mut filter = PickerFilter::new(self.available_sandboxes.len());
        filter.selected = selected.min(self.available_sandboxes.len().saturating_sub(1));
        self.modal = Some(ActiveModal::SandboxPicker { filter });
    }

    /// Open the read-only reference-repositories popup. The caller snapshots
    /// the registry into `ref_options` first (see `RuntimeManager::sync_refs_snapshot`).
    pub(crate) fn open_refs_picker(&mut self) {
        self.modal = Some(ActiveModal::RefsPicker {
            filter: PickerFilter::new(self.ref_options.len()),
        });
    }

    /// Open the ACP authentication modal with an informational empty-state message.
    pub(crate) fn open_empty_auth_dialog(&mut self, message: impl Into<String>) {
        self.modal = Some(ActiveModal::AuthDialog {
            methods: Vec::new(),
            selected: 0,
            has_terminal_login: false,
            in_progress: None,
            auth_url: None,
            output_lines: Vec::new(),
            error: None,
            empty_message: Some(sanitize_single_line(&message.into())),
            scroll: 0,
        });
    }

    /// Open the ACP authentication modal with the agent's advertised methods.
    pub(crate) fn open_auth_dialog(
        &mut self,
        methods: &[AuthMethod],
        has_terminal_login: bool,
        initial_error: Option<String>,
    ) {
        let clean = methods
            .iter()
            .map(|m| AuthMethod {
                id: sanitize_single_line(&m.id),
                name: sanitize_single_line(&m.name),
                description: m.description.as_deref().map(sanitize_single_line),
                kind: match &m.kind {
                    AuthMethodKind::Agent => AuthMethodKind::Agent,
                    AuthMethodKind::Terminal => AuthMethodKind::Terminal,
                    AuthMethodKind::Unknown(raw) => {
                        AuthMethodKind::Unknown(sanitize_single_line(raw))
                    }
                },
            })
            .collect();
        self.modal = Some(ActiveModal::AuthDialog {
            methods: clean,
            selected: 0,
            has_terminal_login,
            in_progress: None,
            auth_url: None,
            output_lines: Vec::new(),
            error: initial_error.map(|e| sanitize_single_line(&e)),
            empty_message: None,
            scroll: 0,
        });
    }

    /// Append a sanitized stderr line to an open `AuthDialog` and extract any URL.
    pub(crate) fn push_auth_stderr_line(&mut self, clean_line: &str) -> bool {
        let Some(ActiveModal::AuthDialog {
            auth_url,
            output_lines,
            ..
        }) = &mut self.modal
        else {
            return false;
        };
        if let Some(url) = crate::util::extract_http_url(clean_line) {
            *auth_url = Some(url);
        }
        if !clean_line.is_empty() {
            if output_lines.len() >= 64 {
                output_lines.drain(..output_lines.len() - 63);
            }
            output_lines.push(clean_line.to_string());
        }
        true
    }

    fn find_turn_message_by_id(&self, message_id: &str, is_thought: bool) -> Option<usize> {
        for (idx, item) in self.items.iter().enumerate().rev() {
            match item {
                ChatItem::UserMessage { .. } => break,
                ChatItem::AssistantMessage {
                    message_id: Some(id),
                    ..
                } if !is_thought && id == message_id => return Some(idx),
                ChatItem::ThoughtBlock {
                    message_id: Some(id),
                    ..
                } if is_thought && id == message_id => return Some(idx),
                _ => {}
            }
        }
        None
    }

    fn append_assistant_chunk(&mut self, message_id: Option<String>, text: &str) {
        self.thought_sanitizer.reset();
        let clean = self.msg_sanitizer.push(text);
        if clean.is_empty() {
            return;
        }
        if !self.auto_scroll {
            self.has_unseen_output = true;
        }
        let target_idx = message_id
            .as_deref()
            .and_then(|mid| self.find_turn_message_by_id(mid, false))
            .or_else(|| {
                matches!(self.items.last(), Some(ChatItem::AssistantMessage { .. }))
                    .then(|| self.items.len().saturating_sub(1))
            });
        if let Some(idx) = target_idx
            && let Some(ChatItem::AssistantMessage {
                text: buf,
                message_id: slot,
                ..
            }) = self.items.get_mut(idx)
        {
            if slot.is_none() && message_id.is_some() {
                *slot = message_id;
            }
            if append_bounded_stream(buf, &clean) {
                self.transcript_cache.invalidate_item(idx);
            }
        } else {
            self.items.push(ChatItem::AssistantMessage {
                seq: None,
                excluded: false,
                message_id,
                text: clamp_stream_text(clean),
            });
        }
    }

    fn upsert_assistant_message(&mut self, message_id: String, text: &str) {
        self.thought_sanitizer.reset();
        self.msg_sanitizer.reset();
        let clean = clamp_stream_text(sanitize_terminal_text(text));
        if clean.is_empty() {
            return;
        }
        if !self.auto_scroll {
            self.has_unseen_output = true;
        }
        let mid = (!message_id.is_empty()).then_some(message_id);
        if let Some(ref key) = mid
            && let Some(idx) = self.find_turn_message_by_id(key, false)
            && let Some(ChatItem::AssistantMessage { text: buf, .. }) = self.items.get_mut(idx)
        {
            *buf = clean;
            self.transcript_cache.invalidate_item(idx);
            return;
        }
        self.items.push(ChatItem::AssistantMessage {
            seq: None,
            excluded: false,
            message_id: mid,
            text: clean,
        });
    }

    fn append_thought_chunk(&mut self, message_id: Option<String>, text: &str) {
        self.msg_sanitizer.reset();
        let clean = self.thought_sanitizer.push(text);
        if clean.is_empty() {
            return;
        }
        if !self.auto_scroll && self.show_thoughts {
            self.has_unseen_output = true;
        }
        let target_idx = message_id
            .as_deref()
            .and_then(|mid| self.find_turn_message_by_id(mid, true))
            .or_else(|| {
                matches!(self.items.last(), Some(ChatItem::ThoughtBlock { .. }))
                    .then(|| self.items.len().saturating_sub(1))
            });
        if let Some(idx) = target_idx
            && let Some(ChatItem::ThoughtBlock {
                text: buf,
                message_id: slot,
                ..
            }) = self.items.get_mut(idx)
        {
            if slot.is_none() && message_id.is_some() {
                *slot = message_id;
            }
            if append_bounded_stream(buf, &clean) {
                self.transcript_cache.invalidate_item(idx);
            }
        } else {
            self.items.push(ChatItem::ThoughtBlock {
                seq: None,
                message_id,
                text: clamp_stream_text(clean),
            });
        }
    }

    fn upsert_thought_message(&mut self, message_id: String, text: &str) {
        self.msg_sanitizer.reset();
        self.thought_sanitizer.reset();
        let clean = clamp_stream_text(sanitize_terminal_text(text));
        if clean.is_empty() {
            return;
        }
        if !self.auto_scroll && self.show_thoughts {
            self.has_unseen_output = true;
        }
        let mid = (!message_id.is_empty()).then_some(message_id);
        if let Some(ref key) = mid
            && let Some(idx) = self.find_turn_message_by_id(key, true)
            && let Some(ChatItem::ThoughtBlock { text: buf, .. }) = self.items.get_mut(idx)
        {
            *buf = clean;
            self.transcript_cache.invalidate_item(idx);
            return;
        }
        self.items.push(ChatItem::ThoughtBlock {
            seq: None,
            message_id: mid,
            text: clean,
        });
    }

    pub(crate) fn apply_session_update(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(text) => {
                self.append_assistant_chunk(None, &text);
            }
            SessionUpdate::AgentMessageChunkWithId { message_id, text } => {
                self.append_assistant_chunk(Some(message_id), &text);
            }
            SessionUpdate::AgentMessageUpsert { message_id, text } => {
                self.upsert_assistant_message(message_id, &text);
            }
            SessionUpdate::AgentThoughtChunk(text) => {
                self.append_thought_chunk(None, &text);
            }
            SessionUpdate::AgentThoughtChunkWithId { message_id, text } => {
                self.append_thought_chunk(Some(message_id), &text);
            }
            SessionUpdate::AgentThoughtUpsert { message_id, text } => {
                self.upsert_thought_message(message_id, &text);
            }
            SessionUpdate::UserMessageChunk => {}
            SessionUpdate::UserMessageUpsert { message_id, text } => {
                tracing::debug!(
                    "ACP v2 user_message upsert (messageId={message_id}, len={})",
                    text.len()
                );
            }
            SessionUpdate::SessionNotice {
                title,
                severity,
                description,
            } => {
                let clean_title = sanitize_single_line(&title);
                let clean_desc = description
                    .as_deref()
                    .map(sanitize_single_line)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let prefix = match severity {
                    crate::acp::types::NoticeSeverity::Warning => "[warning] ",
                    crate::acp::types::NoticeSeverity::Error => "[error] ",
                    crate::acp::types::NoticeSeverity::Info
                    | crate::acp::types::NoticeSeverity::Other => "",
                };
                let body = match (clean_title.trim(), clean_desc.as_deref()) {
                    ("", Some(d)) => d.to_string(),
                    (t, Some(d)) => format!("{t}: {d}"),
                    (t, None) => t.to_string(),
                };
                if !body.is_empty() {
                    if is_quota_related_notice(&body) {
                        self.quota_notice = Some(QuotaNotice {
                            severity,
                            summary: body.clone(),
                        });
                    }
                    self.items
                        .push(ChatItem::SystemNotice(format!("{prefix}{body}")));
                }
            }
            SessionUpdate::Compaction {
                status,
                summary,
                error,
            } => {
                let notice = if let Some(err) = error
                    .as_deref()
                    .map(sanitize_single_line)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    Some(format!("Context compaction failed: {err}"))
                } else if let Some(sum) = summary
                    .as_deref()
                    .map(sanitize_single_line)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    Some(format!("Context compacted: {sum}"))
                } else {
                    match status.as_deref().map(str::trim) {
                        Some("in_progress") => Some("Compacting context...".to_string()),
                        Some("completed") => Some("Context compacted.".to_string()),
                        Some("cancelled") => Some("Context compaction cancelled.".to_string()),
                        _ => None,
                    }
                };
                if let Some(msg) = notice {
                    self.items.push(ChatItem::SystemNotice(msg));
                }
            }
            SessionUpdate::ReplayComplete => {
                tracing::debug!("ACP replay_complete received");
            }
            SessionUpdate::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                raw_output,
                text_content,
                locations,
                diffs,
                mime_types,
            } => {
                self.apply_acp_tool_event(AcpToolUpdatePayload {
                    id: tool_call_id,
                    title: Some(title),
                    kind,
                    status: Some(status.unwrap_or_else(|| "pending".to_string())),
                    raw_input,
                    raw_output,
                    text_content,
                    locations,
                    diffs,
                    mime_types,
                });
            }
            SessionUpdate::ToolCallUpdate {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                raw_output,
                text_content,
                locations,
                diffs,
                mime_types,
            } => {
                self.apply_acp_tool_event(AcpToolUpdatePayload {
                    id: tool_call_id,
                    title,
                    kind,
                    status,
                    raw_input,
                    raw_output,
                    text_content,
                    locations,
                    diffs,
                    mime_types,
                });
            }
            SessionUpdate::PlanUpdate(pu) => {
                if let Some(id) = apply_plan_update(&mut self.plans, pu) {
                    self.last_updated_plan_id = Some(id);
                }
            }
            SessionUpdate::PlanRemoved { plan_id } => {
                apply_plan_removed(&mut self.plans, &plan_id);
            }
            SessionUpdate::UsageUpdate {
                used,
                size,
                cost,
                rate_limits,
            } => {
                if used.is_some() || size.is_some() || cost.is_some() {
                    self.turn_received_usage_update = true;
                }
                if let Some(u) = used {
                    self.usage_used = u;
                }
                if let Some(s) = size
                    && s > 0
                {
                    self.usage_size = s;
                }
                if let Some(c) = cost
                    && c.amount.is_finite()
                    && c.amount >= 0.0
                {
                    self.usage_cost = Some(UsageCost {
                        amount: c.amount,
                        currency: sanitize_single_line(&c.currency),
                    });
                }
                if !rate_limits.is_empty() {
                    self.apply_rate_limits(rate_limits);
                }
            }
            SessionUpdate::AvailableCommandsUpdate(cmds) => {
                self.available_commands = sanitize_available_commands(cmds);
                self.rebuild_slash_matcher();
            }
            SessionUpdate::SessionInfoUpdate { title, updated_at } => {
                if let Some(ts) = updated_at
                    .as_deref()
                    .map(sanitize_single_line)
                    .filter(|s| !s.is_empty())
                {
                    tracing::debug!("ACP session_info_update updatedAt: {ts}");
                }
                match title {
                    Some(None) => {
                        self.session_title = None;
                    }
                    Some(Some(t)) => {
                        let clean = sanitize_single_line(&t);
                        self.session_title = (!clean.is_empty()).then_some(clean);
                    }
                    None => {}
                }
            }
            SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                let clean = sanitize_single_line(&current_mode_id);
                if !clean.is_empty() {
                    self.current_mode = clean;
                }
            }
            SessionUpdate::ConfigOptionUpdate(opts) => {
                self.apply_config_options(opts);
            }
            SessionUpdate::Unknown => {}
        }
    }

    pub(crate) fn apply_turn_finished(&mut self, result: Result<TurnOutcome, String>) {
        self.stop_turn();
        self.reset_stream_sanitizers();
        self.repo.refresh_git_meta();
        match result {
            Ok(res) => {
                self.quota_exceeded = None;
                if !self.turn_received_usage_update
                    && let Some(used) = res
                        .usage
                        .as_ref()
                        .and_then(PromptUsage::fallback_used_tokens)
                {
                    self.usage_used = used;
                }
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

    pub(crate) fn open_selected_item_viewer(&mut self) -> bool {
        let Some(idx) = self.selected_message_index() else {
            return false;
        };
        let Some(item) = self.items.get(idx) else {
            return false;
        };
        match item {
            ChatItem::ToolCallBlock {
                title,
                kind,
                status,
                input_preview,
                output_preview,
                display,
                ..
            } => {
                let parsed_input = input_preview
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                let input_obj = parsed_input.as_ref().and_then(Value::as_object);
                let search_display = display
                    .is_none()
                    .then(|| parse_search_call_display_from_obj(kind.as_deref(), input_obj))
                    .flatten();
                let short_title = search_display
                    .as_ref()
                    .map(|s| s.subject.clone())
                    .or_else(|| display.as_ref().map(|d| d.tool.clone()))
                    .unwrap_or_else(|| display_tool_title(title).to_string());
                let mut subtitle = format!("status: {status}");
                if search_display.is_none() {
                    if let Some(k) = kind.as_deref().filter(|k| *k != "other") {
                        subtitle.push_str(&format!(" | kind: {k}"));
                    }
                    let summary = display
                        .as_ref()
                        .and_then(|d| d.summary.clone())
                        .or_else(|| input_obj.and_then(format_generic_json_summary));
                    if let Some(summary) = summary {
                        subtitle.push_str(&format!(" | {summary}"));
                    }
                }
                let mut body = String::new();
                if let Some(search) = &search_display {
                    body.push_str("[input]");
                    for (label, value) in &search.fields {
                        body.push_str(&format!("\n{label}: {value}"));
                    }
                    if search.has_extra_fields
                        && let Some(inp) = input_preview
                    {
                        let pretty = parsed_input
                            .as_ref()
                            .and_then(|v| serde_json::to_string_pretty(v).ok())
                            .unwrap_or_else(|| inp.clone());
                        body.push_str("\n\n[raw input]\n");
                        body.push_str(&pretty);
                    }
                } else if let Some(inp) = input_preview {
                    let pretty = parsed_input
                        .as_ref()
                        .and_then(|v| serde_json::to_string_pretty(v).ok())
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
            ChatItem::SystemNotice(text) => {
                self.modal = Some(ActiveModal::DetailViewer {
                    title: "System Notice".to_string(),
                    subtitle: String::new(),
                    body: text.clone(),
                    scroll: 0,
                });
                true
            }
            _ => false,
        }
    }

    pub(crate) fn clear_plans(&mut self) {
        self.plans.clear();
        self.last_updated_plan_id = None;
        if matches!(self.modal, Some(ActiveModal::PlanViewer { .. })) {
            self.modal = None;
        }
    }

    pub(crate) fn active_plan_count(&self) -> usize {
        self.plans.iter().filter(|p| !p.completed).count()
    }

    pub(crate) fn featured_active_plan(&self) -> Option<&PlanState> {
        if let Some(id) = self.last_updated_plan_id.as_deref()
            && let Some(p) = self.plans.iter().find(|p| p.plan_id == id && !p.completed)
        {
            return Some(p);
        }
        self.plans.iter().rev().find(|p| !p.completed)
    }

    pub(crate) fn status_bar_plan_summary(&self) -> Option<String> {
        let featured = self.featured_active_plan()?;
        let base = match featured.progress_counts() {
            Some((done, total)) => format!("plan:{done}/{total}"),
            None => "plan:active".to_string(),
        };
        let extra = self.active_plan_count().saturating_sub(1);
        if extra > 0 {
            Some(format!("{base}(+{extra})"))
        } else {
            Some(base)
        }
    }

    pub(crate) fn open_plan_viewer(&mut self) {
        let selected_plan = self
            .featured_active_plan()
            .and_then(|feat| self.plans.iter().position(|p| p.plan_id == feat.plan_id))
            .unwrap_or_else(|| self.plans.len().saturating_sub(1));
        self.modal = Some(ActiveModal::PlanViewer {
            selected_plan,
            scroll: 0,
        });
    }
}

fn sanitize_available_commands(cmds: Vec<AvailableCommand>) -> Vec<AvailableCommand> {
    cmds.into_iter()
        .map(|c| AvailableCommand {
            name: sanitize_single_line(&c.name),
            description: sanitize_single_line(&c.description),
            input: c.input.map(|inp| AvailableCommandInput {
                hint: sanitize_single_line(&inp.hint),
            }),
        })
        .collect()
}

struct AcpToolUpdatePayload {
    id: String,
    title: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    raw_input: Option<Value>,
    raw_output: Option<Value>,
    text_content: Option<String>,
    locations: Vec<ToolCallLocation>,
    diffs: Vec<AcpDiffContent>,
    mime_types: Vec<String>,
}

impl AppState {
    fn apply_acp_tool_event(&mut self, payload: AcpToolUpdatePayload) {
        let clean_title = payload.title.as_deref().map(sanitize_single_line);
        let args_hash = payload.raw_input.as_ref().map(fingerprint_json_args);
        let input_preview = payload
            .raw_input
            .as_ref()
            .map(|v| compact_json_preview_bounded(v, 1024, false));
        let output_preview = payload
            .text_content
            .map(|t| truncate_chars(&sanitize_terminal_text(&t), 4096))
            .or_else(|| {
                payload
                    .raw_output
                    .as_ref()
                    .map(|v| compact_json_preview_bounded(v, 4096, true))
            });
        let output_hash = output_preview.as_deref().map(fingerprint_output_prefix);
        let location = format_all_locations(&payload.locations);
        let mime_type = format_all_mimes(&payload.mime_types);
        let acp_display =
            build_acp_diff_display(clean_title.as_deref(), &payload.diffs).map(Box::new);
        if self.upsert_tool_call(ToolCallIncoming {
            id: payload.id,
            title: clean_title,
            kind: payload.kind.as_deref().map(sanitize_single_line),
            status: payload.status.as_deref().map(sanitize_single_line),
            input_preview,
            output_preview,
            args_hash,
            output_hash,
            acp_display,
            location,
            mime_type,
        }) && !self.auto_scroll
        {
            self.has_unseen_output = true;
        }
    }
}

fn format_all_locations(locations: &[ToolCallLocation]) -> Option<String> {
    let formatted: Vec<String> = locations
        .iter()
        .filter_map(|loc| {
            let path = sanitize_single_line(&loc.path);
            if path.is_empty() {
                return None;
            }
            Some(match loc.line {
                Some(line) => format!("{path}:{line}"),
                None => path,
            })
        })
        .collect();
    if formatted.is_empty() {
        return None;
    }
    const MAX_SHOWN: usize = 8;
    if formatted.len() <= MAX_SHOWN {
        Some(formatted.join(", "))
    } else {
        Some(format!(
            "{} (+{} more)",
            formatted.get(..MAX_SHOWN).unwrap_or(&formatted).join(", "),
            formatted.len() - MAX_SHOWN
        ))
    }
}

fn format_all_mimes(mime_types: &[String]) -> Option<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for raw in mime_types {
        let clean = sanitize_single_line(raw);
        let trimmed = clean.trim();
        if !trimmed.is_empty() && !cleaned.iter().any(|m| m == trimmed) {
            cleaned.push(trimmed.to_string());
        }
    }
    (!cleaned.is_empty()).then(|| cleaned.join(", "))
}

fn build_acp_diff_display(title: Option<&str>, diffs: &[AcpDiffContent]) -> Option<ToolDisplay> {
    let first = diffs.first()?;
    let tool = title
        .map(display_tool_title)
        .filter(|t| !t.is_empty())
        .unwrap_or("edit")
        .to_string();
    let first_path = sanitize_single_line(&first.path);
    if diffs.len() == 1 {
        let summary = (!first_path.is_empty()).then_some(first_path);
        let (stats, mut lines) = match first.old_text.as_deref() {
            Some(old) => build_lcs_edit_diff(old, &first.new_text, false),
            None => build_write_file_diff(&first.new_text),
        };
        if lines.len() > MAX_ACP_DIFF_LINES {
            let omitted = lines.len() - MAX_ACP_DIFF_LINES;
            lines.truncate(MAX_ACP_DIFF_LINES);
            lines.push(DiffPreviewLine::Hunk(format!(
                "… ({omitted} more diff lines omitted)"
            )));
        }
        return Some(ToolDisplay {
            tool,
            summary,
            stats: Some(stats),
            badge: None,
            body: ToolDisplayBody::Diff {
                header_row: None,
                lines,
                footer: None,
            },
        });
    }

    let base = if first_path.is_empty() {
        "files"
    } else {
        &first_path
    };
    let summary = Some(format!("{base} (+{} more)", diffs.len() - 1));
    let mut all_lines = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut remaining_lines = MAX_ACP_DIFF_LINES;
    let mut omitted_lines = 0usize;
    for diff in diffs.iter().take(MAX_ACP_DIFF_FILES) {
        let (added, removed, lines) = match diff.old_text.as_deref() {
            Some(old) => {
                let (_, lines) = build_lcs_edit_diff(old, &diff.new_text, false);
                let a = lines
                    .iter()
                    .filter(|l| matches!(l, DiffPreviewLine::Added(_)))
                    .count();
                let r = lines
                    .iter()
                    .filter(|l| matches!(l, DiffPreviewLine::Removed(_)))
                    .count();
                (a, r, lines)
            }
            None => {
                let (_, lines) = build_write_file_diff(&diff.new_text);
                (lines.len(), 0, lines)
            }
        };
        total_added += added;
        total_removed += removed;
        if remaining_lines == 0 {
            omitted_lines = omitted_lines.saturating_add(lines.len());
            continue;
        }
        let p = sanitize_single_line(&diff.path);
        let label = if p.is_empty() { "file" } else { &p };
        all_lines.push(DiffPreviewLine::Hunk(format!("--- {label} ---")));
        let take_n = lines.len().min(remaining_lines);
        omitted_lines = omitted_lines.saturating_add(lines.len().saturating_sub(take_n));
        all_lines.extend(lines.into_iter().take(take_n));
        remaining_lines = remaining_lines.saturating_sub(take_n);
    }
    if omitted_lines > 0 {
        all_lines.push(DiffPreviewLine::Hunk(format!(
            "… ({omitted_lines} more diff lines omitted)"
        )));
    }
    if diffs.len() > MAX_ACP_DIFF_FILES {
        all_lines.push(DiffPreviewLine::Hunk(format!(
            "… (+{} more files omitted)",
            diffs.len() - MAX_ACP_DIFF_FILES
        )));
    }

    Some(ToolDisplay {
        tool,
        summary,
        stats: Some(format!("(+{total_added}/-{total_removed})")),
        badge: None,
        body: ToolDisplayBody::Diff {
            header_row: None,
            lines: all_lines,
            footer: None,
        },
    })
}

pub(crate) fn parse_permissions_command(
    args: &[String],
) -> Result<PermissionsCommand, &'static str> {
    match args {
        [] => Ok(PermissionsCommand::List),
        [sub] if sub.eq_ignore_ascii_case("list") => Ok(PermissionsCommand::List),
        [sub] if sub.eq_ignore_ascii_case("reset") || sub.eq_ignore_ascii_case("clear") => {
            Ok(PermissionsCommand::Reset)
        }
        [sub, num_raw] if sub.eq_ignore_ascii_case("remove") || sub.eq_ignore_ascii_case("rm") => {
            match num_raw.parse::<usize>() {
                Ok(n) if n >= 1 => Ok(PermissionsCommand::Remove(n)),
                _ => Err("Usage: /permissions [list | reset | remove <N>]"),
            }
        }
        _ => Err("Usage: /permissions [list | reset | remove <N>]"),
    }
}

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
        history.get(next).cloned()
    } else {
        let cur = (*idx)?;
        if cur + 1 >= history.len() {
            *idx = None;
            Some(String::new())
        } else {
            let next = cur + 1;
            *idx = Some(next);
            history.get(next).cloned()
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_app.rs"]
mod tests;
