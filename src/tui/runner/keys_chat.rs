// SPDX-License-Identifier: GPL-2.0-or-later

use crate::checkpoint::RollbackError;
use crate::config::ClipboardCommand;
use crate::keybindings::KeyAction;
use crate::mcp::gate::{McpPermissionPolicy, format_argv_inline};
use std::sync::{Arc, RwLock};
use crate::sanitize::sanitize_single_line;
use crate::sessions::{
    SessionLogger, SessionStore, combine_prompt_prefixes, compose_wire_prompt, parse_tag_list,
};
use crate::tui::app::{
    ActiveModal, AppState, ChatFocus, ChatItem, LocalCommandOutcome, PermissionsCommand,
    TextBuffer,
};
use crate::tui::index::IndexMode;
use crate::tui::markdown::extract_last_code_block;
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{
    MAX_PENDING_ATTACHMENTS, build_attachment_from_path,
    build_prompt_blocks_for_submit, fork_session_and_attach, rebuild_acp_session_for_context,
};
use crate::tui::runner::events::flush_unlogged_items;
use crate::tui::runner::runtime::{PipeDoneMsg, RuntimeManager, RuntimeState};
use crate::tui::runner::terminal::TerminalExternalAction;
use crate::tui::{clipboard, pipe};
use crate::util::truncate_chars;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

async fn perform_rollback_checkpoint(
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

fn guard_external_action(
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

/// Dispatch a resolved key action that originated from a chord binding.
///
/// Chord bindings are resolved centrally in `handle_key_event`, so this
/// mirrors the subset of the chat-view dispatch that a chord can plausibly
/// trigger. Actions that are inherently view-specific (Submit, Newline,
/// scroll/history navigation) are handled by the existing per-view match
/// blocks and are not routed here.
pub(crate) async fn dispatch_key_action(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    action: KeyAction,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let store = env.store;
    match action {
        KeyAction::QuitOrCancel => {}
        KeyAction::Help => {
            app.help_scroll.offset = 0;
            app.modal = Some(ActiveModal::Help);
        }
        KeyAction::ExternalEditor => {
            return guard_external_action(app, TerminalExternalAction::EditChatInput);
        }
        KeyAction::ViewDiff => {
            return guard_external_action(app, TerminalExternalAction::ViewGitDiff);
        }
        KeyAction::RollbackCheckpoint => {
            perform_rollback_checkpoint(app, runtime_mgr, false).await;
        }
        KeyAction::EditBrief => {
            return guard_external_action(app, TerminalExternalAction::EditTaskBrief);
        }
        KeyAction::SessionsIndex => {
            switch_to_index(app, store, logger, IndexMode::Sessions);
        }
        KeyAction::Cancel => {
            if app.is_generating {
                if let Some(client) = runtime_mgr.ready_client()
                    && !app.session_id.is_empty()
                {
                    let _ = client.cancel(app.session_id.clone());
                    app.items
                        .push(ChatItem::SystemNotice("Cancel requested...".to_string()));
                }
            } else {
                switch_to_index(app, store, logger, IndexMode::Sessions);
            }
        }
        KeyAction::ToggleThoughts => {
            app.show_thoughts = !app.show_thoughts;
        }
        KeyAction::ModePicker => {
            app.open_mode_picker();
        }
        KeyAction::ModelPicker => {
            app.open_model_picker();
        }
        KeyAction::AgentPicker => {
            app.open_agent_picker();
        }
        KeyAction::SandboxPicker => {
            app.open_sandbox_picker();
        }
        KeyAction::RefsPicker => {
            app.open_refs_picker();
        }
        KeyAction::ScrollUp => {
            app.scroll_up(10);
            if app.scroll_offset == 0 {
                crate::tui::runner::events::load_older_window(app, store);
            }
        }
        KeyAction::ScrollDown => app.scroll_down(10),
        KeyAction::HistoryPrev => {
            if !app.move_input_up() {
                app.history_up();
            }
        }
        KeyAction::HistoryNext => {
            if !app.move_input_down() {
                app.history_down();
            }
        }
        KeyAction::Newline => {
            app.insert_char('\n');
        }
        KeyAction::Submit => {}
    }
    None
}

/// Handle a key press while the chat input is focused.
fn handle_permissions_command(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    cmd: PermissionsCommand,
) {
    let policy_opt = runtime_mgr.active_mcp_policy();
    apply_permissions_command(
        app,
        &runtime_mgr.sandbox_allow_commands,
        policy_opt.as_ref(),
        cmd,
    );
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
                lines.push("Configured sandbox_allow_commands (non-local sandboxes only):".to_string());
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
                    "No active runtime session rules to clear.".to_string(),
                ));
                return;
            };
            let cleared = policy
                .write()
                .map(|mut g| g.clear_session_rules())
                .unwrap_or(0);
            let cfg_count = policy
                .read()
                .map(|g| g.configured_prefixes().len())
                .unwrap_or(0);
            let suffix = if cfg_count > 0 {
                format!(" ({cfg_count} configured sandbox_allow_commands rule(s) remain active)")
            } else {
                String::new()
            };
            app.items.push(ChatItem::SystemNotice(format!(
                "Cleared {cleared} session MCP permission rule(s).{suffix}"
            )));
        }
        PermissionsCommand::Remove(n) => {
            let Some(policy) = policy_opt else {
                app.items.push(ChatItem::SystemNotice(
                    "No active runtime session rules to modify.".to_string(),
                ));
                return;
            };
            let removed = policy
                .write()
                .ok()
                .and_then(|mut g| g.remove_session_rule(n));
            match removed {
                Some(rule) => app.items.push(ChatItem::SystemNotice(format!(
                    "Removed session rule #{n}: {}",
                    rule.describe()
                ))),
                None => app.items.push(ChatItem::SystemNotice(format!(
                    "No session permission rule #{n}. Run /permissions to list active indices."
                ))),
            }
        }
    }
}

pub(crate) async fn handle_chat_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let store = env.store;
    if app.chat_focus == ChatFocus::Transcript {
        return handle_transcript_key(app, runtime_mgr, key, logger, env).await;
    }

    // Slash-command popup intercepts navigation/selection keys before the
    // generic keybinding resolution (Up/Down are history, Enter is submit).
    if app.slash_popup.is_some() && handle_slash_popup_key(app, key) {
        return None;
    }
    if app.file_popup.is_some() && handle_file_popup_key(app, key) {
        return None;
    }

    if let Some(action) = app.keybindings.resolve(key) {
        match action {
            KeyAction::QuitOrCancel => {}
            KeyAction::Help => {
                app.help_scroll.offset = 0;
                app.modal = Some(ActiveModal::Help);
            }
            KeyAction::ExternalEditor => {
                return guard_external_action(app, TerminalExternalAction::EditChatInput);
            }
            KeyAction::ViewDiff => {
                return guard_external_action(app, TerminalExternalAction::ViewGitDiff);
            }
            KeyAction::RollbackCheckpoint => {
                perform_rollback_checkpoint(app, runtime_mgr, false).await;
            }
            KeyAction::EditBrief => {
                return guard_external_action(app, TerminalExternalAction::EditTaskBrief);
            }
            KeyAction::SessionsIndex => {
                switch_to_index(app, store, logger, IndexMode::Sessions);
            }
            KeyAction::Cancel => {
                if app.is_generating {
                    if let Some(client) = runtime_mgr.ready_client()
                        && !app.session_id.is_empty()
                    {
                        let _ = client.cancel(app.session_id.clone());
                        app.items
                            .push(ChatItem::SystemNotice("Cancel requested...".to_string()));
                    }
                } else {
                    switch_to_index(app, store, logger, IndexMode::Sessions);
                }
            }
            KeyAction::ToggleThoughts => {
                app.show_thoughts = !app.show_thoughts;
            }
            KeyAction::ModePicker => {
                app.open_mode_picker();
            }
            KeyAction::ModelPicker => {
                app.open_model_picker();
            }
            KeyAction::AgentPicker => {
                app.open_agent_picker();
            }
            KeyAction::SandboxPicker => {
                app.open_sandbox_picker();
            }
            KeyAction::RefsPicker => {
                app.open_refs_picker();
            }
            KeyAction::ScrollUp => {
                app.scroll_up(10);
                if app.scroll_offset == 0 {
                    crate::tui::runner::events::load_older_window(app, store);
                }
            }
            KeyAction::ScrollDown => app.scroll_down(10),
            KeyAction::HistoryPrev => {
                if !app.move_input_up() {
                    app.history_up();
                }
            }
            KeyAction::HistoryNext => {
                if !app.move_input_down() {
                    app.history_down();
                }
            }
            KeyAction::Newline => {
                app.insert_char('\n');
            }
            KeyAction::Submit => {
                let raw = app.take_input();
                if raw.trim().is_empty() {
                    return None;
                }
                match app.handle_slash_or_prompt(&raw) {
                    LocalCommandOutcome::Handled => {}
                    LocalCommandOutcome::Clear => {
                        flush_unlogged_items(app, logger);
                        app.items.clear();
                        app.transcript_cache.invalidate_all();
                        app.exit_transcript_focus();
                        app.selected_message_key = None;
                        app.selection_pinned = true;
                        app.scroll_offset = 0;
                        app.auto_scroll = true;
                        app.window_start_seq = None;
                        app.pending_attachments.clear();
                        app.items
                            .push(ChatItem::SystemNotice("Transcript cleared.".to_string()));
                        app.flushed_item_count = app.items.len();
                    }
                    LocalCommandOutcome::OpenIndex => {
                        switch_to_index(app, store, logger, IndexMode::Sessions);
                    }
                    LocalCommandOutcome::OpenMemories => {
                        switch_to_index(app, store, logger, IndexMode::Memories);
                    }
                    LocalCommandOutcome::SetTitle(title) => {
                        let clean = truncate_chars(&sanitize_single_line(&title), 200);
                        app.session_title = Some(clean.clone());
                        if let Some(log) = logger.as_mut() {
                            let _ = log.update_title(&clean);
                            if log.is_persisted() {
                                let _ = app.index.refresh(store);
                            }
                        }
                        if !app.session_id.is_empty()
                            && let RuntimeState::Ready(rt) = &runtime_mgr.state
                            && rt.init.supports_session_title()
                        {
                            match rt
                                .client
                                .session_set_title(app.session_id.clone(), clean.clone())
                                .await
                            {
                                Ok(()) => {
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Session title updated to '{clean}'."
                                    )));
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "ACP session/set_title failed for '{}': {}",
                                        app.session_id,
                                        e
                                    );
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Session title updated locally to '{clean}' (agent sync failed: {}).",
                                        sanitize_single_line(&e.to_string())
                                    )));
                                }
                            }
                        } else {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Session title updated to '{clean}'."
                            )));
                        }
                        app.flushed_item_count = app.items.len();
                    }
                    LocalCommandOutcome::ModifyTags(raw_tags) => {
                        let Some(log) = logger.as_mut() else {
                            app.items.push(ChatItem::SystemNotice(
                                "Cannot manage tags: session logging is disabled.".to_string(),
                            ));
                            return None;
                        };
                        let trimmed = raw_tags.trim();
                        if trimmed.is_empty() {
                            match log.get_tags() {
                                Ok(tags) if tags.is_empty() => {
                                    app.items.push(ChatItem::SystemNotice(
                                        "Session has no tags (use `/tag +bug -wip` or `/tag auth,api`).".to_string(),
                                    ));
                                }
                                Ok(tags) => {
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Session tags: [{}]",
                                        tags.join(", ")
                                    )));
                                }
                                Err(e) => {
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Failed to read tags: {e}"
                                    )));
                                }
                            }
                            app.flushed_item_count = app.items.len();
                            return None;
                        }

                        let res = if trimmed.split_whitespace().any(|t| t.starts_with('+') || t.starts_with('-')) {
                            let mut add = Vec::new();
                            let mut remove = Vec::new();
                            for tok in trimmed.split_whitespace() {
                                if let Some(rest) = tok.strip_prefix('-') {
                                    remove.push(rest.to_string());
                                } else if let Some(rest) = tok.strip_prefix('+') {
                                    add.push(rest.to_string());
                                } else {
                                    add.push(tok.to_string());
                                }
                            }
                            log.modify_tags(&add, &remove)
                        } else {
                            parse_tag_list(trimmed)
                                .and_then(|tags| log.modify_tags(&tags, &[]))
                        };
                        match res {
                            Ok(updated) => {
                                if log.is_persisted() {
                                    let _ = app.index.refresh(store);
                                }
                                app.items.push(ChatItem::SystemNotice(if updated.is_empty() {
                                    "Session tags cleared.".to_string()
                                } else {
                                    format!("Session tags: [{}]", updated.join(", "))
                                }));
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Failed to update tags: {e}"
                                )));
                            }
                        }
                        app.flushed_item_count = app.items.len();
                    }
                    LocalCommandOutcome::ForkSession => {
                        flush_unlogged_items(app, logger);
                        if !logger.as_ref().is_some_and(|l| l.is_persisted()) {
                            app.items.push(ChatItem::SystemNotice(
                                "Cannot fork: send at least one message first.".to_string(),
                            ));
                            return None;
                        }
                        let Some(cur_id) = app.devacp_session_id.clone() else {
                            app.items.push(ChatItem::SystemNotice(
                                "Cannot fork: no active saved session.".to_string(),
                            ));
                            return None;
                        };
                        if let Err(msg) = fork_session_and_attach(
                            &cur_id,
                            None,
                            app,
                            runtime_mgr,
                            logger,
                            env,
                        )
                        .await
                        {
                            app.items.push(ChatItem::SystemNotice(msg));
                        }
                    }
                    LocalCommandOutcome::Quit => {
                        app.should_quit = true;
                    }
                    LocalCommandOutcome::ViewDiff => {
                        return guard_external_action(app, TerminalExternalAction::ViewGitDiff);
                    }
                    LocalCommandOutcome::OpenSandboxShell => match app.sandbox_name.as_deref() {
                        None => {
                            app.items.push(ChatItem::SystemNotice(
                                "No sandbox is configured for this session (press Ctrl+S to select one)."
                                    .to_string(),
                            ));
                        }
                        Some(name) => {
                            match crate::sandbox::inspect::load_live_runtime_info(name) {
                                Ok(Some(info)) => {
                                    return guard_external_action(
                                        app,
                                        TerminalExternalAction::OpenSandboxShell(info.endpoint),
                                    );
                                }
                                Ok(None) => {
                                    let dir_hint = crate::sandbox::inspect::sandbox_state_dir(name)
                                        .ok()
                                        .filter(|d| d.is_dir())
                                        .map(|d| format!(" Logs: {}", d.display()))
                                        .unwrap_or_default();
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Sandbox '{name}' has no live VM/container runtime right now.{dir_hint}"
                                    )));
                                }
                                Err(e) => {
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "Cannot inspect sandbox '{name}': {e}"
                                    )));
                                }
                            }
                        }
                    }
                    LocalCommandOutcome::RollbackCheckpoint { force } => {
                        perform_rollback_checkpoint(app, runtime_mgr, force).await;
                    }
                    LocalCommandOutcome::Permissions(cmd) => {
                        handle_permissions_command(app, runtime_mgr, cmd);
                    }
                    LocalCommandOutcome::ClearAttachments => {
                        let count = app.pending_attachments.len();
                        app.pending_attachments.clear();
                        app.items.push(ChatItem::SystemNotice(format!(
                            "Cleared {count} staged attachment(s)."
                        )));
                    }
                    LocalCommandOutcome::AttachFile(path) => {
                        if app.read_only {
                            app.items.push(ChatItem::SystemNotice(
                                "Session is read-only (repository directory missing on disk)."
                                    .to_string(),
                            ));
                            return None;
                        }
                        if app.pending_attachments.len() >= MAX_PENDING_ATTACHMENTS {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Attachment limit reached (max {MAX_PENDING_ATTACHMENTS}); send prompt or `/attach clear`."
                            )));
                            return None;
                        }
                        let RuntimeState::Ready(rt) = &runtime_mgr.state else {
                            app.items.push(ChatItem::SystemNotice(
                                "ACP agent is not connected yet; cannot inspect prompt capabilities for /attach."
                                    .to_string(),
                            ));
                            return None;
                        };
                        match build_attachment_from_path(
                            &app.repo,
                            &path,
                            &rt.init.agent_capabilities.prompt,
                            rt.runtime_kind,
                        ) {
                            Ok(att) => {
                                let label = att.label.clone();
                                app.pending_attachments.push(att);
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Staged attachment: {label} ({} staged)",
                                    app.pending_attachments.len()
                                )));
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Cannot attach '{}': {}",
                                    sanitize_single_line(&path),
                                    sanitize_single_line(&e.to_string())
                                )));
                            }
                        }
                    }
                    LocalCommandOutcome::EditBrief => {
                        return guard_external_action(app, TerminalExternalAction::EditTaskBrief);
                    }

                    LocalCommandOutcome::Authenticate => {
                        let has_terminal_login = runtime_mgr.has_terminal_login();
                        if let RuntimeState::Ready(rt) = &runtime_mgr.state {
                            if !rt.init.auth_methods.is_empty() || has_terminal_login {
                                let methods = rt.init.auth_methods.clone();
                                if app.session_id.is_empty() && runtime_mgr.pending_action.is_none()
                                {
                                    runtime_mgr.pending_action =
                                        Some(PendingChatAction::NewSession {
                                            parent_session_id: None,
                                            replay_context: None,
                                            title: String::new(),
                                        });
                                }
                                app.open_auth_dialog(&methods, has_terminal_login, None);
                            } else {
                                app.items.push(ChatItem::SystemNotice(
                                    "Active ACP agent does not advertise any authentication methods."
                                        .to_string(),
                                ));
                            }
                        } else {
                            app.items.push(ChatItem::SystemNotice(
                                "ACP agent is not connected.".to_string(),
                            ));
                        }
                    }
                    LocalCommandOutcome::CopyLast { code_only } => {
                        let last_reply = app.items.iter().rev().find_map(|item| match item {
                            ChatItem::AssistantMessage { text, .. } => Some(text.as_str()),
                            _ => None,
                        });
                        match last_reply {
                            None => {
                                app.items.push(ChatItem::SystemNotice(
                                    "No assistant reply to copy.".to_string(),
                                ));
                            }
                            Some(text) if code_only => match extract_last_code_block(text) {
                                Some(code) => {
                                    copy_text_and_notify(
                                        app,
                                        code,
                                        "last code block",
                                        runtime_mgr.clipboard_command.clone(),
                                    )
                                    .await;
                                }
                                None => {
                                    app.items.push(ChatItem::SystemNotice(
                                        "No code block found in the last assistant message."
                                            .to_string(),
                                    ));
                                }
                            },
                            Some(text) => {
                                copy_text_and_notify(
                                    app,
                                    text.to_string(),
                                    "last assistant message",
                                    runtime_mgr.clipboard_command.clone(),
                                )
                                .await;
                            }
                        }
                    }
                    LocalCommandOutcome::ForwardToAgent(prompt_text) => {
                        if app.read_only {
                            app.items.push(ChatItem::SystemNotice(
                                "Session is read-only (repository directory missing on disk)."
                                    .to_string(),
                            ));
                            return None;
                        }
                        if runtime_mgr.ready_client().is_none() {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "ACP agent is not ready (status: {}).",
                                app.agent_status
                            )));
                            return None;
                        }
                        if app.session_id.is_empty() {
                            app.items.push(ChatItem::SystemNotice(
                                "ACP session is still initializing; please wait.".to_string(),
                            ));
                            return None;
                        }
                        if app.is_generating {
                            let cancel_label = app
                                .keybindings
                                .cancel
                                .primary_label()
                                .unwrap_or_else(|| "/quit".to_string());
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Agent is still generating; press {cancel_label} to cancel first."
                            )));
                            return None;
                        }
                        if app.needs_acp_rebuild
                            && let Err(e) =
                                rebuild_acp_session_for_context(app, runtime_mgr, store, env.sess_cfg)
                                    .await
                        {
                            app.input = prompt_text;
                            app.cursor_chars = app.input.chars().count();
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Failed to rebuild agent context: {e}"
                            )));
                            return None;
                        }
                        let RuntimeState::Ready(rt) = &runtime_mgr.state else {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "ACP agent is not ready (status: {}).",
                                app.agent_status
                            )));
                            return None;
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
                }
            }
        }
        return None;
    }

    match key.code {
        KeyCode::Tab
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            if !app.enter_transcript_focus() {
                app.items.push(ChatItem::SystemNotice(
                    "No messages in transcript to select.".to_string(),
                ));
            }
        }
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
    None
}

/// Handle a key press while the slash-command popup is visible. Returns `true`
/// when the key was consumed by the popup (so generic handling must be skipped).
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
            // Exact match: submit the typed text as-is. Otherwise substitute
            // the highlighted command into the input and keep editing.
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

/// Handle a key press while transcript selection focus is active.
async fn handle_transcript_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let store = env.store;
    if app.transcript_search_prompt.is_some() {
        handle_transcript_search_key(app, key);
        return None;
    }
    if app.pipe_prompt.is_some() {
        handle_pipe_prompt_key(app, runtime_mgr, key);
        return None;
    }

    if let Some(action) = app.keybindings.resolve(key) {
        match action {
            KeyAction::QuitOrCancel => return None,
            KeyAction::Help => {
                app.help_scroll.offset = 0;
                app.modal = Some(ActiveModal::Help);
                return None;
            }
            KeyAction::SessionsIndex => {
                switch_to_index(app, store, logger, IndexMode::Sessions);
                return None;
            }
            KeyAction::ToggleThoughts => {
                app.show_thoughts = !app.show_thoughts;
                app.sync_selection_after_visibility_change();
                return None;
            }
            KeyAction::ModePicker => {
                app.open_mode_picker();
                return None;
            }
            KeyAction::ModelPicker => {
                app.open_model_picker();
                return None;
            }
            KeyAction::AgentPicker => {
                app.open_agent_picker();
                return None;
            }
            KeyAction::SandboxPicker => {
                app.open_sandbox_picker();
                return None;
            }
            KeyAction::RefsPicker => {
                app.open_refs_picker();
                return None;
            }
            KeyAction::ScrollUp => {
                app.scroll_up(10);
                return None;
            }
            KeyAction::ScrollDown => {
                app.scroll_down(10);
                return None;
            }
            KeyAction::Cancel => {
                app.exit_transcript_focus();
                return None;
            }
            KeyAction::ViewDiff => {
                return guard_external_action(app, TerminalExternalAction::ViewGitDiff);
            }
            KeyAction::RollbackCheckpoint => {
                perform_rollback_checkpoint(app, runtime_mgr, false).await;
                return None;
            }
            KeyAction::EditBrief => {
                return guard_external_action(app, TerminalExternalAction::EditTaskBrief);
            }
            KeyAction::HistoryPrev
            | KeyAction::HistoryNext
            | KeyAction::Submit
            | KeyAction::Newline
            | KeyAction::ExternalEditor => {}
        }
    }

    match key.code {
        KeyCode::Tab | KeyCode::Char('i') => {
            app.exit_transcript_focus();
        }
        KeyCode::Enter => {
            app.open_selected_item_viewer();
        }
        KeyCode::Char('/') => {
            app.open_transcript_search();
        }
        KeyCode::Char('n') => {
            if !app.transcript_search_query.is_empty() && !app.jump_transcript_search(true) {
                app.items.push(ChatItem::SystemNotice(format!(
                    "No matches for '{}'.",
                    app.transcript_search_query
                )));
            }
        }
        KeyCode::Char('N') => {
            if !app.transcript_search_query.is_empty() && !app.jump_transcript_search(false) {
                app.items.push(ChatItem::SystemNotice(format!(
                    "No matches for '{}'.",
                    app.transcript_search_query
                )));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => app.select_prev_message(),
        KeyCode::Down | KeyCode::Char('j') => app.select_next_message(),
        KeyCode::Home | KeyCode::Char('g') => app.select_first_message(),
        KeyCode::End | KeyCode::Char('G') => app.select_last_message(),
        KeyCode::Char('y') => {
            if let Some(text) = app
                .selected_message_index()
                .and_then(|i| app.items.get(i))
                .and_then(ChatItem::copyable_text)
            {
                copy_text_and_notify(
                    app,
                    text,
                    "selected message",
                    runtime_mgr.clipboard_command.clone(),
                )
                .await;
            } else {
                app.items.push(ChatItem::SystemNotice(
                    "Nothing selected to copy.".to_string(),
                ));
            }
        }
        KeyCode::Char('|') => {
            let has_text = app
                .selected_message_index()
                .and_then(|i| app.items.get(i))
                .and_then(ChatItem::copyable_text)
                .is_some();
            if has_text {
                app.open_pipe_prompt();
            } else {
                app.items.push(ChatItem::SystemNotice(
                    "Nothing selected to pipe.".to_string(),
                ));
            }
        }
        KeyCode::Char('x') | KeyCode::Char(' ') => {
            if app.read_only {
                app.items.push(ChatItem::SystemNotice(
                    "Session is read-only (repository directory missing on disk).".to_string(),
                ));
                return None;
            }
            if app.is_generating {
                app.items.push(ChatItem::SystemNotice(
                    "Wait for generation to finish or cancel before excluding messages."
                        .to_string(),
                ));
                return None;
            }
            flush_unlogged_items(app, logger);
            let idx = app.selected_message_index()?;
            let item = app.items.get_mut(idx)?;
            if matches!(
                item,
                ChatItem::ThoughtBlock { .. } | ChatItem::ToolCallBlock { .. }
            ) {
                app.items.push(ChatItem::SystemNotice(
                    "Thinking and tool call blocks are already omitted from agent context; press 'd' to delete."
                        .to_string(),
                ));
                return None;
            }
            let new_excluded = !item.is_excluded();
            if let (Some(sid), Some(seq)) = (&app.devacp_session_id, item.event_seq())
                && logger.as_ref().is_some_and(|l| l.is_persisted())
                && let Err(e) = store.set_event_excluded(sid, seq, new_excluded)
            {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Failed to update message flag: {e}"
                )));
                return None;
            }
            item.set_excluded(new_excluded);
            app.transcript_cache.invalidate_item(idx);
            app.needs_acp_rebuild = true;
        }
        KeyCode::Char('d') => {
            if app.read_only {
                app.items.push(ChatItem::SystemNotice(
                    "Session is read-only (repository directory missing on disk).".to_string(),
                ));
                return None;
            }
            if app.is_generating {
                app.items.push(ChatItem::SystemNotice(
                    "Wait for generation to finish or cancel before deleting messages.".to_string(),
                ));
                return None;
            }
            flush_unlogged_items(app, logger);
            let idx = app.selected_message_index()?;
            let deleted_key = app.selection_key_at(idx);
            let seq = app.items.get(idx).and_then(ChatItem::event_seq);
            let affects_context = app
                .items
                .get(idx)
                .is_some_and(ChatItem::is_in_replay_context);
            if let (Some(sid), Some(event_seq)) = (&app.devacp_session_id, seq)
                && logger.as_ref().is_some_and(|l| l.is_persisted())
                && let Err(e) = store.delete_event(sid, event_seq)
            {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Failed to delete message: {e}"
                )));
                return None;
            }
            if idx < app.items.len() {
                app.items.remove(idx);
                app.transcript_cache.remove_item(idx);
                // Invalidate the item that shifted into position idx (its separator may change).
                if idx < app.items.len() {
                    app.transcript_cache.invalidate_item(idx);
                }
                if idx < app.flushed_item_count {
                    app.flushed_item_count -= 1;
                }
            }
            if affects_context {
                app.needs_acp_rebuild = true;
            }
            let _ = app.index.refresh(store);
            // Selection is seq-based: deleting a non-selected message keeps the
            // selection intact. If the selected message itself was deleted, fall
            // back to the nearest remaining selectable message.
            if app.selected_message_key == deleted_key {
                let remaining = app.selectable_message_keys();
                if remaining.is_empty() {
                    app.selected_message_key = None;
                    app.exit_transcript_focus();
                } else {
                    app.selected_message_key = Some(remaining[0]);
                    // Selection moved to a different message; re-pin the viewport.
                    app.selection_pinned = true;
                }
            }
        }
        KeyCode::Char('f') => {
            if app.is_generating {
                app.items.push(ChatItem::SystemNotice(
                    "Wait for generation to finish or cancel before forking.".to_string(),
                ));
                return None;
            }
            flush_unlogged_items(app, logger);
            let idx = app.selected_message_index()?;
            let Some(seq) = app.items.get(idx).and_then(ChatItem::event_seq) else {
                app.items.push(ChatItem::SystemNotice(
                    "Cannot fork: selected message is not persisted yet.".to_string(),
                ));
                return None;
            };
            if !logger.as_ref().is_some_and(|l| l.is_persisted()) {
                app.items.push(ChatItem::SystemNotice(
                    "Cannot fork: session is not persisted yet.".to_string(),
                ));
                return None;
            }
            let Some(cur_id) = app.devacp_session_id.clone() else {
                app.items.push(ChatItem::SystemNotice(
                    "Cannot fork: no active saved session.".to_string(),
                ));
                return None;
            };
            if let Err(msg) = fork_session_and_attach(
                &cur_id,
                Some(seq),
                app,
                runtime_mgr,
                logger,
                env,
            )
            .await
            {
                app.items.push(ChatItem::SystemNotice(msg));
            }
        }
        _ => {}
    }
    None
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