// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::AcpEvent;
use crate::config::SessionsConfig;
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::sessions::{SessionLogger, SessionRecord, SessionStore, unix_now};
use crate::tui::app::{ActiveModal, AppState, ChatItem};
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::runtime::{RuntimeManager, RuntimeState};
use crate::util::truncate_chars;

/// Persist any transcript items that have not been logged yet.
pub(crate) fn flush_unlogged_items(app: &mut AppState, logger: &mut Option<SessionLogger>) {
    let Some(log) = logger.as_mut() else {
        app.flushed_item_count = app.items.len();
        return;
    };
    let start = app.flushed_item_count.min(app.items.len());
    let ts = unix_now();
    for item in &mut app.items[start..] {
        let rec = match item {
            ChatItem::UserMessage { text, .. } => Some(SessionRecord::UserMessage {
                ts,
                text: text.clone(),
            }),
            ChatItem::AssistantMessage { text, .. } => Some(SessionRecord::AssistantMessage {
                ts,
                text: text.clone(),
            }),
            ChatItem::ThoughtBlock { text, .. } => Some(SessionRecord::Thought {
                ts,
                text: text.clone(),
            }),
            ChatItem::ToolCallBlock {
                id,
                title,
                kind,
                status,
                input_preview,
                output_preview,
                seq: _,
            } => Some(SessionRecord::ToolCall {
                ts,
                id: id.clone(),
                title: title.clone(),
                kind: kind.clone(),
                status: status.clone(),
                input: input_preview.clone(),
                output: output_preview.clone(),
            }),
            ChatItem::PlanBlock(_) | ChatItem::SystemNotice(_) => None,
        };
        if let Some(r) = rec
            && let Ok(Some(seq)) = log.append(&r)
        {
            item.set_event_seq(seq);
        }
    }
    app.flushed_item_count = app.items.len();
}

/// Apply a single ACP event to the application state.
pub(crate) fn handle_acp_event(app: &mut AppState, ev: AcpEvent, logger: &mut Option<SessionLogger>) {
    match ev {
        AcpEvent::SessionUpdate(upd) => {
            let prev_title = app.session_title.clone();
            app.apply_session_update(upd);
            if app.session_title != prev_title
                && let Some(title) = &app.session_title
                && let Some(log) = logger.as_mut()
            {
                let _ = log.update_title(title);
            }
        }
        AcpEvent::PermissionRequest { mut req, reply } => {
            req.tool_call.title = req.tool_call.title.as_deref().map(sanitize_single_line);
            req.tool_call.kind = req.tool_call.kind.as_deref().map(sanitize_single_line);
            for opt in &mut req.options {
                opt.name = sanitize_single_line(&opt.name);
            }
            app.modal = Some(ActiveModal::Permission {
                req,
                reply: Some(reply),
                selected: 0,
            });
        }
        AcpEvent::PromptFinished(res) => {
            app.apply_prompt_finished(res);
            flush_unlogged_items(app, logger);
        }
        AcpEvent::StderrLine(line) => {
            let clean = sanitize_single_line(&line);
            if clean.to_lowercase().contains("error") || clean.to_lowercase().contains("fatal") {
                app.items
                    .push(ChatItem::SystemNotice(format!("[agent stderr] {clean}")));
            }
        }
        AcpEvent::AgentExited => {
            app.is_generating = false;
            flush_unlogged_items(app, logger);
            app.items
                .push(ChatItem::SystemNotice("ACP agent process exited.".to_string()));
        }
    }
}

/// Handle a boot message from a spawned repo runtime task.
pub(crate) async fn handle_runtime_boot_msg(
    msg: crate::tui::runner::runtime::RuntimeBootMsg,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) {
    let is_current = matches!(
        &runtime_mgr.state,
        RuntimeState::Connecting { generation, .. } if *generation == msg.generation
    );
    if !is_current {
        if let Ok(stale) = msg.result {
            stale.shutdown().await;
        }
        return;
    }

    match msg.result {
        Err(err_msg) => {
            runtime_mgr.state = RuntimeState::Error {
                repo_root: msg.repo_root,
                message: err_msg.clone(),
            };
            runtime_mgr.pending_action = None;
            app.agent_status = format!("error: {}", truncate_chars(&err_msg, 36));
            app.index.status_flash = Some(format!("Agent startup failed: {err_msg}"));
            app.items
                .push(ChatItem::SystemNotice(format!("Failed to start ACP agent: {err_msg}")));
        }
        Ok(rt) => {
            runtime_mgr.state = RuntimeState::Ready(Box::new(rt));
            app.agent_status = "ready".to_string();
            app.index.status_flash = None;
            if let Some(action) = runtime_mgr.pending_action.take() {
                crate::tui::runner::actions::run_pending_chat_action(
                    action,
                    app,
                    runtime_mgr,
                    store,
                    logger,
                    sess_cfg,
                    initial_mode,
                )
                .await;
            }
        }
    }
}

/// Resolve the target repository context for starting a new session.
pub(crate) fn resolve_target_repo_for_new(app: &AppState) -> Option<RepoContext> {
    use crate::tui::index::IndexMode;
    if let Some(ref filter) = app.index.active_repo_filter
        && let Ok(ctx) = RepoContext::discover(Some(filter.as_path()))
    {
        return Some(ctx);
    }
    if app.index.mode == IndexMode::Memories
        && let Some(mem) = app.index.selected_memory()
        && let Ok(ctx) = RepoContext::discover(Some(std::path::PathBuf::from(&mem.repo_root).as_path()))
    {
        return Some(ctx);
    }
    if let Some(sel) = app.index.selected_session()
        && let Ok(ctx) = RepoContext::discover(Some(std::path::PathBuf::from(&sel.repo_root).as_path()))
    {
        return Some(ctx);
    }
    app.cwd_repo.clone()
}

/// Switch the active folder and reconnect the runtime.
pub(crate) async fn switch_folder_and_runtime(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    folder_idx: usize,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
) {
    match app.index.select_folder(folder_idx, store) {
        Ok(Some(repo_path)) => match RepoContext::discover(Some(&repo_path)) {
            Ok(repo_ctx) => {
                runtime_mgr
                    .ensure_repo_connected(
                        repo_ctx,
                        app,
                        logger,
                        sess_cfg.delete_agent_session_on_exit,
                    )
                    .await;
            }
            Err(_) => {
                runtime_mgr
                    .close_active_session_and_shutdown(
                        app,
                        logger,
                        sess_cfg.delete_agent_session_on_exit,
                    )
                    .await;
                app.agent_status = "missing-repo".to_string();
                app.index.status_flash = Some(format!(
                    "Repository '{}' missing on disk (read-only archive).",
                    repo_path.display()
                ));
            }
        },
        Ok(None) => {
            runtime_mgr
                .close_active_session_and_shutdown(
                    app,
                    logger,
                    sess_cfg.delete_agent_session_on_exit,
                )
                .await;
        }
        Err(e) => {
            app.index.status_flash = Some(format!("Failed to switch folder: {e}"));
        }
    }
}

/// Report an agent-switch message to the user.
pub(crate) fn report_agent_switch_msg(app: &mut AppState, msg: String) {
    use crate::tui::index::AppView;
    if app.view == AppView::Index {
        app.index.status_flash = Some(msg);
    } else {
        app.items.push(ChatItem::SystemNotice(msg));
    }
}

/// Switch the active agent preset, reconnecting the runtime as needed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn switch_agent_preset(
    target_name: &str,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    _initial_mode: Option<&str>,
) {
    use crate::tui::index::AppView;
    let target = target_name.trim();
    let Some(new_preset) = runtime_mgr.presets.get(target).cloned() else {
        let available: Vec<&str> = runtime_mgr.presets.keys().map(String::as_str).collect();
        report_agent_switch_msg(
            app,
            format!(
                "Unknown agent preset '{}'. Available: {}",
                sanitize_single_line(target),
                available.join(", ")
            ),
        );
        return;
    };

    if target == runtime_mgr.agent_label {
        report_agent_switch_msg(app, format!("Already using agent '{target}'."));
        return;
    }

    if app.view == AppView::Chat && app.is_generating {
        report_agent_switch_msg(
            app,
            "Wait for generation to finish or cancel before switching agent.".to_string(),
        );
        return;
    }

    if app.view == AppView::Index {
        let active_repo = runtime_mgr
            .current_runtime_repo_root()
            .and_then(|root| RepoContext::discover(Some(&root)).ok());
        runtime_mgr
            .close_active_session_and_shutdown(
                app,
                logger,
                sess_cfg.delete_agent_session_on_exit,
            )
            .await;
        crate::tui::runner::actions::apply_agent_selection(target, new_preset, app, runtime_mgr);
        app.items.clear();
        app.transcript_cache.invalidate_all();
        app.devacp_session_id = None;
        app.session_title = None;
        app.active_parent_session_id = None;
        app.pending_replay_context = None;
        app.needs_acp_rebuild = false;
        app.flushed_item_count = 0;

        if let Some(repo) = active_repo {
            runtime_mgr
                .ensure_repo_connected(
                    repo,
                    app,
                    logger,
                    sess_cfg.delete_agent_session_on_exit,
                )
                .await;
        }
        app.index.status_flash = Some(format!("Switched agent to '{target}'."));
        return;
    }

    if app.read_only {
        crate::tui::runner::actions::apply_agent_selection(target, new_preset, app, runtime_mgr);
        app.items.push(ChatItem::SystemNotice(format!(
            "Switched active agent to '{target}' (session is read-only)."
        )));
        return;
    }

    flush_unlogged_items(app, logger);
    let was_persisted = app
        .devacp_session_id
        .as_deref()
        .is_some_and(|sid| store.session_exists(sid));
    let deferred_tags = logger
        .as_ref()
        .map(|l| l.pending_tags().to_vec())
        .unwrap_or_default();
    let repo = app.repo.clone();

    runtime_mgr
        .close_active_session_and_shutdown(app, logger, sess_cfg.delete_agent_session_on_exit)
        .await;
    crate::tui::runner::actions::apply_agent_selection(target, new_preset, app, runtime_mgr);
    app.items.push(ChatItem::SystemNotice(format!(
        "Switching ACP agent to '{target}'..."
    )));
    app.flushed_item_count = app.items.len();

    runtime_mgr.pending_action = Some(PendingChatAction::ContinueCurrentSession {
        was_persisted,
        deferred_tags,
    });
    runtime_mgr
        .ensure_repo_connected(repo, app, logger, sess_cfg.delete_agent_session_on_exit)
        .await;
}