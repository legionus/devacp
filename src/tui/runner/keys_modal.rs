// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::elicitation::{
    ElicitationFieldKind, ElicitationMode, ElicitationOutcome, MAX_ELICITATION_STRING_VALUE_BYTES,
};
use crate::acp::types::{ConfigOptionValue, PermissionOptionKind};
use crate::agents::builder::{build_log_path, resolve_containerfile};
use crate::agents::persist::{PersistOutcome, PersistTarget, load_or_persist_recipe_preset};
use crate::agents::probe::{AgentAvailability, find_in_path};
use crate::agents::recipes::AgentRecipe;
use crate::config::{AgentRuntime, MemoryConfig};
use crate::keybindings::{BindContext, ChordFeedResult};
use crate::rc::commands::CommandId;
use crate::sessions::{
    MemoryEntry, MemorySaveParams, MemorySource, SessionLogger, SessionRecord, SessionStore,
    parse_tag_list, unix_now, validate_memory_key,
};
use crate::tui::app::{
    ActiveModal, AgentBuildModalState, AgentBuildPhase, AppState, ChatItem, ElicitationAction,
    ElicitationModalKind, ElicitationModalState, FormFieldInput, FormFocus, MemoryEditorField,
    MemoryEditorState, TextBuffer, TextEditOptions,
};
use crate::tui::editor::MAX_CHAT_EDITOR_BYTES;
use crate::tui::index::IndexMode;
use crate::tui::picker_filter::PickerFilter;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{
    apply_generic_config_option, apply_model_selection, switch_mode,
};
use crate::tui::runner::events::switch_folder_and_runtime;
use crate::tui::runner::keys_chat::handle_text_buffer_key_with_keymap;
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
        app.promote_next_acp_modal();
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
            scroll,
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
                    app.kill_buffer.break_chain();
                    *reason_input = None;
                    app.modal = Some(modal);
                    return None;
                }
                if key.code == KeyCode::Enter {
                    app.kill_buffer.break_chain();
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
                let _ = handle_text_buffer_key_with_keymap(
                    buf,
                    key,
                    &app.keymap,
                    &mut app.kill_buffer,
                    TextEditOptions {
                        multiline: false,
                        max_bytes: Some(MAX_CHAT_EDITOR_BYTES),
                    },
                );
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
            match key.code {
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(8);
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_sub(8);
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(8);
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_add(8);
                    app.modal = Some(modal);
                    return None;
                }
                _ => {}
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
                            req.options.iter().find(|o| {
                                o.kind.as_ref().is_some_and(PermissionOptionKind::is_reject)
                            })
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
        ActiveModal::Elicitation(state) => {
            if handle_elicitation_modal_key(app, runtime_mgr, state, key, is_cancel).await {
                app.modal = Some(modal);
            }
        }
        ActiveModal::ModePicker { filter } => {
            if app.available_modes.is_empty() {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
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
            if app.available_models.is_empty() {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
            if is_cancel {
                return None;
            }
            let count = app.available_models.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_models.get(idx).map(|m| {
                    format!(
                        "{} {} {}",
                        m.name,
                        m.model_id,
                        m.description.as_deref().unwrap_or("")
                    )
                })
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
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
            state.selected_option = state.selected_option.min(app.config_options.len() - 1);
            if let Some(ref mut sel_idx) = state.selecting_value {
                let selected_opt = app.config_options.get(state.selected_option)?;
                let choices: Vec<String> = selected_opt
                    .select_options()
                    .map(|c| c.value.clone())
                    .collect();
                if choices.is_empty()
                    || is_cancel
                    || matches!(key.code, KeyCode::Backspace | KeyCode::Left)
                {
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
                        let config_id = app
                            .config_options
                            .get(state.selected_option)
                            .map(|o| o.id.clone())?;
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
                    state.selected_option = state.selected_option.min(app.config_options.len() - 1);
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
            if matches!(
                key.code,
                KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right
            ) {
                let opt = app.config_options.get(state.selected_option)?;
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
                    state.selected_option = state.selected_option.min(app.config_options.len() - 1);
                } else {
                    let current = opt
                        .current_value
                        .as_ref()
                        .and_then(ConfigOptionValue::as_str);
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
            if app.available_agents.is_empty() {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
            if is_cancel {
                return None;
            }
            let count = app.available_agents.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_agents.get(idx).map(|a| {
                    format!(
                        "{} {} {} {}",
                        a.name,
                        a.runtime.as_str(),
                        a.status.as_str(),
                        a.description.as_deref().unwrap_or("")
                    )
                })
            }) {
                app.modal = Some(modal);
                return None;
            }
            let orig_idx = filter.selected_original().unwrap_or(0);
            let plain_u = key.code == KeyCode::Char('u')
                && !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Enter => {
                    if let Some(agent) = app.available_agents.get(orig_idx).cloned() {
                        activate_agent_picker_entry(&agent, false, app, runtime_mgr, logger, env)
                            .await;
                    }
                }
                _ if plain_u => {
                    if let Some(agent) = app.available_agents.get(orig_idx).cloned() {
                        if agent.runtime == AgentRuntime::Podman && agent.recipe_id.is_some() {
                            activate_agent_picker_entry(
                                &agent,
                                true,
                                app,
                                runtime_mgr,
                                logger,
                                env,
                            )
                            .await;
                        } else {
                            app.modal = Some(modal);
                        }
                    } else {
                        app.modal = Some(modal);
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::AgentBuild(state) => match &state.phase {
            AgentBuildPhase::Confirm => {
                let plain_q = key.code == KeyCode::Char('q')
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT);
                if is_cancel || plain_q {
                    app.open_agent_picker();
                } else if key.code == KeyCode::Enter {
                    state.phase = AgentBuildPhase::Building;
                    state.output_lines.clear();
                    state.scroll = 0;
                    app.pending_agent_build_start = Some((state.recipe_id, state.upgrade));
                    app.modal = Some(modal);
                } else {
                    app.modal = Some(modal);
                }
            }
            AgentBuildPhase::Building => {
                let ctrl_c =
                    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
                if is_cancel || ctrl_c {
                    app.cancel_agent_build = true;
                    state
                        .output_lines
                        .push("Cancelling podman build...".to_string());
                    app.modal = Some(modal);
                } else {
                    apply_text_viewer_scroll_key(&mut state.scroll, key);
                    app.modal = Some(modal);
                }
            }
            AgentBuildPhase::Failed(_) => {
                let plain_q = key.code == KeyCode::Char('q')
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT);
                let plain_r = key.code == KeyCode::Char('r')
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT);
                if is_cancel || plain_q {
                    app.open_agent_picker();
                } else if plain_r {
                    state.phase = AgentBuildPhase::Building;
                    state.output_lines.clear();
                    state.scroll = 0;
                    app.pending_agent_build_start = Some((state.recipe_id, state.upgrade));
                    app.modal = Some(modal);
                } else {
                    apply_text_viewer_scroll_key(&mut state.scroll, key);
                    app.modal = Some(modal);
                }
            }
        },
        ActiveModal::SandboxPicker { filter } => {
            if app.available_sandboxes.is_empty() {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
            if is_cancel {
                return None;
            }
            let count = app.available_sandboxes.len();
            if handle_picker_filter_key(app, key, filter, count, |app, idx| {
                app.available_sandboxes.get(idx).map(|s| {
                    let name = s.name.as_deref().unwrap_or("(none)");
                    let desc = s.description.as_deref().unwrap_or("");
                    match (s.driver, s.platform.as_deref()) {
                        (Some(driver), Some(platform)) => {
                            format!("{name} {} {platform} {desc}", driver.as_str())
                        }
                        (Some(driver), None) => format!("{name} {} {desc}", driver.as_str()),
                        (None, _) => format!("{name} {desc}"),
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
                            let _ =
                                env.store
                                    .attach_resume_meta(crate::sessions::ResumeMetaParams {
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
        ActiveModal::PermissionsPicker {
            rules,
            selected,
            notice,
        } => {
            if is_cancel || (key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::NONE)
            {
                return None;
            }
            let no_mods = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') if no_mods => {
                    *selected = selected.saturating_sub(1);
                    *notice = None;
                }
                KeyCode::Down | KeyCode::Char('j') if no_mods => {
                    if !rules.is_empty() {
                        *selected = (*selected + 1).min(rules.len() - 1);
                    }
                    *notice = None;
                }
                KeyCode::Home | KeyCode::Char('g') if no_mods => {
                    *selected = 0;
                    *notice = None;
                }
                KeyCode::End | KeyCode::Char('G') if no_mods => {
                    *selected = rules.len().saturating_sub(1);
                    *notice = None;
                }
                KeyCode::Char('d') | KeyCode::Delete if no_mods => {
                    match rules.get(*selected).cloned() {
                        Some(crate::tui::app::PermissionRuleEntry::Session {
                            one_based_index,
                            ..
                        }) => {
                            if let Some(policy) = runtime_mgr.active_mcp_policy() {
                                let removed = policy
                                    .write()
                                    .ok()
                                    .and_then(|mut g| g.remove_session_rule(one_based_index));
                                *rules = crate::tui::runner::keys_chat::snapshot_permission_rules(
                                    &runtime_mgr.sandbox_allow_commands,
                                    Some(&policy),
                                );
                                *selected = (*selected).min(rules.len().saturating_sub(1));
                                *notice = Some(match removed {
                                    Some(rule) => format!(
                                        "Revoked: {}",
                                        crate::sanitize::sanitize_single_line(&rule.describe())
                                    ),
                                    None => {
                                        format!("No session rule #{one_based_index} found.")
                                    }
                                });
                            } else {
                                *notice = Some("No active MCP server in this session.".to_string());
                            }
                        }
                        Some(crate::tui::app::PermissionRuleEntry::Configured { .. }) => {
                            *notice = Some(
                                "Configured sandbox-allow rules are read-only (edit devacprc)."
                                    .to_string(),
                            );
                        }
                        None => {}
                    }
                }
                KeyCode::Char('R') if no_mods => {
                    if let Some(policy) = runtime_mgr.active_mcp_policy() {
                        let removed = policy
                            .write()
                            .map(|mut g| g.clear_session_rules())
                            .unwrap_or(0);
                        *rules = crate::tui::runner::keys_chat::snapshot_permission_rules(
                            &runtime_mgr.sandbox_allow_commands,
                            Some(&policy),
                        );
                        *selected = (*selected).min(rules.len().saturating_sub(1));
                        *notice = Some(if removed == 0 {
                            "No session rules to clear.".to_string()
                        } else {
                            format!("Cleared {removed} session rule(s).")
                        });
                    } else {
                        *notice = Some("No active MCP server in this session.".to_string());
                    }
                }
                _ => {}
            }
            app.modal = Some(modal);
        }
        ActiveModal::RefsPicker { filter } => {
            // Informational popup: navigation is allowed, but there is no
            // selection action — Esc/Enter/q close it.
            if is_empty_modal_close_key(is_cancel, key.code) {
                return None;
            }
            if !app.ref_options.is_empty() {
                let count = app.ref_options.len();
                handle_picker_filter_key(app, key, filter, count, |app, idx| {
                    app.ref_options.get(idx).map(|r| r.name.clone())
                });
            }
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
                app.chord_matcher.reset();
                app.kill_buffer.break_chain();
                return None;
            }
            if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                app.chord_matcher.reset();
                app.kill_buffer.break_chain();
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
            let edit_opts = TextEditOptions {
                multiline: ed.focus == MemoryEditorField::Content,
                max_bytes: Some(MAX_CHAT_EDITOR_BYTES),
            };
            match app.chord_matcher.feed(key, BindContext::Chat, &app.keymap) {
                ChordFeedResult::Consumed => {
                    app.modal = Some(modal);
                    return None;
                }
                ChordFeedResult::Fired(seq) => {
                    if seq.single_id() == Some(CommandId::ExternalEditor) {
                        app.modal = Some(modal);
                        return Some(TerminalExternalAction::EditMemoryEditorContent);
                    }
                    if !seq.0.is_empty() && seq.0.iter().all(|c| c.id.is_text_edit()) {
                        let mut changed = false;
                        for call in &seq.0 {
                            if ed
                                .active_buffer_mut()
                                .apply_edit(&mut app.kill_buffer, call.id, edit_opts)
                                .changed
                            {
                                changed = true;
                            }
                        }
                        if changed {
                            ed.error = None;
                        }
                    }
                    app.modal = Some(modal);
                    return None;
                }
                ChordFeedResult::Passthrough => {
                    if app
                        .keymap
                        .matches_command(BindContext::Chat, key, CommandId::ExternalEditor)
                    {
                        app.modal = Some(modal);
                        return Some(TerminalExternalAction::EditMemoryEditorContent);
                    }
                }
            }
            if app
                .keymap
                .matches_command(BindContext::Chat, key, CommandId::HistoryPrev)
            {
                app.kill_buffer.break_chain();
                if ed.focus == MemoryEditorField::Content {
                    ed.content.move_up_line();
                } else if ed.focus != MemoryEditorField::Key {
                    ed.focus = ed.focus.prev();
                }
                app.modal = Some(modal);
                return None;
            }
            if app
                .keymap
                .matches_command(BindContext::Chat, key, CommandId::HistoryNext)
            {
                app.kill_buffer.break_chain();
                if ed.focus == MemoryEditorField::Content {
                    ed.content.move_down_line();
                } else {
                    ed.focus = ed.focus.next();
                }
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Tab => {
                    app.kill_buffer.break_chain();
                    ed.focus = ed.focus.next();
                }
                KeyCode::BackTab => {
                    app.kill_buffer.break_chain();
                    ed.focus = ed.focus.prev();
                }
                KeyCode::Enter => {
                    app.kill_buffer.break_chain();
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.insert_char('\n');
                        ed.error = None;
                    } else {
                        ed.focus = ed.focus.next();
                    }
                }
                KeyCode::Up => {
                    app.kill_buffer.break_chain();
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_up_line();
                    } else if ed.focus != MemoryEditorField::Key {
                        ed.focus = ed.focus.prev();
                    }
                }
                KeyCode::Down => {
                    app.kill_buffer.break_chain();
                    if ed.focus == MemoryEditorField::Content {
                        ed.content.move_down_line();
                    } else {
                        ed.focus = ed.focus.next();
                    }
                }
                _ => {
                    if handle_text_buffer_key_with_keymap(
                        ed.active_buffer_mut(),
                        key,
                        &app.keymap,
                        &mut app.kill_buffer,
                        edit_opts,
                    ) {
                        ed.error = None;
                    }
                }
            }
            app.modal = Some(modal);
        }
        ActiveModal::RewindPicker(state) => {
            if state.options.is_empty() {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }
            let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            if is_cancel || (plain && key.code == KeyCode::Char('q')) {
                return None;
            }
            if handle_list_nav(key.code, &mut state.selected, state.options.len()) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    state.action = match state.action {
                        crate::tui::app::RewindAction::FilesOnly => {
                            crate::tui::app::RewindAction::FilesAndTruncateChat
                        }
                        crate::tui::app::RewindAction::FilesAndTruncateChat => {
                            crate::tui::app::RewindAction::FilesOnly
                        }
                    };
                    app.modal = Some(modal);
                }
                KeyCode::Char('1') if plain => {
                    state.action = crate::tui::app::RewindAction::FilesOnly;
                    app.modal = Some(modal);
                }
                KeyCode::Char('2') if plain => {
                    state.action = crate::tui::app::RewindAction::FilesAndTruncateChat;
                    app.modal = Some(modal);
                }
                KeyCode::Char('f') if plain => {
                    state.force = !state.force;
                    state.error = None;
                    app.modal = Some(modal);
                }
                KeyCode::Enter if plain => {
                    let opt = state.options.get(state.selected).cloned()?;
                    match runtime_mgr
                        .rollback_to_checkpoint(opt.checkpoint_id, state.force)
                        .await
                    {
                        Ok(report) => {
                            runtime_mgr.sync_cockpit_status(app).await;
                            let mut excluded_count = 0usize;
                            if state.action == crate::tui::app::RewindAction::FilesAndTruncateChat {
                                let cutoff = app
                                    .items
                                    .iter()
                                    .rposition(|item| {
                                        matches!(
                                            item,
                                            ChatItem::UserMessage { ts: Some(ts), .. }
                                                if *ts <= opt.created_ts
                                        )
                                    })
                                    .map_or(0, |idx| idx + 1);
                                let persisted = logger.as_ref().is_some_and(|l| l.is_persisted());
                                let sid = app.devacp_session_id.clone();
                                for item in app.items.iter_mut().skip(cutoff) {
                                    if matches!(
                                        item,
                                        ChatItem::UserMessage {
                                            excluded: false,
                                            ..
                                        } | ChatItem::AssistantMessage {
                                            excluded: false,
                                            ..
                                        }
                                    ) {
                                        item.set_excluded(true);
                                        excluded_count += 1;
                                        if persisted
                                            && let (Some(session_id), Some(seq)) =
                                                (&sid, item.event_seq())
                                        {
                                            let _ =
                                                env.store.set_event_excluded(session_id, seq, true);
                                        }
                                    }
                                }
                                if excluded_count > 0 {
                                    app.needs_acp_rebuild = true;
                                    app.transcript_cache.invalidate_all();
                                }
                            }
                            let extra = if excluded_count > 0 {
                                format!(", {excluded_count} message(s) excluded from context")
                            } else {
                                String::new()
                            };
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Rewound to checkpoint #{}: {} restored, {} removed{extra}.",
                                report.checkpoint_id,
                                report.restored_files.len(),
                                report.removed_files.len()
                            )));
                        }
                        Err(crate::checkpoint::RollbackError::ExternalEditsDetected(paths)) => {
                            state.error = Some(format!(
                                "External edits detected ({}). Press 'f' to force overwrite, then Enter.",
                                paths.join(", ")
                            ));
                            app.modal = Some(modal);
                        }
                        Err(e) => {
                            state.error =
                                Some(crate::sanitize::sanitize_single_line(&e.to_string()));
                            app.modal = Some(modal);
                        }
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::DiffViewer(state) => {
            if is_cancel || (key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::NONE)
            {
                return None;
            }
            let no_mods = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            let file_count = state.files.len();
            match key.code {
                KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('n')
                    if no_mods && file_count > 0 =>
                {
                    state.selected_file = (state.selected_file + 1) % file_count;
                    state.scroll = 0;
                }
                KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('p')
                    if no_mods && file_count > 0 =>
                {
                    state.selected_file = (state.selected_file + file_count - 1) % file_count;
                    state.scroll = 0;
                }
                KeyCode::Char('r') if no_mods => {
                    let repo = app.repo.clone();
                    match tokio::task::spawn_blocking(move || {
                        crate::tui::editor::collect_git_diff_files(&repo)
                    })
                    .await
                    {
                        Ok(Ok((files, truncated))) => {
                            state.selected_file =
                                state.selected_file.min(files.len().saturating_sub(1));
                            state.files = files;
                            state.truncated = truncated;
                            state.scroll = 0;
                            state.error = None;
                        }
                        Ok(Err(e)) => {
                            state.error =
                                Some(crate::sanitize::sanitize_single_line(&e.to_string()));
                        }
                        Err(e) => {
                            state.error = Some(crate::sanitize::sanitize_single_line(&format!(
                                "Diff task failed: {e}"
                            )));
                        }
                    }
                }
                _ => {
                    apply_text_viewer_scroll_key(&mut state.scroll, key);
                }
            }
            app.modal = Some(modal);
        }
        ActiveModal::Help => {
            let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            if app.help_search.editing {
                if is_cancel {
                    app.kill_buffer.break_chain();
                    app.help_search.reset();
                    app.modal = Some(modal);
                    return None;
                }
                match key.code {
                    KeyCode::Enter if plain => {
                        app.kill_buffer.break_chain();
                        app.help_search.editing = false;
                        if !app.help_search.has_active_query() {
                            app.help_search.reset();
                        }
                    }
                    KeyCode::Down if plain => {
                        app.kill_buffer.break_chain();
                        app.step_help_search_match(true);
                    }
                    KeyCode::Up if plain => {
                        app.kill_buffer.break_chain();
                        app.step_help_search_match(false);
                    }
                    KeyCode::PageDown => {
                        app.help_scroll.offset = app.help_scroll.offset.saturating_add(10);
                        app.help_search.scroll_to_match = false;
                    }
                    KeyCode::PageUp => {
                        app.help_scroll.offset = app.help_scroll.offset.saturating_sub(10);
                        app.help_search.scroll_to_match = false;
                    }
                    KeyCode::Backspace if plain && app.help_search.input.text.is_empty() => {
                        app.kill_buffer.break_chain();
                        app.help_search.reset();
                    }
                    _ => {
                        let changed = handle_text_buffer_key_with_keymap(
                            &mut app.help_search.input,
                            key,
                            &app.keymap,
                            &mut app.kill_buffer,
                            TextEditOptions {
                                multiline: false,
                                max_bytes: Some(MAX_CHAT_EDITOR_BYTES),
                            },
                        );
                        if changed {
                            app.refresh_help_search_matches(true);
                        }
                    }
                }
                app.modal = Some(modal);
                return None;
            }
            if key.code == KeyCode::Char('/') && plain {
                app.kill_buffer.break_chain();
                app.help_search.start_editing();
                app.modal = Some(modal);
                return None;
            }
            if is_cancel {
                if app.help_search.has_active_query() {
                    app.help_search.reset();
                    app.modal = Some(modal);
                } else {
                    app.help_search.reset();
                }
                return None;
            }
            if app
                .keymap
                .matches_command(BindContext::Global, key, CommandId::Help)
                || matches!(key.code, KeyCode::Enter | KeyCode::Char('q'))
            {
                app.help_search.reset();
                return None;
            }
            if key.code == KeyCode::Char('n')
                && key.modifiers == KeyModifiers::NONE
                && app.help_search.has_active_query()
            {
                app.step_help_search_match(true);
                app.modal = Some(modal);
                return None;
            }
            if key.code == KeyCode::Char('N') && plain && app.help_search.has_active_query() {
                app.step_help_search_match(false);
                app.modal = Some(modal);
                return None;
            }
            if matches!(
                key.code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Char('j' | 'k' | 'g' | 'G')
            ) {
                app.help_search.scroll_to_match = false;
            }
            apply_text_viewer_scroll_key(&mut app.help_scroll.offset, key);
            app.modal = Some(modal);
        }
        ActiveModal::ErrorDialog {
            summary,
            details,
            scroll,
            ..
        } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            if key.code == KeyCode::Char('y') && key.modifiers == KeyModifiers::NONE {
                let text = if details.is_empty() {
                    summary.clone()
                } else {
                    format!("{summary}\n\n{details}")
                };
                crate::tui::runner::keys_chat::copy_text_and_notify(
                    app,
                    text,
                    "error details",
                    runtime_mgr.clipboard_command.clone(),
                )
                .await;
                app.modal = Some(modal);
                return None;
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::DetailViewer { body, scroll, .. } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            if key.code == KeyCode::Char('y') && key.modifiers == KeyModifiers::NONE {
                let text = body.clone();
                crate::tui::runner::keys_chat::copy_text_and_notify(
                    app,
                    text,
                    "details",
                    runtime_mgr.clipboard_command.clone(),
                )
                .await;
                app.modal = Some(modal);
                return None;
            }
            if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::NONE {
                match crate::tui::markdown::extract_last_code_block(body) {
                    Some(code) => {
                        crate::tui::runner::keys_chat::copy_text_and_notify(
                            app,
                            code,
                            "code block",
                            runtime_mgr.clipboard_command.clone(),
                        )
                        .await;
                    }
                    None => {
                        app.items.push(ChatItem::SystemNotice(
                            "No code block found in details.".to_string(),
                        ));
                    }
                }
                app.modal = Some(modal);
                return None;
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::ContextViewer { scroll } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::NONE {
                crate::tui::runner::actions::trigger_quota_refresh_if_supported(app, runtime_mgr);
                app.modal = Some(modal);
                return None;
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::PlanViewer {
            selected_plan,
            scroll,
        } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            let no_mods = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            let plan_count = app.plans.len();
            if plan_count > 0 && *selected_plan >= plan_count {
                *selected_plan = plan_count - 1;
            }
            match key.code {
                KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') if no_mods && plan_count > 0 => {
                    *selected_plan = (*selected_plan + 1) % plan_count;
                    *scroll = 0;
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h')
                    if no_mods && plan_count > 0 =>
                {
                    *selected_plan = (*selected_plan + plan_count - 1) % plan_count;
                    *scroll = 0;
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::Char(c) if no_mods && c.is_ascii_digit() && c != '0' => {
                    let idx = (c as usize) - ('1' as usize);
                    if idx < plan_count {
                        *selected_plan = idx;
                        *scroll = 0;
                    }
                    app.modal = Some(modal);
                    return None;
                }
                KeyCode::Char('y') if key.modifiers == KeyModifiers::NONE => {
                    if let Some(text) = app.plans.get(*selected_plan).map(|p| p.copyable_text()) {
                        crate::tui::runner::keys_chat::copy_text_and_notify(
                            app,
                            text,
                            "plan",
                            runtime_mgr.clipboard_command.clone(),
                        )
                        .await;
                    }
                    app.modal = Some(modal);
                    return None;
                }
                _ => {}
            }
            apply_text_viewer_scroll_key(scroll, key);
            app.modal = Some(modal);
        }
        ActiveModal::SandboxError {
            name,
            message,
            scroll,
        } => {
            if is_cancel || matches!(key.code, KeyCode::Enter | KeyCode::Char('q')) {
                return None;
            }
            if key.code == KeyCode::Char('y') && key.modifiers == KeyModifiers::NONE {
                let text = message.clone();
                crate::tui::runner::keys_chat::copy_text_and_notify(
                    app,
                    text,
                    "sandbox error",
                    runtime_mgr.clipboard_command.clone(),
                )
                .await;
                app.modal = Some(modal);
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
            ..
        } => {
            let plain_char = |ch: char| {
                key.code == KeyCode::Char(ch)
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT)
            };

            if in_progress.is_none() && methods.is_empty() && !*has_terminal_login {
                if !is_empty_modal_close_key(is_cancel, key.code) {
                    app.modal = Some(modal);
                }
                return None;
            }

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
                if let Some(preset) = runtime_mgr.active_preset() {
                    let action = TerminalExternalAction::AgentLogin {
                        agent_label: runtime_mgr.agent_label.clone(),
                        preset: Box::new(preset.clone()),
                    };
                    app.modal = Some(modal);
                    return Some(action);
                }
                *error = Some("No active agent selected.".to_string());
                app.modal = Some(modal);
                return None;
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
                    if *has_terminal_login && let Some(preset) = runtime_mgr.active_preset() {
                        let action = TerminalExternalAction::AgentLogin {
                            agent_label: runtime_mgr.agent_label.clone(),
                            preset: Box::new(preset.clone()),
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

fn try_submit_elicitation_form(app: &mut AppState, state: &mut ElicitationModalState) -> bool {
    match state.build_form_content() {
        Ok(content) => {
            state.submit_outcome(ElicitationOutcome::Accept {
                content: Some(content),
            });
            app.push_notice("Submitted elicitation response.".to_string());
            false
        }
        Err((field_idx, msg)) => {
            if let ElicitationModalKind::Form(form) = &mut state.kind {
                form.focus = FormFocus::Field(field_idx);
            }
            state.error = Some(msg);
            true
        }
    }
}

fn apply_elicitation_action(
    app: &mut AppState,
    state: &mut ElicitationModalState,
    action: ElicitationAction,
) -> bool {
    match action {
        ElicitationAction::Accept => match &state.kind {
            ElicitationModalKind::Form(_) => try_submit_elicitation_form(app, state),
            ElicitationModalKind::Url(url_state) => {
                let id = url_state.elicitation_id.clone();
                app.record_accepted_url_elicitation(id);
                state.submit_outcome(ElicitationOutcome::Accept { content: None });
                app.push_notice("Accepted external URL request.".to_string());
                false
            }
        },
        ElicitationAction::Decline => {
            let notice = match &state.kind {
                ElicitationModalKind::Form(_) => "Declined elicitation request.",
                ElicitationModalKind::Url(_) => "Declined external URL request.",
            };
            state.submit_outcome(ElicitationOutcome::Decline);
            app.push_notice(notice.to_string());
            false
        }
        ElicitationAction::Cancel => {
            state.submit_outcome(ElicitationOutcome::Cancel);
            app.push_notice("Elicitation cancelled.".to_string());
            false
        }
    }
}

async fn handle_elicitation_modal_key(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    state: &mut ElicitationModalState,
    key: KeyEvent,
    is_cancel: bool,
) -> bool {
    if is_cancel {
        return apply_elicitation_action(app, state, ElicitationAction::Cancel);
    }

    let plain_char = |ch: char| {
        key.code == KeyCode::Char(ch)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
    };

    if matches!(&state.kind, ElicitationModalKind::Url(_)) {
        if plain_char('c') {
            let url = match &state.kind {
                ElicitationModalKind::Url(u) => u.url.clone(),
                ElicitationModalKind::Form(_) => return true,
            };
            crate::tui::runner::keys_chat::copy_text_and_notify(
                app,
                url,
                "elicitation URL",
                runtime_mgr.clipboard_command.clone(),
            )
            .await;
            if let ElicitationModalKind::Url(u) = &mut state.kind {
                u.copied = true;
            }
            return true;
        }
        if plain_char('y') || plain_char('a') {
            return apply_elicitation_action(app, state, ElicitationAction::Accept);
        }
        if plain_char('n') || plain_char('d') {
            return apply_elicitation_action(app, state, ElicitationAction::Decline);
        }
        match key.code {
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                if let ElicitationModalKind::Url(u) = &mut state.kind {
                    u.selected_action = u.selected_action.prev();
                }
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                if let ElicitationModalKind::Url(u) = &mut state.kind {
                    u.selected_action = u.selected_action.next();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => state.scroll = state.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => state.scroll = state.scroll.saturating_add(1),
            KeyCode::PageUp => state.scroll = state.scroll.saturating_sub(8),
            KeyCode::PageDown => state.scroll = state.scroll.saturating_add(8),
            KeyCode::Enter | KeyCode::Char(' ') => {
                let action = match &state.kind {
                    ElicitationModalKind::Url(u) => u.selected_action,
                    ElicitationModalKind::Form(_) => return true,
                };
                return apply_elicitation_action(app, state, action);
            }
            _ => {}
        }
        return true;
    }

    if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return try_submit_elicitation_form(app, state);
    }
    match key.code {
        KeyCode::Tab => {
            state.focus_next();
            return true;
        }
        KeyCode::BackTab => {
            state.focus_prev();
            return true;
        }
        _ => {}
    }

    let focus = match &state.kind {
        ElicitationModalKind::Form(form) => form.focus,
        ElicitationModalKind::Url(_) => return true,
    };

    match focus {
        FormFocus::Action(action) => {
            if plain_char('a') || plain_char('y') {
                return apply_elicitation_action(app, state, ElicitationAction::Accept);
            }
            if plain_char('d') || plain_char('n') {
                return apply_elicitation_action(app, state, ElicitationAction::Decline);
            }
            match key.code {
                KeyCode::Left | KeyCode::Char('h') => {
                    if let ElicitationModalKind::Form(form) = &mut state.kind {
                        form.focus = FormFocus::Action(action.prev());
                    }
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let ElicitationModalKind::Form(form) = &mut state.kind {
                        form.focus = FormFocus::Action(action.next());
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if let ElicitationModalKind::Form(form) = &mut state.kind
                        && !form.fields.is_empty()
                    {
                        form.focus = FormFocus::Field(form.fields.len() - 1);
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    return apply_elicitation_action(app, state, action);
                }
                _ => {}
            }
        }
        FormFocus::Field(idx) => {
            let (field_required, option_count) = match &state.req.mode {
                ElicitationMode::Form { fields } => match fields.get(idx) {
                    Some(f) => {
                        let count = match &f.kind {
                            ElicitationFieldKind::SingleSelect { options, .. }
                            | ElicitationFieldKind::MultiSelect { options, .. } => options.len(),
                            _ => 0,
                        };
                        (f.required, count)
                    }
                    None => return true,
                },
                ElicitationMode::Url { .. } => return true,
            };

            let mut move_dir: i8 = 0;
            let mut cleared_error = false;
            if let ElicitationModalKind::Form(form) = &mut state.kind
                && let Some(input) = form.fields.get_mut(idx)
            {
                match input {
                    FormFieldInput::Text(buf) => match key.code {
                        KeyCode::Up => {
                            app.kill_buffer.break_chain();
                            move_dir = -1;
                        }
                        KeyCode::Down | KeyCode::Enter => {
                            app.kill_buffer.break_chain();
                            move_dir = 1;
                        }
                        _ => {
                            if handle_text_buffer_key_with_keymap(
                                buf,
                                key,
                                &app.keymap,
                                &mut app.kill_buffer,
                                TextEditOptions {
                                    multiline: false,
                                    max_bytes: Some(MAX_ELICITATION_STRING_VALUE_BYTES),
                                },
                            ) {
                                cleared_error = true;
                            }
                        }
                    },
                    FormFieldInput::Boolean(val) => match key.code {
                        KeyCode::Char(' ') | KeyCode::Enter | KeyCode::Left | KeyCode::Right => {
                            *val = !*val;
                            cleared_error = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => move_dir = -1,
                        KeyCode::Down | KeyCode::Char('j') => move_dir = 1,
                        _ => {}
                    },
                    FormFieldInput::SingleSelect { selected } => match key.code {
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ')
                            if option_count > 0 =>
                        {
                            *selected = match *selected {
                                None => Some(0),
                                Some(i) if i + 1 < option_count => Some(i + 1),
                                Some(_) if !field_required => None,
                                Some(_) => Some(0),
                            };
                            cleared_error = true;
                        }
                        KeyCode::Left | KeyCode::Char('h') if option_count > 0 => {
                            *selected = match *selected {
                                None => Some(option_count - 1),
                                Some(0) if !field_required => None,
                                Some(0) => Some(option_count - 1),
                                Some(i) => Some(i - 1),
                            };
                            cleared_error = true;
                        }
                        KeyCode::Backspace | KeyCode::Delete if !field_required => {
                            *selected = None;
                            cleared_error = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => move_dir = -1,
                        KeyCode::Down | KeyCode::Char('j') | KeyCode::Enter => move_dir = 1,
                        _ => {}
                    },
                    FormFieldInput::MultiSelect { checked, cursor } => match key.code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            if *cursor > 0 {
                                *cursor -= 1;
                            } else {
                                move_dir = -1;
                            }
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if *cursor + 1 < checked.len() {
                                *cursor += 1;
                            } else {
                                move_dir = 1;
                            }
                        }
                        KeyCode::Left | KeyCode::Char('h') => {
                            *cursor = cursor.saturating_sub(1);
                        }
                        KeyCode::Right | KeyCode::Char('l') => {
                            if !checked.is_empty() {
                                *cursor = (*cursor + 1).min(checked.len() - 1);
                            }
                        }
                        KeyCode::Char(' ') | KeyCode::Enter => {
                            if let Some(flag) = checked.get_mut(*cursor) {
                                *flag = !*flag;
                                cleared_error = true;
                            }
                        }
                        _ => {}
                    },
                }
            }
            if cleared_error {
                state.error = None;
            }
            if move_dir < 0 {
                if idx > 0 {
                    state.focus_prev();
                }
            } else if move_dir > 0 {
                state.focus_next();
            }
        }
    }
    true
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

/// Keys that dismiss an empty informational/picker modal.
fn is_empty_modal_close_key(is_cancel: bool, code: KeyCode) -> bool {
    is_cancel || matches!(code, KeyCode::Enter | KeyCode::Char('q'))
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

/// Ensure a recipe-backed preset is persisted (or loaded from an existing
/// user-owned `agents/<id>-<runtime>.rc` override) and registered in
/// `runtime_mgr`. Also updates `config_path` / `sourced_globs` if a starter
/// `devacprc` was just created so subsequent saves in the same session reuse it.
pub(crate) fn ensure_recipe_preset_registered(
    recipe: &'static AgentRecipe,
    runtime: AgentRuntime,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
) -> String {
    let fallback_name = recipe.preset_name(runtime);
    if runtime_mgr.presets.contains_key(&fallback_name) {
        return fallback_name;
    }
    match load_or_persist_recipe_preset(
        recipe,
        runtime,
        &runtime_mgr.container_build,
        PersistTarget {
            config_path: runtime_mgr.config_path.as_deref(),
            sourced_globs: &runtime_mgr.sourced_globs,
        },
    ) {
        Ok((preset_name, preset, outcome)) => {
            if let PersistOutcome::CreatedFile(ref p) = outcome
                && let Some(cfg_dir) = p.parent().and_then(|d| d.parent())
            {
                let starter = cfg_dir.join("devacprc");
                if runtime_mgr.config_path.is_none() && starter.is_file() {
                    runtime_mgr.config_path = Some(starter);
                    runtime_mgr
                        .sourced_globs
                        .push((cfg_dir.join("agents"), "*.rc".to_string()));
                }
            }
            let notice = match outcome {
                PersistOutcome::LoadedExisting(p) => {
                    format!(
                        "Loaded existing preset '{preset_name}' from {}.",
                        p.display()
                    )
                }
                PersistOutcome::CreatedFile(p) => {
                    format!("Saved preset '{preset_name}' to {}.", p.display())
                }
                PersistOutcome::AppendedToConfig(p) => {
                    format!("Appended preset '{preset_name}' to {}.", p.display())
                }
            };
            runtime_mgr.presets.insert(preset_name.clone(), preset);
            app.available_agents = crate::tui::runner::actions::agent_options_from_catalog(
                &runtime_mgr.presets,
                &runtime_mgr.container_build,
                runtime_mgr.probe_snapshot.as_ref(),
            );
            app.push_notice(notice);
            preset_name
        }
        Err(err) => {
            let preset = recipe.to_preset(runtime, &runtime_mgr.container_build);
            runtime_mgr.presets.insert(fallback_name.clone(), preset);
            app.available_agents = crate::tui::runner::actions::agent_options_from_catalog(
                &runtime_mgr.presets,
                &runtime_mgr.container_build,
                runtime_mgr.probe_snapshot.as_ref(),
            );
            app.push_notice(format!(
                "Using '{fallback_name}' for this session (could not persist config: {err})."
            ));
            fallback_name
        }
    }
}

async fn activate_agent_picker_entry(
    agent: &crate::tui::app::AgentOption,
    force_upgrade: bool,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    let podman_installed = runtime_mgr
        .probe_snapshot
        .as_ref()
        .map(|s| s.podman_installed)
        .unwrap_or_else(|| find_in_path("podman").is_some());

    if agent.runtime == AgentRuntime::Podman
        && (force_upgrade || agent.status == AgentAvailability::Missing)
    {
        if let Some(rid) = agent.recipe_id
            && let Some(recipe) = AgentRecipe::find(rid)
        {
            if !podman_installed {
                app.modal = Some(ActiveModal::DetailViewer {
                    title: format!(" Podman Not Found ({}) ", agent.name),
                    subtitle: "Install podman or run this agent on the host".to_string(),
                    body: format!(
                        "`podman` was not found in $PATH, so '{}' cannot be built automatically.\n\n\
                         Install podman with your system package manager, or install '{}' manually on the host:\n\n  {}",
                        recipe.image_name(&runtime_mgr.container_build),
                        recipe.id,
                        recipe.host_install_hint()
                    ),
                    scroll: 0,
                });
                return;
            }
            let config_dir = runtime_mgr.config_path.as_deref().and_then(|p| p.parent());
            let source_label =
                resolve_containerfile(recipe, &runtime_mgr.container_build, config_dir)
                    .map(|r| r.source.display_label())
                    .unwrap_or_else(|e| format!("invalid config: {e}"));
            app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
                recipe_id: recipe.id,
                preset_name: agent.name.clone(),
                image: recipe.image_name(&runtime_mgr.container_build),
                containerfile_source: source_label,
                upgrade: force_upgrade,
                phase: AgentBuildPhase::Confirm,
                log_path: build_log_path(recipe.id),
                output_lines: Vec::new(),
                scroll: 0,
            }));
            return;
        }
        app.modal = Some(ActiveModal::DetailViewer {
            title: format!(" Missing Container Image ({}) ", agent.name),
            subtitle: "Custom Podman preset".to_string(),
            body: format!(
                "The Podman image for '{}' ({}) is not present locally and has no built-in recipe.",
                agent.name, agent.command_summary
            ),
            scroll: 0,
        });
        return;
    }

    if agent.runtime == AgentRuntime::Ollama && agent.status == AgentAvailability::Missing {
        app.modal = Some(ActiveModal::DetailViewer {
            title: format!(" Ollama Provider Missing ({}) ", agent.name),
            subtitle: "devacp-provider-ollama not found".to_string(),
            body: format!(
                "The native Ollama ACP provider binary `{}` was not found next to `devacp` or in $PATH.\n\n\
                 Rebuild with the default `provider-ollama` feature enabled:\n\n  cargo build --release --features provider-ollama\n\n\
                 Or set `set command = \"/path/to/devacp-provider-ollama\"` in the preset.",
                crate::acp::launcher::OLLAMA_PROVIDER_BIN
            ),
            scroll: 0,
        });
        return;
    }

    if agent.runtime == AgentRuntime::Host && agent.status == AgentAvailability::Missing {
        let body = if let Some(rid) = agent.recipe_id
            && let Some(recipe) = AgentRecipe::find(rid)
        {
            format!(
                "Agent '{}' (`{}`) was not found in $PATH.\n\n\
                 To install it manually on the host, run:\n\n  {}\n\n\
                 Alternatively, select '{}-podman' in the Agent Picker to build and run it inside an isolated Podman container automatically.",
                agent.name,
                recipe.bin,
                recipe.host_install_hint(),
                recipe.id
            )
        } else {
            format!(
                "Host command '{}' for preset '{}' was not found in $PATH.",
                agent.command_summary, agent.name
            )
        };
        app.modal = Some(ActiveModal::DetailViewer {
            title: format!(" Host Installation Required ({}) ", agent.name),
            subtitle: "Missing executable in $PATH".to_string(),
            body,
            scroll: 0,
        });
        return;
    }

    let target_name = if !agent.configured
        && let Some(rid) = agent.recipe_id
        && let Some(recipe) = AgentRecipe::find(rid)
    {
        ensure_recipe_preset_registered(recipe, agent.runtime, app, runtime_mgr)
    } else {
        agent.name.clone()
    };

    crate::tui::runner::events::switch_agent_preset(&target_name, app, runtime_mgr, logger, env)
        .await;
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_keys_modal.rs"]
mod tests;
