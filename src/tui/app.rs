// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::protocol::{
    AvailableCommand, InitializeResult, ModeInfo, ModelInfo, PermissionOutcome, PermissionRequest,
    SessionConfigOption, SessionNewResult, SessionPromptResult, SessionUpdate,
};
use crate::keybindings::KeyBindings;
use crate::repo::RepoContext;
use crate::sanitize::{TerminalSanitizer, sanitize_single_line, sanitize_terminal_text};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub enum ChatItem {
    UserMessage(String),
    AssistantMessage(String),
    ThoughtBlock(String),
    ToolCallBlock {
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

pub enum ActiveModal {
    Permission {
        req: PermissionRequest,
        reply: Option<oneshot::Sender<PermissionOutcome>>,
        selected: usize,
    },
    ModePicker {
        selected: usize,
    },
    ModelPicker {
        selected: usize,
    },
    Help,
}

pub enum LocalCommandOutcome {
    Handled,
    Clear,
    ListSessions,
    ForwardToAgent(String),
    SetMode(String),
    SetModel(String),
    Quit,
}

pub struct AppState {
    pub repo: RepoContext,
    #[allow(dead_code)]
    pub agent_label: String,
    pub agent_name: String,
    #[allow(dead_code)]
    pub agent_version: String,
    pub session_id: String,
    pub devacp_session_id: Option<String>,
    pub session_title: Option<String>,
    pub flushed_item_count: usize,
    pub pending_replay_context: Option<String>,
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
    pub keybindings: KeyBindings,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub is_generating: bool,
    pub show_thoughts: bool,
    pub tick: usize,
    pub items: Vec<ChatItem>,
    pub scroll_offset: usize,
    pub max_scroll: usize,
    pub auto_scroll: bool,
    pub input: String,
    /// Cursor position measured in Unicode scalar values (chars), NOT bytes!
    pub cursor_chars: usize,
    pub input_history: Vec<String>,
    pub history_idx: Option<usize>,
    pub modal: Option<ActiveModal>,
    pub should_quit: bool,
    msg_sanitizer: TerminalSanitizer,
    thought_sanitizer: TerminalSanitizer,
}

impl AppState {
    pub fn new(
        repo: RepoContext,
        agent_label: String,
        init: &InitializeResult,
        sess: &SessionNewResult,
        mcp_mode: String,
        keybindings: KeyBindings,
        theme: Theme,
    ) -> Self {
        let agent_name = sanitize_single_line(
            &init
                .agent_info
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| agent_label.clone()),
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

        let mut items = Vec::new();
        let mcp_mode = sanitize_single_line(&mcp_mode);
        let repo_summary = if repo.is_git {
            format!(
                "Connected to {} {} | Repo: {} (branch: {}) | MCP devacp-repo: {}",
                agent_name,
                agent_version,
                repo.root.display(),
                repo.branch.as_deref().unwrap_or("HEAD"),
                mcp_mode
            )
        } else {
            format!(
                "Connected to {} {} | Dir: {} (non-git) | MCP devacp-repo: {}",
                agent_name,
                agent_version,
                repo.root.display(),
                mcp_mode
            )
        };
        let help_hint = match keybindings.help.primary_label() {
            Some(key) => format!("Press {key} (or /help) for keybindings and commands."),
            None => "Type /help for keybindings and commands.".to_string(),
        };
        items.push(ChatItem::SystemNotice(repo_summary));
        items.push(ChatItem::SystemNotice(help_hint));

        Self {
            repo,
            agent_label,
            agent_name,
            agent_version,
            session_id: sess.session_id.clone(),
            devacp_session_id: None,
            session_title: None,
            flushed_item_count: items.len(),
            pending_replay_context: None,
            current_mode,
            available_modes,
            current_model,
            available_models,
            config_options: sess.config_options.clone(),
            available_commands: Vec::new(),
            usage_used: 0,
            usage_size: 0,
            mcp_mode,
            mcp_call_count: None,
            keybindings,
            theme,
            status_bar: StatusBarConfig::default(),
            is_generating: false,
            show_thoughts: true,
            tick: 0,
            items,
            scroll_offset: 0,
            max_scroll: 0,
            auto_scroll: true,
            input: String::new(),
            cursor_chars: 0,
            input_history: Vec::new(),
            history_idx: None,
            modal: None,
            should_quit: false,
            msg_sanitizer: TerminalSanitizer::new(),
            thought_sanitizer: TerminalSanitizer::new(),
        }
    }

    pub fn mcp_calls(&self) -> Option<u64> {
        self.mcp_call_count
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
    }

    pub fn reset_stream_sanitizers(&mut self) {
        self.msg_sanitizer.reset();
        self.thought_sanitizer.reset();
    }

    pub fn insert_char(&mut self, c: char) {
        let byte_idx = self.char_to_byte(self.cursor_chars);
        self.input.insert(byte_idx, c);
        self.cursor_chars += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor_chars == 0 {
            return;
        }
        let end_byte = self.char_to_byte(self.cursor_chars);
        let start_byte = self.char_to_byte(self.cursor_chars - 1);
        self.input.drain(start_byte..end_byte);
        self.cursor_chars -= 1;
    }

    pub fn delete_char(&mut self) {
        let len_chars = self.input.chars().count();
        if self.cursor_chars >= len_chars {
            return;
        }
        let start_byte = self.char_to_byte(self.cursor_chars);
        let end_byte = self.char_to_byte(self.cursor_chars + 1);
        self.input.drain(start_byte..end_byte);
    }

    pub fn move_left(&mut self) {
        self.cursor_chars = self.cursor_chars.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let max = self.input.chars().count();
        if self.cursor_chars < max {
            self.cursor_chars += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_chars = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_chars = self.input.chars().count();
    }

    pub fn take_input(&mut self) -> String {
        let taken = std::mem::take(&mut self.input);
        self.cursor_chars = 0;
        self.history_idx = None;
        let trimmed = taken.trim().to_string();
        if !trimmed.is_empty() && self.input_history.last() != Some(&trimmed) {
            self.input_history.push(trimmed);
        }
        taken
    }

    pub fn history_up(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => self.input_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.input = self.input_history[next_idx].clone();
        self.cursor_chars = self.input.chars().count();
    }

    pub fn history_down(&mut self) {
        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 >= self.input_history.len() {
            self.history_idx = None;
            self.input.clear();
            self.cursor_chars = 0;
        } else {
            let next_idx = idx + 1;
            self.history_idx = Some(next_idx);
            self.input = self.input_history[next_idx].clone();
            self.cursor_chars = self.input.chars().count();
        }
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.input.len())
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.auto_scroll = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_add(lines).min(self.max_scroll);
        if self.scroll_offset >= self.max_scroll {
            self.auto_scroll = true;
        }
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
            "/sessions" => LocalCommandOutcome::ListSessions,
            "/thoughts" => {
                self.show_thoughts = !self.show_thoughts;
                self.items.push(ChatItem::SystemNotice(format!(
                    "Reasoning/thoughts visibility: {}",
                    if self.show_thoughts { "shown" } else { "hidden" }
                )));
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

    pub fn apply_session_update(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(text) => {
                self.thought_sanitizer.reset();
                let clean = self.msg_sanitizer.push(&text);
                if clean.is_empty() {
                    return;
                }
                if let Some(ChatItem::AssistantMessage(buf)) = self.items.last_mut() {
                    buf.push_str(&clean);
                } else {
                    self.items.push(ChatItem::AssistantMessage(clean));
                }
            }
            SessionUpdate::AgentThoughtChunk(text) => {
                self.msg_sanitizer.reset();
                let clean = self.thought_sanitizer.push(&text);
                if clean.is_empty() {
                    return;
                }
                if let Some(ChatItem::ThoughtBlock(buf)) = self.items.last_mut() {
                    buf.push_str(&clean);
                } else {
                    self.items.push(ChatItem::ThoughtBlock(clean));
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
                let input_preview = raw_input.as_ref().map(compact_json_preview);
                let output_preview = raw_output.as_ref().map(compact_json_preview);
                self.upsert_tool_call(
                    tool_call_id,
                    Some(sanitize_single_line(&title)),
                    kind.as_deref().map(sanitize_single_line),
                    Some(status_str),
                    input_preview,
                    output_preview,
                );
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
                let input_preview = raw_input.as_ref().map(compact_json_preview);
                let output_preview = text_content
                    .map(|t| truncate_text(&sanitize_single_line(&t), 200))
                    .or_else(|| raw_output.as_ref().map(compact_json_preview));
                self.upsert_tool_call(
                    tool_call_id,
                    title.as_deref().map(sanitize_single_line),
                    kind.as_deref().map(sanitize_single_line),
                    status.as_deref().map(sanitize_single_line),
                    input_preview,
                    output_preview,
                );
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
        self.is_generating = false;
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

    fn upsert_tool_call(
        &mut self,
        id: String,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        input_preview: Option<String>,
        output_preview: Option<String>,
    ) {
        for item in self.items.iter_mut().rev() {
            if let ChatItem::ToolCallBlock {
                id: existing_id,
                title: existing_title,
                kind: existing_kind,
                status: existing_status,
                input_preview: existing_in,
                output_preview: existing_out,
            } = item
                && *existing_id == id
            {
                if let Some(t) = title {
                    *existing_title = t;
                }
                if kind.is_some() {
                    *existing_kind = kind;
                }
                if let Some(s) = status {
                    *existing_status = s;
                }
                if input_preview.is_some() {
                    *existing_in = input_preview;
                }
                if output_preview.is_some() {
                    *existing_out = output_preview;
                }
                return;
            }
        }
        self.items.push(ChatItem::ToolCallBlock {
            id,
            title: title.unwrap_or_else(|| "tool".to_string()),
            kind,
            status: status.unwrap_or_else(|| "pending".to_string()),
            input_preview,
            output_preview,
        });
    }
}

pub fn compact_json_preview(val: &Value) -> String {
    let raw = match val {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string(val).unwrap_or_default(),
    };
    truncate_text(&sanitize_single_line(&raw), 160)
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    let single = s.replace('\n', " ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let cut: String = single.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{cut}...")
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_app.rs"]
mod tests;
