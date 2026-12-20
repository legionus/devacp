// SPDX-License-Identifier: GPL-2.0-or-later

use crate::checkpoint::RollbackError;
use crate::config::ClipboardCommand;
use crate::keybindings::BindContext;
use crate::mcp::gate::{McpPermissionPolicy, format_argv_inline};
use crate::rc::commands::CommandId;
use crate::sessions::{
    SessionLogger, SessionStore, combine_prompt_prefixes, compose_wire_prompt,
};
use crate::tui::app::{
    AppState, ChatItem, PermissionsCommand, SlashResolution, TextBuffer,
};
use crate::tui::index::IndexMode;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{
    build_prompt_blocks_for_submit, rebuild_acp_session_for_context,
};
use crate::tui::runner::commands::execute_command_seq;
use crate::tui::runner::events::flush_unlogged_items;
use crate::tui::runner::runtime::{PipeDoneMsg, RuntimeManager, RuntimeState};
use crate::tui::runner::terminal::TerminalExternalAction;
use crate::tui::{clipboard, pipe};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::{Arc, RwLock};

pub(crate) async fn perform_rollback_checkpoint(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    force: bool,
) {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before rolling back checkpoints.".to_string(),
        ));
        return;
    }
    match runtime_mgr.rollback_latest_checkpoint(force).await {
        Ok(report) => {
            runtime_mgr.sync_cockpit_status(app).await;
            app.items.push(ChatItem::SystemNotice(format!(
                "Rolled back checkpoint #{}: {} restored, {} removed.",
                report.checkpoint_id,
                report.restored_files.len(),
                report.removed_files.len()
            )));
        }
        Err(RollbackError::Empty) => {
            app.items.push(ChatItem::SystemNotice(
                "No agent checkpoints available to roll back.".to_string(),
            ));
        }
        Err(RollbackError::ExternalEditsDetected(paths)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "External edits detected after last agent turn ({}). Run `/rollback force` to overwrite.",
                paths.join(", ")
            )));
        }
        Err(RollbackError::Other(e)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Checkpoint rollback failed: {e}"
            )));
        }
    }
}

pub(crate) fn guard_external_action(
    app: &mut AppState,
    action: TerminalExternalAction,
) -> Option<TerminalExternalAction> {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return None;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before running external tool.".to_string(),
        ));
        return None;
    }
    Some(action)
}

pub(crate) fn apply_permissions_command(
    app: &mut AppState,
    fallback_configured: &[Vec<String>],
    policy_opt: Option<&Arc<RwLock<McpPermissionPolicy>>>,
    cmd: PermissionsCommand,
) {
    match cmd {
        PermissionsCommand::List => {
            let configured: Vec<Vec<String>> = policy_opt
                .and_then(|p| p.read().ok().map(|g| g.configured_prefixes().to_vec()))
                .unwrap_or_else(|| fallback_configured.to_vec());
            let session_lines: Vec<String> = policy_opt
                .and_then(|p| {
                    p.read().ok().map(|g| {
                        g.session_rules()
                            .iter()
                            .enumerate()
                            .map(|(idx, r)| format!("  [{}] {}", idx + 1, r.describe()))
                            .collect()
                    })
                })
                .unwrap_or_default();

            if configured.is_empty() && session_lines.is_empty() {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP permission rules (all mutating tools and sandbox commands require approval)."
                        .to_string(),
                ));
                return;
            }
            let mut lines = Vec::new();
            if !configured.is_empty() {
                lines.push(
                    "Configured sandbox_allow_commands (non-local sandboxes only):".to_string(),
                );
                for prefix in &configured {
                    lines.push(format!("  [cfg] {} *", format_argv_inline(prefix)));
                }
            }
            if !session_lines.is_empty() {
                lines.push(
                    "Session MCP rules (/permissions remove <N> or /permissions reset):".to_string(),
                );
                lines.extend(session_lines);
            }
            app.items.push(ChatItem::SystemNotice(lines.join("\n")));
        }
        PermissionsCommand::Reset => {
            let Some(policy) = policy_opt else {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP server in this session.".to_string(),
                ));
                return;
            };
            let removed = policy
                .write()
                .map(|mut g| g.clear_session_rules())
                .unwrap_or(0);
            let note = if removed == 0 {
                "No session MCP permission rules to clear.".to_string()
            } else {
                format!("Cleared {removed} session MCP permission rule(s).")
            };
            let extra = if policy
                .read()
                .ok()
                .is_some_and(|g| !g.configured_prefixes().is_empty())
            {
                " (Configured sandbox_allow_commands remain active.)"
            } else {
                ""
            };
            app.items
                .push(ChatItem::SystemNotice(format!("{note}{extra}")));
        }
        PermissionsCommand::Remove(n) => {
            let Some(policy) = policy_opt else {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP server in this session.".to_string(),
                ));
                return;
            };
            let removed = policy
                .write()
                .ok()
                .and_then(|mut g| g.remove_session_rule(n));
            match removed {
                Some(rule) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Removed session MCP rule [{n}]: {}",
                        rule.describe()
                    )));
                }
                None => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "No session MCP rule #{n}. Run `/permissions` to list active rules."
                    )));
                }
            }
        }
    }
}

/// Submit the current chat input buffer, dispatching registered slash commands
/// or forwarding the prompt to the active ACP agent.
pub(crate) async fn submit_chat_input(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let raw = app.take_input();
    if raw.trim().is_empty() {
        return None;
    }
    match app.resolve_slash_or_prompt(&raw) {
        SlashResolution::RunCommands(seq) => {
            Box::pin(execute_command_seq(app, runtime_mgr, &seq, logger, env)).await
        }
        SlashResolution::ForwardToAgent(prompt_text) => {
            forward_prompt_to_agent(app, runtime_mgr, logger, env, prompt_text).await;
            None
        }
    }
}

/// Forward a user prompt directly to the active ACP agent session.
pub(crate) async fn forward_prompt_to_agent(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
    prompt_text: String,
) {
    let store = env.store;
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if runtime_mgr.ready_client().is_none() {
        app.items.push(ChatItem::SystemNotice(format!(
            "ACP agent is not ready (status: {}).",
            app.agent_status
        )));
        return;
    }
    if app.session_id.is_empty() {
        app.items.push(ChatItem::SystemNotice(
            "ACP session is still initializing; please wait.".to_string(),
        ));
        return;
    }
    if app.is_generating {
        let cancel_label = app
            .keymap
            .primary_key_for(BindContext::Chat, CommandId::Cancel)
            .unwrap_or_else(|| "/quit".to_string());
        app.items.push(ChatItem::SystemNotice(format!(
            "Agent is still generating; press {cancel_label} to cancel first."
        )));
        return;
    }
    if app.needs_acp_rebuild
        && let Err(e) =
            rebuild_acp_session_for_context(app, runtime_mgr, store, env.sess_cfg).await
    {
        app.input = prompt_text;
        app.cursor_chars = app.input.chars().count();
        app.items.push(ChatItem::SystemNotice(format!(
            "Failed to rebuild agent context: {e}"
        )));
        return;
    }
    let RuntimeState::Ready(rt) = &runtime_mgr.state else {
        app.items.push(ChatItem::SystemNotice(format!(
            "ACP agent is not ready (status: {}).",
            app.agent_status
        )));
        return;
    };
    let client = Arc::clone(&rt.client);
    let runtime_kind = rt.runtime_kind;
    let prompt_caps = rt.init.agent_capabilities.prompt.clone();

    let was_persisted = logger.as_ref().is_some_and(|l| l.is_persisted());
    app.items.push(ChatItem::user_with_ts(
        prompt_text.clone(),
        crate::sessions::unix_now(),
    ));
    flush_unlogged_items(app, logger);
    if !was_persisted && logger.as_ref().is_some_and(|l| l.is_persisted()) {
        let _ = app.index.refresh(store);
    }
    let prefix = combine_prompt_prefixes(
        app.pending_workspace_hint.take(),
        app.pending_sandbox_notice.take(),
    );
    let wire_prompt = compose_wire_prompt(
        prefix,
        app.pending_replay_context.take(),
        prompt_text.clone(),
    );
    let (prompt_blocks, dropped) = build_prompt_blocks_for_submit(
        app,
        &prompt_text,
        wire_prompt,
        runtime_kind,
        &prompt_caps,
    );
    for reason in dropped {
        app.items.push(ChatItem::SystemNotice(reason));
    }
    app.reset_stream_sanitizers();
    app.start_turn();
    client.prompt_async(app.session_id.clone(), prompt_blocks);
}

/// Handle keys consumed by active slash/file autocomplete popups in chat input.
pub(crate) fn handle_chat_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    if app.slash_popup.is_some() && handle_slash_popup_key(app, key) {
        return true;
    }
    if app.file_popup.is_some() && handle_file_popup_key(app, key) {
        return true;
    }
    false
}

/// Handle keys consumed by active inline prompts in transcript mode.
pub(crate) fn handle_transcript_prompt_key(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    key: KeyEvent,
) -> bool {
    if app.transcript_search_prompt.is_some() {
        handle_transcript_search_key(app, key);
        return true;
    }
    if app.pipe_prompt.is_some() {
        handle_pipe_prompt_key(app, runtime_mgr, key);
        return true;
    }
    false
}

/// Handle plain text editing keys for the chat input box (unbound keys only).
pub(crate) fn handle_chat_text_input(app: &mut AppState, key: KeyEvent) {
    match key.code {
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete_char(),
        KeyCode::Left => app.move_left(),
        KeyCode::Right => app.move_right(),
        KeyCode::Home => app.move_home(),
        KeyCode::End => app.move_end(),
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            app.insert_char(c);
        }
        _ => {}
    }
}

/// Handle a key press while the slash-command popup is visible.
fn handle_slash_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Up if plain => {
            app.slash_popup_prev();
            true
        }
        KeyCode::Down if plain => {
            app.slash_popup_next();
            true
        }
        KeyCode::Tab if plain => {
            app.slash_popup_substitute();
            true
        }
        KeyCode::Enter if plain => {
            let exact = app
                .slash_popup_selected()
                .is_some_and(|cmd| cmd.name == app.input);
            if !exact {
                app.slash_popup_substitute();
            } else {
                app.slash_popup = None;
            }
            false
        }
        KeyCode::Esc => {
            app.slash_popup = None;
            true
        }
        _ => false,
    }
}

/// Handle a key press while the `@path` file autocomplete popup is visible.
fn handle_file_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Up if plain => {
            app.file_popup_prev();
            true
        }
        KeyCode::Down if plain => {
            app.file_popup_next();
            true
        }
        KeyCode::Tab | KeyCode::Enter if plain => {
            app.file_popup_substitute();
            true
        }
        KeyCode::Esc => {
            app.file_popup = None;
            true
        }
        _ => false,
    }
}

/// Handle a key press while the pipe prompt is active.
fn handle_pipe_prompt_key(app: &mut AppState, runtime_mgr: &RuntimeManager, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.close_pipe_prompt();
        }
        KeyCode::Up => {
            app.pipe_history_up();
        }
        KeyCode::Down => {
            app.pipe_history_down();
        }
        KeyCode::Enter => {
            let raw_cmd = app
                .pipe_prompt
                .as_ref()
                .map(|b| b.text.clone())
                .unwrap_or_default();
            app.close_pipe_prompt();
            let trimmed = raw_cmd.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            if raw_cmd.chars().any(char::is_control) {
                app.items.push(ChatItem::SystemNotice(
                    "Pipe command contains disallowed control characters.".to_string(),
                ));
                return;
            }
            app.record_pipe_history(&trimmed);
            let Some(text) = app
                .selected_message_index()
                .and_then(|i| app.items.get(i))
                .and_then(ChatItem::copyable_text)
            else {
                app.items.push(ChatItem::SystemNotice(
                    "Nothing selected to pipe.".to_string(),
                ));
                return;
            };
            if text.len() > pipe::MAX_PIPE_INPUT_BYTES {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Cannot pipe message: content exceeds {} byte limit.",
                    pipe::MAX_PIPE_INPUT_BYTES
                )));
                return;
            }
            let cwd = app.repo.root.clone();
            let session_id = app.devacp_session_id.clone();
            let tx = runtime_mgr.pipe_tx.clone();
            tokio::spawn(async move {
                let outcome =
                    pipe::pipe_text_to_shell(&trimmed, &text, &cwd, pipe::PIPE_TIMEOUT).await;
                let summary = pipe::format_pipe_summary(&outcome);
                let _ = tx.send(PipeDoneMsg {
                    session_id,
                    summary,
                });
            });
        }
        _ => {
            if let Some(buf) = app.pipe_prompt.as_mut()
                && handle_text_buffer_edit_key(buf, key)
            {
                app.pipe_history_idx = None;
            }
        }
    }
}

/// Apply cursor navigation / single-line text edits to a `TextBuffer`.
/// Returns `true` when the text content itself changed.
pub(crate) fn handle_text_buffer_edit_key(buf: &mut TextBuffer, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Left => {
            buf.move_left();
            false
        }
        KeyCode::Right => {
            buf.move_right();
            false
        }
        KeyCode::Home => {
            buf.move_home();
            false
        }
        KeyCode::End => {
            buf.move_end();
            false
        }
        KeyCode::Backspace => {
            buf.backspace();
            true
        }
        KeyCode::Delete => {
            buf.delete_char();
            true
        }
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            buf.insert_char(c);
            true
        }
        _ => false,
    }
}

/// Handle a key press while the in-transcript `/` search prompt is active.
fn handle_transcript_search_key(app: &mut AppState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.close_transcript_search();
        }
        KeyCode::Enter => {
            let query = app
                .transcript_search_prompt
                .as_ref()
                .map(|b| b.text.clone())
                .unwrap_or_default();
            app.close_transcript_search();
            app.update_transcript_search(query.clone());
            if !query.trim().is_empty() && app.transcript_search_matches.is_empty() {
                app.items.push(ChatItem::SystemNotice(format!(
                    "No matches for '{}'.",
                    query.trim()
                )));
            }
        }
        _ => {
            let updated_query = if let Some(buf) = app.transcript_search_prompt.as_mut()
                && handle_text_buffer_edit_key(buf, key)
            {
                Some(buf.text.clone())
            } else {
                None
            };
            if let Some(q) = updated_query {
                app.update_transcript_search(q);
            }
        }
    }
}

/// Handle a key press while editing a single-line prompt (filter, tag draft).
pub(crate) fn handle_prompt_edit_key(key: KeyEvent, draft: &mut String) -> Option<bool> {
    match key.code {
        KeyCode::Esc => Some(false),
        KeyCode::Enter => Some(true),
        KeyCode::Backspace => {
            draft.pop();
            None
        }
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            draft.push(c);
            None
        }
        _ => None,
    }
}

/// Switch back to the Sessions Index view.
pub(crate) fn switch_to_index(
    app: &mut AppState,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    mode: IndexMode,
) {
    crate::tui::runner::events::flush_unlogged_items(app, logger);
    let _ = app.index.refresh(store);
    app.index.mode = mode;
    app.view = crate::tui::index::AppView::Index;
}

/// Copy text to the clipboard and report the outcome in the transcript.
pub(crate) async fn copy_text_and_notify(
    app: &mut AppState,
    text: String,
    label: &str,
    clipboard_command: Option<ClipboardCommand>,
) {
    if text.is_empty() {
        app.items.push(ChatItem::SystemNotice(format!(
            "Nothing to copy in {label}."
        )));
        return;
    }
    if text.len() > clipboard::MAX_CLIPBOARD_BYTES {
        app.items.push(ChatItem::SystemNotice(format!(
            "Cannot copy {label}: content exceeds {} byte limit.",
            clipboard::MAX_CLIPBOARD_BYTES
        )));
        return;
    }
    let text_for_sys = text.clone();
    let sys = tokio::task::spawn_blocking(move || {
        clipboard::try_system_clipboard(&text_for_sys, clipboard_command.as_ref())
    })
    .await
    .unwrap_or_default();
    let osc52 = clipboard::write_osc52_stdout(&text);
    let msg = match clipboard::format_copy_summary(label, &text, &sys, osc52) {
        Ok(ok) => ok,
        Err(err) => err,
    };
    app.items.push(ChatItem::SystemNotice(msg));
}
