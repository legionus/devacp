// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::types::{ConfigOptionValue, PermissionOptionKind};
use crate::config::MemoryConfig;
use crate::keybindings::BindContext;
use crate::rc::commands::CommandId;
use crate::sessions::{
    MemoryEntry, MemorySaveParams, MemorySource, SessionLogger, SessionRecord, SessionStore,
    parse_tag_list, unix_now, validate_memory_key,
};
use crate::tui::app::{
    ActiveModal, AppState, ChatItem, MemoryEditorField, MemoryEditorState, TextBuffer,
};
use crate::tui::index::IndexMode;
use crate::tui::picker_filter::PickerFilter;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{apply_generic_config_option, apply_model_selection, switch_mode};
use crate::tui::runner::events::switch_folder_and_runtime;
use crate::tui::runner::keys_chat::handle_text_buffer_edit_key;
use crate::tui::runner::runtime::RuntimeManager;
use crate::tui::runner::terminal::TerminalExternalAction;
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Handle a key press while a modal dialog is open.
pub(crate) async fn handle_modal_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let ext = handle_modal_key_inner(app, runtime_mgr, key, logger, env).await;
    if ext.is_none() && app.modal.is_none() {
        app.promote_next_acp_permission();
    }
    ext
}

async fn handle_modal_key_inner(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    if crate::tui::runner::dismiss_expired_permission_modal(app) {
        return None;
    }
    let mut modal = app.modal.take()?;
    let is_cancel = app
        .keymap
        .matches_command(BindContext::Chat, key, CommandId::Cancel)
        || key.code == KeyCode::Esc;

    match &mut modal {
        ActiveModal::Permission {
            req,
            reply,
            selected,
            reason_input,
            ..
        } => {
            let tool_title = req
                .tool_call
                .title
                .clone()
                .unwrap_or_else(|| "tool".to_string());
            if let Some(buf) = reason_input {
                if is_cancel {
                    *reason_input = None;
                    app.modal = Some(modal);
                    return None;
                }
                if key.code == KeyCode::Enter {
                    let clean = crate::sanitize::sanitize_single_line(&buf.text);
                    let opt_id = if clean.is_empty() {
                        "deny".to_string()
                    } else {
                        format!("deny:{clean}")
                    };
                    submit_permission_outcome(
                        reply,
                        logger,
                        tool_title,
                        crate::acp::types::PermissionOutcome::Selected(opt_id),
                    );
                    return None;
                }
                let _ = handle_text_buffer_edit_key(buf, key);
                app.modal = Some(modal);
                return None;
            }
            if is_cancel {
                submit_permission_outcome(
                    reply,
                    logger,
                    tool_title,
                    crate::acp::types::PermissionOutcome::Cancelled,
                );
                return None;
            }
            let count = req.options.len();
            if handle_list_nav(key.code, selected, count) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                    let idx = (c as usize) - ('1' as usize);
                    if let Some(opt_id) = req.options.get(idx).map(|o| o.option_id.clone()) {
                        if !activate_permission_option(
                            opt_id,
                            reply,
                            reason_input,
                            logger,
                            tool_title,
                        ) {
                            app.modal = Some(modal);
                        }
                    } else {
                        app.modal = Some(modal);
                    }
                }
                KeyCode::Char('y')
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if let Some(opt_id) = req
                        .options
                        .iter()
                        .find(|o| matches!(o.kind, Some(PermissionOptionKind::AllowOnce)))
                        .map(|o| o.option_id.clone())
                    {
                        if !activate_permission_option(
                            opt_id,
                            reply,
                            reason_input,
                            logger,
                            tool_title,
                        ) {
                            app.modal = Some(modal);
                        }
                    } else {
                        app.modal = Some(modal);
                    }
                }
                KeyCode::Char('n')
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if let Some(opt_id) = req
                        .options
                        .iter()
                        .find(|o| matches!(o.kind, Some(PermissionOptionKind::RejectOnce)))
                        .or_else(|| {
                            req.options
                                .iter()
                                .find(|o| o.kind.as_ref().is_some_and(PermissionOptionKind::is_reject))
                        })
                        .map(|o| o.option_id.clone())
                    {
                        if !activate_permission_option(
                            opt_id,
                            reply,
                            reason_input,
                            logger,
                            tool_title,
                        ) {
                            app.modal = Some(modal);
                        }
                    } else {
                        app.modal = Some(modal);
                    }
                }
                KeyCode::Char('r')
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT)
                        && req.options.iter().any(|o| o.option_id == "deny_reason") =>
                {
                    *reason_input = Some(TextBuffer::new(String::new()));
                    app.modal = Some(modal);
                }
                KeyCode::Enter => {
                    if let Some(opt_id) = req.options.get(*selected).map(|o| o.option_id.clone()) {
                        if !activate_permission_option(
                            opt_id,
                            reply,
                            reason_input,
                            logger,
                            tool_title,
                        ) {
                            app.modal = Some(modal);
                        }
                    } else {
                        submit_permission_outcome(
                            reply,
                            logger,
                            tool_title,
                            crate::acp::types::PermissionOutcome::Cancelled,
                        );
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModePicker { filter } => {
            if is_cancel {
                return None;
            }
            let count = app.available_modes.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_modes.get(idx).map(|m| m.name.clone())
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            match key.code {
                KeyCode::Enter => {
                    if let Some(mode) = app.available_modes.get(orig_idx).cloned()
                        && let Some(client) = runtime_mgr.ready_client()
                        && !app.session_id.is_empty()
                    {
                        switch_mode(app, &client, mode.id, &mode.name, logger).await;
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModelPicker { filter } => {
            if is_cancel {
                return None;
            }
            let count = app.available_models.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_models.get(idx).map(|m| m.name.clone())
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            match key.code {
                KeyCode::Enter => {
                    if let Some(model) = app.available_models.get(orig_idx).cloned()
                        && let Some(client) = runtime_mgr.ready_client()
                        && !app.session_id.is_empty()
                    {
                        apply_model_selection(app, &client, model.model_id, logger).await;
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ConfigPicker(state) => {
            if app.config_options.is_empty() {
                return None;
            }
            state.selected_option = state.selected_option.min(app.config_options.len() - 1);
            if let Some(ref mut sel_idx) = state.selecting_value {
                let choices: Vec<String> = app.config_options[state.selected_option]
                    .select_options()
                    .map(|c| c.value.clone())
                    .collect();
                if choices.is_empty() || is_cancel || matches!(key.code, KeyCode::Backspace | KeyCode::Left) {
                    state.selecting_value = None;
                    app.modal = Some(modal);
                    return None;
                }
                if handle_list_nav(key.code, sel_idx, choices.len()) {
                    app.modal = Some(modal);
                    return None;
                }
                if matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
                    if let Some(chosen_val) = choices.get(*sel_idx).cloned()
                        && let Some(client) = runtime_mgr.ready_client()
                        && !app.session_id.is_empty()
                    {
                        let config_id = app.config_options[state.selected_option].id.clone();
                        apply_generic_config_option(
                            app,
                            &client,
                            config_id,
                            ConfigOptionValue::String(chosen_val),
                            logger,
                        )
                        .await;
                    }
                    state.selecting_value = None;
                    if app.config_options.is_empty() {
                        return None;
                    }
                    state.selected_option =
                        state.selected_option.min(app.config_options.len() - 1);
                }
                app.modal = Some(modal);
                return None;
            }

            if is_cancel || key.code == KeyCode::Char('q') {
                return None;
            }
            let count = app.config_options.len();
            if handle_list_nav(key.code, &mut state.selected_option, count) {
                app.modal = Some(modal);
                return None;
            }
            if matches!(key.code, KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right) {
                let opt = &app.config_options[state.selected_option];
                if opt.is_boolean() {
                    let next_val = !opt
                        .current_value
                        .as_ref()
                        .and_then(ConfigOptionValue::as_bool)
                        .unwrap_or(false);
                    let config_id = opt.id.clone();
                    if let Some(client) = runtime_mgr.ready_client()
                        && !app.session_id.is_empty()
                    {
                        apply_generic_config_option(
                            app,
                            &client,
                            config_id,
                            ConfigOptionValue::Bool(next_val),
                            logger,
                        )
                        .await;
                    }
                    if app.config_options.is_empty() {
                        return None;
                    }
                    state.selected_option =
                        state.selected_option.min(app.config_options.len() - 1);
                } else {
                    let current = opt.current_value.as_ref().and_then(ConfigOptionValue::as_str);
                    let initial_sel = opt
                        .select_options()
                        .position(|c| Some(c.value.as_str()) == current)
                        .unwrap_or(0);
                    if opt.select_options().next().is_some() {
                        state.selecting_value = Some(initial_sel);
                    }
                }
            }
            app.modal = Some(modal);
        }
        ActiveModal::AgentPicker { filter } => {
            if is_cancel {
                return None;
            }
            let count = app.available_agents.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_agents
                    .get(idx)
                    .map(|a| format!("{} {}", a.name, a.runtime.as_str()))
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            match key.code {
                KeyCode::Enter => {
                    if let Some(agent) = app.available_agents.get(orig_idx).cloned() {
                        crate::tui::runner::events::switch_agent_preset(
                            &agent.name,
                            app,
                            runtime_mgr,
                            logger,
                            env,
                        )
                        .await;
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::SandboxPicker { filter } => {
            if is_cancel {
                return None;
            }
            let count = app.available_sandboxes.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_sandboxes.get(idx).map(|s| {
                    let name = s.name.as_deref().unwrap_or("(none)");
                    match (s.driver, s.platform.as_deref()) {
                        (Some(driver), Some(platform)) => {
                            format!("{name} {} {platform}", driver.as_str())
                        }
                        (Some(driver), None) => format!("{name} {}", driver.as_str()),
                        (None, _) => name.to_string(),
                    }
                })
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            match key.code {
                KeyCode::Enter => {
                    if let Some(sandbox) = app.available_sandboxes.get(orig_idx).cloned() {
                        crate::tui::runner::events::switch_sandbox_preset(
                            sandbox.name.as_deref(),
                            app,
                            runtime_mgr,
                            env.sandboxes,
                        )
                        .await;
                        if let Some(ref sid) = app.devacp_session_id {
                            let _ = env.store.attach_resume_meta(crate::sessions::ResumeMetaParams {
                                session_id: sid,
                                agent: &app.agent_label,
                                model: &app.current_model,
                                mode: &app.current_mode,
                                sandbox: app.sandbox_name.as_deref().unwrap_or(""),
                                acp_session_id: &app.session_id,
                                git_branch: "",
                            });
                        }
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::RefsPicker { filter } => {
            // Informational popup: navigation is allowed, but there is no
            // selection action — Esc/Enter/q close it.
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            let count = app.ref_options.len();
            handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.ref_options.get(idx).map(|r| r.name.clone())
            });
            app.modal = Some(modal);
        }
        ActiveModal::FolderPicker { filter } => {
            if is_cancel {
                return None;
            }
            let count = app.index.folder_count();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                if idx == 0 {
                    Some("All repositories".to_string())
                } else {
                    app.index.folders.get(idx - 1).map(|f| f.repo_name.clone())
                }
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            match key.code {
                KeyCode::Enter => {
                    switch_folder_and_runtime(
                        app,
                        runtime_mgr,
                        orig_idx,
                        env.store,
                        logger,
                        env.sess_cfg,
                    )
                    .await;
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::MemoryViewer { entry, scroll } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            match key.code {
                KeyCode::Char('e') => {
                    if !env.mem_cfg.enabled {
                        app.index.status_flash =
                            Some("Memory storage is disabled in config.".to_string());
                        return None;
                    }
                    app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::from_entry(
                        entry,
                    )));
                    return None;
                }
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                KeyCode::PageDown => *scroll = scroll.saturating_add(10),
                _ => {}
            }
            app.modal = Some(modal);
        }
        ActiveModal::MemoryEditor(ed) => {
            if is_cancel {
                return None;
            }
            if app
                .keymap
                .matches_command(BindContext::Chat, key, CommandId::ExternalEditor)
            {
                app.modal = Some(modal);
                return Some(TerminalExternalAction::EditMemoryEditorContent);
            }
            if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                match save_memory_from_editor(ed, env.store, env.mem_cfg) {
                    Ok(saved) => {
                        let _ = app.index.refresh(env.store);
                        app.index.mode = IndexMode::Memories;
                        if let Some(pos) = app
                            .index
                            .memory_rows
                            .iter()
                            .position(|m| m.id == saved.summary.id)
                        {
                            app.index.selected_memory_row = pos;
                        }
                        app.index.status_flash =
                            Some(format!("Saved memory '{}'.", saved.summary.key));
                        return None;
                    }
                    Err(e) => {
                        ed.error = Some(e.to_string());
                        app.modal = Some(modal);
                        return None;
                    }
                }
            }
            match key.code {
                KeyCode::Tab => {
                    ed.focus = ed.focus.next();
                }
                KeyCode::BackTab => {
                    ed.focus = ed.focus.prev();
                }
                KeyCode::Enter => {
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.insert_char('\n');
                        ed.error = None;
                    } else {
                        ed.focus = ed.focus.next();
                    }
                }
                KeyCode::Up => {
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_up_line();
                    } else if ed.focus != MemoryEditorField::Key {
                        ed.focus = ed.focus.prev();
                    }
                }
                KeyCode::Down => {
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_down_line();
                    } else {
                        ed.focus = ed.focus.next();
                    }
                }
                KeyCode::Home => {
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_line_home();
                    } else {
                        ed.active_buffer_mut().move_home();
                    }
                }
                KeyCode::End => {
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_line_end();
                    } else {
                        ed.active_buffer_mut().move_end();
                    }
                }
                _ => {
                    if handle_text_buffer_edit_key(ed.active_buffer_mut(), key) {
                        ed.error = None;
                    }
                }
            }
            app.modal = Some(modal);
        }
        ActiveModal::Help => {
            if app
                .keymap
                .matches_command(BindContext::Global, key, CommandId::Help)
                || is_cancel
                || matches!(key.code, KeyCode::Enter | KeyCode::Char('q'))
            {
                return None;
            }
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_add(1);
                }
                KeyCode::PageUp => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_sub(10);
                }
                KeyCode::PageDown => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_add(10);
                }
                KeyCode::Home => app.help_scroll.offset = 0,
                KeyCode::End => app.help_scroll.offset = usize::MAX,
                _ => {}
            }
            app.modal = Some(modal);
        }
        ActiveModal::ErrorDialog { scroll, .. } | ActiveModal::DetailViewer { scroll, .. } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::SandboxError { name, scroll, .. } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::NONE {
                if app.is_generating {
                    app.push_notice(
                        "Wait for generation to finish or cancel before retrying sandbox."
                            .to_string(),
                    );
                    return None;
                }
                let retry_name = name.clone();
                drop(modal);
                if runtime_mgr.retry_sandbox_start(&retry_name, app).await {
                    app.push_notice(format!("Retrying sandbox '{retry_name}'..."));
                }
                return None;
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::AuthDialog {
            methods,
            selected,
            has_terminal_login,
            in_progress,
            auth_url,
            output_lines,
            error,
            scroll,
        } => {
            let plain_char = |ch: char| {
                key.code == KeyCode::Char(ch)
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT)
            };

            if in_progress.is_some() {
                if is_cancel {
                    runtime_mgr.pending_action = None;
                    app.items.push(ChatItem::SystemNotice(
                        "Authentication dismissed.".to_string(),
                    ));
                    return None;
                }
                if plain_char('c')
                    && let Some(url) = auth_url.clone()
                {
                    crate::tui::runner::keys_chat::copy_text_and_notify(
                        app,
                        url,
                        "auth URL",
                        runtime_mgr.clipboard_command.clone(),
                    )
                    .await;
                    if output_lines.len() >= 64 {
                        output_lines.drain(..output_lines.len() - 63);
                    }
                    output_lines.push("Copied auth URL to clipboard.".to_string());
                    app.modal = Some(modal);
                    return None;
                }
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(8),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(8),
                    _ => {}
                }
                app.modal = Some(modal);
                return None;
            }

            if is_cancel {
                runtime_mgr.pending_action = None;
                app.items.push(ChatItem::SystemNotice(
                    "Authentication cancelled.".to_string(),
                ));
                return None;
            }

            if *has_terminal_login
                && (plain_char('t') || (methods.is_empty() && key.code == KeyCode::Enter))
            {
                let action = TerminalExternalAction::AgentLogin {
                    agent_label: runtime_mgr.agent_label.clone(),
                    preset: runtime_mgr.active_preset().clone(),
                };
                app.modal = Some(modal);
                return Some(action);
            }

            if handle_list_nav(key.code, selected, methods.len()) {
                app.modal = Some(modal);
                return None;
            }

            if plain_char('c')
                && let Some(url) = auth_url.clone()
            {
                crate::tui::runner::keys_chat::copy_text_and_notify(
                    app,
                    url,
                    "auth URL",
                    runtime_mgr.clipboard_command.clone(),
                )
                .await;
                if output_lines.len() >= 64 {
                    output_lines.drain(..output_lines.len() - 63);
                }
                output_lines.push("Copied auth URL to clipboard.".to_string());
                app.modal = Some(modal);
                return None;
            }

            let chosen_idx = match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                    Some((c as usize) - ('1' as usize))
                }
                KeyCode::Enter => Some(*selected),
                _ => None,
            };
            if let Some(idx) = chosen_idx
                && let Some(method) = methods.get(idx)
            {
                if method.kind.is_terminal() {
                    if *has_terminal_login {
                        let action = TerminalExternalAction::AgentLogin {
                            agent_label: runtime_mgr.agent_label.clone(),
                            preset: runtime_mgr.active_preset().clone(),
                        };
                        app.modal = Some(modal);
                        return Some(action);
                    }
                    *error = Some(crate::acp::types::format_terminal_login_instruction(
                        &method.id,
                        &runtime_mgr.agent_label,
                    ));
                    app.modal = Some(modal);
                    return None;
                }
                if let Some(client) = runtime_mgr.ready_client() {
                    *in_progress = Some(method.id.clone());
                    *error = None;
                    *auth_url = None;
                    output_lines.clear();
                    *scroll = 0;
                    client.authenticate_async(method.id.clone());
                } else {
                    *error = Some("ACP agent is not connected.".to_string());
                }
            }
            app.modal = Some(modal);
        }
    }
    None
}

/// Apply standard vertical scroll keys to a scrollable text viewer modal.
fn apply_text_viewer_scroll_key(scroll: &mut usize, key: KeyEvent) {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
        KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
        KeyCode::PageDown => *scroll = scroll.saturating_add(10),
        KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
        KeyCode::End | KeyCode::Char('G') => *scroll = usize::MAX,
        _ => {}
    }
}

/// Save the memory editor content to the store.
fn save_memory_from_editor(
    ed: &MemoryEditorState,
    store: &SessionStore,
    mem_cfg: &MemoryConfig,
) -> Result<MemoryEntry> {
    if !mem_cfg.enabled {
        return Err(anyhow::anyhow!("Memory storage is disabled in config."));
    }
    let key = validate_memory_key(&ed.key.text)?;
    if ed.content.text.trim().is_empty() {
        return Err(anyhow::anyhow!("Memory content cannot be empty."));
    }
    let tags = parse_tag_list(&ed.tags.text)?;
    let is_rename = ed.original_key.as_deref().is_some_and(|orig| orig != key);
    if is_rename && store.get_memory(&ed.repo_root, &key)?.is_some() {
        return Err(anyhow::anyhow!(
            "Memory key '{key}' already exists in this repository."
        ));
    }
    let max_memories_per_repo = if is_rename {
        mem_cfg.max_memories_per_repo.saturating_add(1)
    } else {
        mem_cfg.max_memories_per_repo
    };
    let saved = store.save_memory(&MemorySaveParams {
        repo_root: ed.repo_root.to_string_lossy().into_owned(),
        repo_name: ed.repo_name.clone(),
        key,
        title: ed.title.text.trim().to_string(),
        content: ed.content.text.clone(),
        source: MemorySource::User,
        agent: "user".to_string(),
        tags,
        max_memories_per_repo,
        max_memory_bytes: mem_cfg.max_memory_bytes,
    })?;
    if is_rename && let Some(orig) = &ed.original_key {
        let _ = store.delete_memory(&ed.repo_root, orig);
    }
    Ok(saved)
}

fn submit_permission_outcome(
    reply: &mut Option<tokio::sync::oneshot::Sender<crate::acp::types::PermissionOutcome>>,
    logger: &mut Option<SessionLogger>,
    tool_title: String,
    outcome: crate::acp::types::PermissionOutcome,
) {
    if let Some(log) = logger.as_mut() {
        let outcome_label = match &outcome {
            crate::acp::types::PermissionOutcome::Selected(id) => id.clone(),
            crate::acp::types::PermissionOutcome::Cancelled => "cancelled".to_string(),
        };
        let _ = log.append(&SessionRecord::PermissionDecision {
            ts: unix_now(),
            tool_title,
            outcome: outcome_label,
        });
    }
    if let Some(tx) = reply.take() {
        let _ = tx.send(outcome);
    }
}

/// Returns `true` when the modal finished and should close, or `false` when it
/// transitioned into inline rejection-reason input mode.
fn activate_permission_option(
    option_id: String,
    reply: &mut Option<tokio::sync::oneshot::Sender<crate::acp::types::PermissionOutcome>>,
    reason_input: &mut Option<TextBuffer>,
    logger: &mut Option<SessionLogger>,
    tool_title: String,
) -> bool {
    if option_id == "deny_reason" {
        *reason_input = Some(TextBuffer::new(String::new()));
        return false;
    }
    submit_permission_outcome(
        reply,
        logger,
        tool_title,
        crate::acp::types::PermissionOutcome::Selected(option_id),
    );
    true
}

/// Navigate a list selection with arrow keys or j/k.
fn handle_list_nav(code: KeyCode, selected: &mut usize, count: usize) -> bool {
    match code {
        KeyCode::Up | KeyCode::Char('k') => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if count > 0 {
                *selected = (*selected + 1).min(count - 1);
            }
            true
        }
        _ => false,
    }
}

/// Handle `/` filter mode and navigation for a list picker. Returns `true` when
/// the key was consumed (filter active or navigation happened), `false` otherwise.
fn handle_picker_filter_key(
    app: &mut AppState,
    key: KeyEvent,
    filter: &mut PickerFilter,
    count: usize,
    label_at: impl Fn(&AppState, usize) -> Option<String>,
) -> bool {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);

    // `/` toggles filter mode: pressing it while filtering clears the query
    // and exits filter mode (restoring the full list).
    if key.code == KeyCode::Char('/') && plain {
        if filter.active {
            filter.clear(count);
        } else {
            filter.active = true;
        }
        return true;
    }

    // While filtering, typed chars go to the query; Up/Down/j/k navigate the
    // filtered list and Backspace edits the query. Enter/Esc stay special and
    // are handled by the caller.
    if filter.active {
        match key.code {
            KeyCode::Char(c) if plain => {
                filter.push_char(c, count, &|idx| label_at(app, idx));
                return true;
            }
            KeyCode::Backspace => {
                // Deleting the last character exits filter mode and restores
                // the full list.
                if filter.query.is_empty() {
                    filter.clear(count);
                } else {
                    filter.pop_char(count, &|idx| label_at(app, idx));
                }
                return true;
            }
            KeyCode::Up | KeyCode::Char('k') if plain => {
                filter.prev();
                return true;
            }
            KeyCode::Down | KeyCode::Char('j') if plain => {
                filter.next();
                return true;
            }
            _ => {}
        }
    }

    // Otherwise fall back to plain list navigation.
    handle_list_nav(key.code, &mut filter.selected, count)
}
