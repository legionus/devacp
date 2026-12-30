// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::AcpEvent;
use crate::config::{SessionsConfig, match_project_in};
use crate::repo::RepoContext;
use crate::sandbox::{SandboxConfig, SandboxDriverKind};
use crate::sanitize::sanitize_single_line;
use crate::sessions::{
    SessionLogger, SessionRecord, SessionStore, build_sandbox_changed_notice, unix_now,
};
use crate::tui::app::{ActiveModal, AppState, ChatItem};
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::runtime::{RuntimeManager, RuntimeState};
use crate::util::truncate_chars;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Persist any transcript items that have not been logged yet.
pub(crate) fn flush_unlogged_items(app: &mut AppState, logger: &mut Option<SessionLogger>) {
    let Some(log) = logger.as_mut() else {
        app.flushed_item_count = app.items.len();
        return;
    };
    let start = app.flushed_item_count.min(app.items.len());
    let ts = unix_now();
    for item in app.items.iter_mut().skip(start) {
        let rec = match item {
            ChatItem::UserMessage {
                ts: msg_ts, text, ..
            } => Some(SessionRecord::UserMessage {
                ts: msg_ts.unwrap_or(ts),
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
                display,
                job_id: _,
                location: _,
                mime_type: _,
                seq: _,
            } => Some(SessionRecord::ToolCall {
                ts,
                id: id.clone(),
                title: title.clone(),
                kind: kind.clone(),
                status: status.clone(),
                input: input_preview.clone(),
                output: output_preview.clone(),
                display: display.as_deref().cloned(),
            }),
            ChatItem::SystemNotice(_) => None,
        };
        if let Some(r) = rec
            && let Ok(Some(seq)) = log.append(&r)
        {
            item.set_event_seq(seq);
        }
    }
    app.flushed_item_count = app.items.len();
}

/// Number of transcript items to page in per lazy-load step.
const WINDOW_PAGE_SIZE: usize = 100;

/// Lazily load older transcript items into the in-memory window when the user
/// scrolls above the currently resident history. No-op when the full transcript
/// is already resident (`window_start_seq == None`) or no session is attached.
///
/// Returns `true` when older items were prepended (the caller must keep the
/// viewport anchored; the render cache is invalidated here because all item
/// indices shift).
pub(crate) fn load_older_window(app: &mut AppState, store: &SessionStore) -> bool {
    let Some(session_id) = app.devacp_session_id.as_deref() else {
        return false;
    };
    // Only page when the viewport is at (or near) the top of the window.
    if app.scroll_offset > WINDOW_PAGE_SIZE {
        return false;
    }
    // Only page when a window boundary is explicitly recorded.
    let Some(before_seq) = app.window_start_seq else {
        return false;
    };
    let older = match store.load_session_window(session_id, Some(before_seq), WINDOW_PAGE_SIZE) {
        Ok(items) if items.is_empty() => {
            app.window_start_seq = None;
            return false;
        }
        Ok(items) => items,
        Err(_) => return false,
    };
    let reached_start = older.len() < WINDOW_PAGE_SIZE;
    let new_start = older.first().and_then(ChatItem::event_seq);
    let n = app.prepend_window_items(older);
    if n == 0 {
        return false;
    }
    // The user scrolled to the top of the window; after prepending older
    // history, jump to the very top so the newly loaded messages are visible.
    app.scroll_offset = 0;
    app.window_start_seq = if reached_start {
        None
    } else {
        new_start.or(app.window_start_seq)
    };
    app.transcript_cache.invalidate_all();
    true
}

/// Apply a single ACP event to the application state.
pub(crate) fn handle_acp_event(
    app: &mut AppState,
    ev: AcpEvent,
    logger: &mut Option<SessionLogger>,
) {
    match ev {
        AcpEvent::SessionUpdate { session_id, update } => {
            if let Some(ref sid) = session_id
                && !sid.is_empty()
                && !app.session_id.is_empty()
                && sid != &app.session_id
            {
                tracing::debug!(
                    "Ignoring session/update for inactive session '{}' (active='{}')",
                    sid,
                    app.session_id
                );
                return;
            }
            if let Some(log) = logger.as_mut() {
                match &update {
                    crate::acp::types::SessionUpdate::PlanUpdate(pu) => {
                        let _ = log.append(&SessionRecord::PlanUpdate {
                            ts: unix_now(),
                            plan_id: pu.plan_id.clone(),
                            content: pu.content.clone(),
                        });
                    }
                    crate::acp::types::SessionUpdate::PlanRemoved { plan_id } => {
                        let _ = log.append(&SessionRecord::PlanRemoved {
                            ts: unix_now(),
                            plan_id: plan_id.clone(),
                        });
                    }
                    _ => {}
                }
            }
            let prev_title = app.session_title.clone();
            app.apply_session_update(update);
            if app.session_title != prev_title
                && let Some(log) = logger.as_mut()
            {
                let _ = log.update_title(app.session_title.as_deref().unwrap_or(""));
            }
        }
        AcpEvent::PermissionRequest { req, reply } => {
            app.enqueue_acp_permission(req, reply);
        }
        AcpEvent::ElicitationRequest { req, reply } => {
            app.enqueue_acp_elicitation(req, reply);
        }
        AcpEvent::ElicitationComplete { elicitation_id } => {
            app.handle_elicitation_complete(&elicitation_id);
        }
        AcpEvent::TurnFinished { session_id, result } => {
            if !session_id.is_empty() && !app.session_id.is_empty() && session_id != app.session_id
            {
                tracing::debug!(
                    "Ignoring session/prompt finish for inactive session '{}' (active='{}')",
                    session_id,
                    app.session_id
                );
                return;
            }
            app.apply_turn_finished(result);
            flush_unlogged_items(app, logger);
        }
        AcpEvent::AuthFinished { .. } => {}
        AcpEvent::QuotaStatusUpdate(snap) => {
            app.apply_quota_snapshot(snap);
        }
        AcpEvent::QuotaStatusResult(res) => {
            app.apply_quota_status_result(res);
        }
        AcpEvent::QuotaExceeded(info) => {
            app.apply_quota_exceeded(info);
        }
        AcpEvent::RateLimitUpdate(limits) => {
            app.apply_rate_limits(limits);
        }
        AcpEvent::StderrLine(line) => {
            let clean = sanitize_single_line(&line);
            let captured = app.push_auth_stderr_line(&clean);
            if !captured
                && (clean.to_lowercase().contains("error")
                    || clean.to_lowercase().contains("fatal"))
            {
                app.items
                    .push(ChatItem::SystemNotice(format!("[agent stderr] {clean}")));
            }
        }
        AcpEvent::AgentExited { reason } => {
            app.stop_turn();
            app.cancel_acp_interactions();
            app.reset_quota();
            let msg = match reason
                .as_deref()
                .map(sanitize_single_line)
                .filter(|s| !s.is_empty())
            {
                Some(detail) => format!("ACP agent exited: {detail}."),
                None => "ACP agent process exited.".to_string(),
            };
            if let Some(ActiveModal::AuthDialog {
                in_progress, error, ..
            }) = &mut app.modal
            {
                *in_progress = None;
                *error = Some(msg.clone());
            }
            flush_unlogged_items(app, logger);
            app.items.push(ChatItem::SystemNotice(msg));
        }
    }
}

/// Capture session metadata required to re-attach/recover the current chat
/// session after a reconnect or agent crash.
pub(crate) fn capture_continue_params(
    app: &AppState,
    logger: &Option<SessionLogger>,
    store: &SessionStore,
    handoff_from_agent: Option<String>,
    auto_send_prompt: Option<String>,
) -> crate::tui::runner::ContinueSessionParams {
    let was_persisted = app
        .devacp_session_id
        .as_deref()
        .is_some_and(|sid| store.session_exists(sid));
    let deferred_tags = logger
        .as_ref()
        .map(|l| l.pending_tags().to_vec())
        .unwrap_or_default();
    let resume_acp_session_id = (!app.session_id.is_empty()).then(|| app.session_id.clone());
    let restore_mode = (!app.current_mode.is_empty()).then(|| app.current_mode.clone());
    let restore_model = (!app.current_model.is_empty()).then(|| app.current_model.clone());
    crate::tui::runner::ContinueSessionParams {
        was_persisted,
        deferred_tags,
        handoff_from_agent,
        restore_mode,
        restore_model,
        resume_acp_session_id,
        auto_send_prompt,
    }
}

/// Dismiss any open MCP permission modal whose backing agent has died or turn was cancelled.
pub(crate) fn dismiss_mcp_permission_modal(app: &mut AppState) {
    if matches!(
        app.modal,
        Some(ActiveModal::Permission { is_acp: false, .. })
    ) && let Some(ActiveModal::Permission { mut reply, .. }) = app.modal.take()
        && let Some(tx) = reply.take()
    {
        let _ = tx.send(crate::acp::types::PermissionOutcome::Cancelled);
    }
}

/// Handle an unexpected ACP agent process or container exit: stop active turns,
/// detach the dead client while preserving repo infrastructure, and either
/// auto-restart under [`RuntimeManager`]'s crash-loop budget (in Chat) or
/// transition cleanly to `disconnected` (`RuntimeState::Error`).
pub(crate) async fn handle_agent_exited(
    reason: Option<String>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    use crate::tui::index::AppView;

    let was_generating = app.is_generating;
    let params = capture_continue_params(app, logger, env.store, None, None);

    handle_acp_event(app, AcpEvent::AgentExited { reason }, logger);
    dismiss_mcp_permission_modal(app);

    let detached = runtime_mgr
        .detach_dead_agent_preserving_infra(app, logger, "disconnected".to_string())
        .await;

    let can_auto_restart =
        app.view == AppView::Chat && !app.read_only && runtime_mgr.active_preset().is_some();

    if can_auto_restart && let Some((repo, preserved)) = detached {
        if runtime_mgr.allow_auto_restart() {
            let notice = if was_generating {
                "ACP agent exited while generating; restarting agent... (resend your prompt once reconnected)"
            } else {
                "Restarting ACP agent..."
            };
            app.items.push(ChatItem::SystemNotice(notice.to_string()));
            app.flushed_item_count = app.items.len();
            runtime_mgr.pending_action =
                Some(PendingChatAction::ContinueCurrentSession(Box::new(params)));
            runtime_mgr.spawn_repo_boot(repo, app, Some(preserved));
            return;
        }
        preserved.shutdown().await;
        app.items.push(ChatItem::SystemNotice(
            "ACP agent exited repeatedly; automatic restart paused. Send a message or run :reconnect to try again.".to_string(),
        ));
        app.flushed_item_count = app.items.len();
        runtime_mgr.sync_cockpit_status(app).await;
        return;
    }

    if let Some((_, preserved)) = detached {
        preserved.shutdown().await;
    }
    runtime_mgr.sync_cockpit_status(app).await;
}

/// Manually reconnect/restart the active ACP agent (preserving MCP/sandbox/
/// checkpoints when on the same repository and restoring the active session
/// in Chat view).
pub(crate) async fn reconnect_active_agent(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
    auto_send_prompt: Option<String>,
) {
    use crate::tui::index::AppView;

    if runtime_mgr.active_preset().is_none() {
        app.push_notice("No active ACP agent preset configured.".to_string());
        return;
    }
    if app.view == AppView::Chat && app.read_only {
        app.push_notice("Session is read-only (repository directory missing on disk).".to_string());
        return;
    }

    runtime_mgr.reset_restart_budget();

    if app.view == AppView::Index {
        let active_repo = runtime_mgr
            .current_runtime_repo_root()
            .and_then(|root| RepoContext::discover(Some(&root)).ok())
            .or_else(|| runtime_mgr.pending_start_repo.take());
        runtime_mgr
            .close_active_session_and_shutdown(
                app,
                logger,
                env.sess_cfg.delete_agent_session_on_exit,
            )
            .await;
        if let Some(repo) = active_repo {
            runtime_mgr
                .ensure_repo_connected(repo, app, logger, env.sess_cfg.delete_agent_session_on_exit)
                .await;
            app.index.status_flash = Some("Reconnecting ACP agent...".to_string());
        } else {
            app.index.status_flash = Some("No active repository to reconnect.".to_string());
        }
        return;
    }

    let params = capture_continue_params(app, logger, env.store, None, auto_send_prompt);
    dismiss_mcp_permission_modal(app);
    flush_unlogged_items(app, logger);
    app.stop_turn();
    app.items.push(ChatItem::SystemNotice(
        "Reconnecting ACP agent...".to_string(),
    ));
    app.flushed_item_count = app.items.len();
    runtime_mgr.pending_action = Some(PendingChatAction::ContinueCurrentSession(Box::new(params)));

    let repo = runtime_mgr
        .pending_start_repo
        .take()
        .unwrap_or_else(|| app.repo.clone());
    if matches!(&runtime_mgr.state, RuntimeState::Ready(rt) if rt.repo.root == repo.root) {
        let preserved = runtime_mgr
            .take_preserved_infra_closing_agent(
                &repo.root,
                app,
                logger,
                env.sess_cfg.delete_agent_session_on_exit,
            )
            .await;
        runtime_mgr.spawn_repo_boot(repo, app, preserved);
    } else {
        runtime_mgr
            .close_active_session_and_shutdown(
                app,
                logger,
                env.sess_cfg.delete_agent_session_on_exit,
            )
            .await;
        runtime_mgr.apply_project_for_repo(&repo, app).await;
        runtime_mgr.spawn_repo_boot(repo, app, None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReconnectTarget {
    Agent,
    Sandbox,
    All,
}

pub(crate) fn parse_reconnect_target(
    args: &[String],
) -> std::result::Result<ReconnectTarget, String> {
    match args {
        [] => Ok(ReconnectTarget::Agent),
        [target] => match target.trim().to_ascii_lowercase().as_str() {
            "agent" => Ok(ReconnectTarget::Agent),
            "sandbox" => Ok(ReconnectTarget::Sandbox),
            "all" => Ok(ReconnectTarget::All),
            _ => Err("Usage: :reconnect [agent|sandbox|all]".to_string()),
        },
        _ => Err("Usage: :reconnect [agent|sandbox|all]".to_string()),
    }
}

/// Restart only the active sandbox (recreating its container/VM with a fresh
/// [`crate::lifecycle::RestartBudget`]) without touching the ACP agent.
pub(crate) async fn reconnect_active_sandbox(app: &mut AppState, runtime_mgr: &mut RuntimeManager) {
    if app.is_generating {
        app.push_notice(
            "Wait for generation to finish or cancel before restarting sandbox.".to_string(),
        );
        return;
    }
    if matches!(runtime_mgr.state, RuntimeState::Connecting { .. }) {
        app.push_notice(
            "Wait for agent connection to finish before restarting sandbox.".to_string(),
        );
        return;
    }
    let Some((name, cfg)) = runtime_mgr.sandbox_cfg.clone() else {
        app.push_notice("No active sandbox configured.".to_string());
        return;
    };
    if !matches!(runtime_mgr.state, RuntimeState::Ready(_)) {
        app.push_notice("No active runtime; sandbox will start when agent connects.".to_string());
        return;
    }
    let eager = runtime_mgr.mcp_access_is_edit();
    runtime_mgr
        .hot_swap_sandbox(Some((name.clone(), cfg)), app)
        .await;
    let msg = if eager {
        format!("Restarting sandbox '{name}' in background...")
    } else {
        format!("Restarted sandbox '{name}'.")
    };
    app.push_notice(msg);
}

/// Dispatch `:reconnect [agent|sandbox|all]`.
pub(crate) async fn handle_reconnect_command(
    args: &[String],
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    let target = match parse_reconnect_target(args) {
        Ok(t) => t,
        Err(msg) => {
            app.push_notice(msg);
            return;
        }
    };
    match target {
        ReconnectTarget::Agent => {
            reconnect_active_agent(app, runtime_mgr, logger, env, None).await;
        }
        ReconnectTarget::Sandbox => {
            reconnect_active_sandbox(app, runtime_mgr).await;
        }
        ReconnectTarget::All => {
            if matches!(runtime_mgr.state, RuntimeState::Ready(_))
                && let Some((name, cfg)) = runtime_mgr.sandbox_cfg.clone()
            {
                runtime_mgr.hot_swap_sandbox(Some((name, cfg)), app).await;
            }
            reconnect_active_agent(app, runtime_mgr, logger, env, None).await;
        }
    }
}

/// Handle a boot message from a spawned repo runtime task.
pub(crate) async fn handle_runtime_boot_msg(
    msg: crate::tui::runner::runtime::RuntimeBootMsg,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    let is_current = matches!(
        &runtime_mgr.state,
        RuntimeState::Connecting { generation, .. } if *generation == msg.generation
    );
    if !is_current {
        if let Ok(stale) = msg.result {
            runtime_mgr.spawn_runtime_cleanup(stale);
        }
        return;
    }
    runtime_mgr.clear_finished_boot(msg.generation);

    match msg.result {
        Err(boot_err) => {
            let restore_prompt = match runtime_mgr.pending_action.take() {
                Some(PendingChatAction::ContinueCurrentSession(p)) => p.auto_send_prompt,
                _ => None,
            };
            if let Some(prompt) = restore_prompt
                && app.input.is_empty()
            {
                app.input = prompt;
                app.prune_unused_pasted_chunks();
                app.cursor_chars = app.input.chars().count();
                app.input_viewport.follow_cursor = true;
            }
            runtime_mgr.state = RuntimeState::Error {
                repo_root: msg.repo_root,
            };
            app.agent_status = format!("error: {}", truncate_chars(&boot_err.summary, 36));
            app.index.status_flash = Some(format!(
                "Agent startup failed: {}",
                truncate_chars(&boot_err.summary, 72)
            ));
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to start ACP agent: {}",
                boot_err.summary
            )));
            app.modal = Some(ActiveModal::ErrorDialog {
                title: "Agent Startup Failed".to_string(),
                summary: boot_err.summary,
                details: boot_err.details,
                scroll: 0,
            });
        }
        Ok(rt) => {
            runtime_mgr.state = RuntimeState::Ready(Box::new(rt));
            app.agent_status = "ready".to_string();
            app.index.status_flash = None;
            crate::tui::runner::actions::trigger_quota_refresh_if_supported(app, runtime_mgr);
            runtime_mgr.sync_cockpit_status(app).await;
            if let Some(action) = runtime_mgr.pending_action.take() {
                crate::tui::runner::actions::run_pending_chat_action(
                    action,
                    app,
                    runtime_mgr,
                    logger,
                    env,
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
        && let Ok(ctx) =
            RepoContext::discover(Some(std::path::PathBuf::from(&mem.repo_root).as_path()))
    {
        return Some(ctx);
    }
    if let Some(sel) = app.index.selected_session()
        && let Ok(ctx) =
            RepoContext::discover(Some(std::path::PathBuf::from(&sel.repo_root).as_path()))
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
    app.push_notice(msg);
}

/// Switch the active agent preset, reconnecting the runtime as needed.
pub(crate) async fn switch_agent_preset(
    target_name: &str,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    let (store, sess_cfg) = (env.store, env.sess_cfg);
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
            .and_then(|root| RepoContext::discover(Some(&root)).ok())
            .or_else(|| runtime_mgr.pending_start_repo.take());
        runtime_mgr
            .close_active_session_and_shutdown(app, logger, sess_cfg.delete_agent_session_on_exit)
            .await;
        crate::tui::runner::actions::apply_agent_selection(target, new_preset, app, runtime_mgr);
        app.items.clear();
        app.clear_plans();
        app.transcript_cache.invalidate_all();
        app.devacp_session_id = None;
        runtime_mgr.set_active_session_id(None);
        app.session_title = None;
        app.active_parent_session_id = None;
        app.pending_replay_context = None;
        app.needs_acp_rebuild = false;
        app.flushed_item_count = 0;
        app.window_start_seq = None;

        if let Some(repo) = active_repo {
            runtime_mgr
                .ensure_repo_connected(repo, app, logger, sess_cfg.delete_agent_session_on_exit)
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
    let was_persisted = match app.devacp_session_id.clone() {
        Some(sid) => store
            .run_blocking(move |s| Ok(s.session_exists(&sid)))
            .await
            .unwrap_or(false),
        None => false,
    };
    let deferred_tags = logger
        .as_ref()
        .map(|l| l.pending_tags().to_vec())
        .unwrap_or_default();
    let repo = runtime_mgr
        .pending_start_repo
        .take()
        .unwrap_or_else(|| app.repo.clone());
    let prev_agent = runtime_mgr.agent_label.clone();

    crate::tui::runner::actions::apply_agent_selection(target, new_preset, app, runtime_mgr);
    runtime_mgr.reset_restart_budget();
    if prev_agent.is_empty() {
        app.items.push(ChatItem::SystemNotice(format!(
            "Starting ACP agent '{target}'..."
        )));
        if runtime_mgr.pending_action.is_none() {
            runtime_mgr.pending_action = Some(PendingChatAction::NewSession {
                parent_session_id: None,
                replay_context: None,
                title: String::new(),
            });
        }
    } else {
        app.items.push(ChatItem::SystemNotice(format!(
            "Switching ACP agent from '{prev_agent}' to '{target}' (preserving MCP/env)..."
        )));
        runtime_mgr.pending_action = Some(PendingChatAction::ContinueCurrentSession(Box::new(
            crate::tui::runner::ContinueSessionParams {
                was_persisted,
                deferred_tags,
                handoff_from_agent: Some(prev_agent),
                restore_mode: None,
                restore_model: None,
                resume_acp_session_id: None,
                auto_send_prompt: None,
            },
        )));
    }
    app.flushed_item_count = app.items.len();

    runtime_mgr
        .switch_agent_preserving_infra(repo, app, logger, sess_cfg.delete_agent_session_on_exit)
        .await;
}

/// Hot-swap or disable the active sandbox preset without restarting the ACP
/// agent or MCP server. Shuts down any previous sandbox cleanly, starts the new
/// one eagerly in edit mode, and queues a one-time notice for the agent.
pub(crate) async fn switch_sandbox_preset(
    target: Option<&str>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    sandboxes: &BTreeMap<String, SandboxConfig>,
) {
    use crate::tui::index::AppView;

    let normalized = target.map(str::trim).filter(|s| !s.is_empty());
    let matched_project = match_project_in(&runtime_mgr.project_defaults.projects, &app.repo);
    let next_cfg = match normalized {
        Some(name) => {
            let Some(cfg) = sandboxes.get(name) else {
                let available: Vec<&str> = sandboxes.keys().map(String::as_str).collect();
                report_agent_switch_msg(
                    app,
                    format!(
                        "Unknown sandbox preset '{}'. Available: {}",
                        sanitize_single_line(name),
                        available.join(", ")
                    ),
                );
                return;
            };
            let effective = if let Some((_, proj)) = matched_project {
                match cfg.with_prepare_overrides(
                    name,
                    &proj.sandbox_prepare,
                    proj.sandbox_shell.as_ref(),
                    proj.commit_changes,
                    proj.prepare_timeout_sec,
                ) {
                    Ok(merged) => merged,
                    Err(err) => {
                        report_agent_switch_msg(
                            app,
                            format!(
                                "Failed to apply project sandbox overrides: {}",
                                sanitize_single_line(&format!("{err:#}"))
                            ),
                        );
                        return;
                    }
                }
            } else {
                cfg.clone()
            };
            Some((name.to_string(), Arc::new(effective)))
        }
        None => None,
    };

    if app.sandbox_name.as_deref() == normalized {
        let msg = match normalized {
            Some(name) => format!("Already using sandbox '{name}'."),
            None => "Sandbox is already disabled.".to_string(),
        };
        report_agent_switch_msg(app, msg);
        return;
    }

    if app.is_generating {
        report_agent_switch_msg(
            app,
            "Wait for generation to finish or cancel before switching sandbox.".to_string(),
        );
        return;
    }

    if matches!(runtime_mgr.state, RuntimeState::Connecting { .. }) {
        report_agent_switch_msg(
            app,
            "Wait for agent connection to finish before switching sandbox.".to_string(),
        );
        return;
    }

    let prev_name = app.sandbox_name.clone();
    let next_meta = next_cfg
        .as_ref()
        .map(|(n, cfg)| (n.as_str(), cfg.driver, cfg.effective_platform()));
    let next_notice_meta = next_meta.as_ref().map(|(n, d, p)| (*n, *d, p.as_deref()));
    let eager =
        runtime_mgr.mcp_access_is_edit() && matches!(runtime_mgr.state, RuntimeState::Ready(_));
    let format_desc = |driver: SandboxDriverKind, plat: Option<&str>| match plat {
        Some(p) => format!("{}, {p}", driver.as_str()),
        None => driver.as_str().to_string(),
    };
    let msg = match next_notice_meta {
        Some((name, driver, plat)) if eager => format!(
            "Switched sandbox to '{name}' ({}); starting in background...",
            format_desc(driver, plat)
        ),
        Some((name, driver, plat)) => {
            format!(
                "Switched sandbox to '{name}' ({}).",
                format_desc(driver, plat)
            )
        }
        None => "Disabled sandbox.".to_string(),
    };

    if app.view == AppView::Chat && !app.session_id.is_empty() && runtime_mgr.mcp_access_is_edit() {
        app.pending_sandbox_notice = Some(build_sandbox_changed_notice(
            prev_name.as_deref(),
            next_notice_meta,
        ));
    }

    runtime_mgr.hot_swap_sandbox(next_cfg, app).await;
    report_agent_switch_msg(app, msg);
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_events.rs"]
mod tests;
