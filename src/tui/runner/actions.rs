// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::{AcpClient, AcpEvent};
use crate::acp::types::{
    AuthMethod, ConfigOptionValue, EmbeddedResourceContent, InitializeResult, PromptAnnotations,
    PromptBlock, PromptCapabilities, SessionInitState, SessionUpdate, SetSessionConfigOptionResult,
    filter_prompt_blocks_for_capabilities, is_auth_required_error, is_method_not_found_error,
    is_resource_not_found_error,
};
use crate::agents::build_config::AgentBuildConfig;
use crate::agents::probe::{ProbeSnapshot, build_unified_agent_catalog};
use crate::config::{AgentPreset, SessionsConfig};
use crate::repo::RepoContext;
use crate::sandbox::SandboxConfig;
use crate::sanitize::sanitize_single_line;
use crate::sessions::{
    CreateSessionParams, ForkSessionParams, HandoffContextParams, ResumeMetaParams, SessionLogger,
    SessionRecord, SessionStore, build_handoff_context, build_replay_context,
    build_replay_context_from_items, generate_session_id, unix_now,
};
use crate::tui::app::{AgentOption, AppState, ChatItem, PendingAttachment, SandboxOption};
use crate::tui::index::AppView;
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::runtime::{
    RuntimeManager, RuntimeState, SavedAgentResolution, populate_app_from_loaded,
    resolve_saved_session_agent,
};
use crate::util::{encode_base64, format_unix_iso8601, truncate_chars};
use anyhow::{Result, anyhow};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Build the sorted agent catalog including any ad-hoc CLI agent.
pub(crate) fn build_agent_catalog(
    agents: std::collections::HashMap<String, AgentPreset>,
    active: Option<(&str, &AgentPreset)>,
) -> BTreeMap<String, AgentPreset> {
    let mut catalog: BTreeMap<String, AgentPreset> = agents.into_iter().collect();
    if let Some((active_label, active_preset)) = active {
        catalog.insert(active_label.to_string(), active_preset.clone());
    }
    catalog
}

pub(crate) fn agent_options_from_catalog(
    presets: &BTreeMap<String, AgentPreset>,
    build_cfg: &AgentBuildConfig,
    snap: Option<&ProbeSnapshot>,
) -> Vec<AgentOption> {
    build_unified_agent_catalog(presets, build_cfg, snap)
        .into_iter()
        .map(|entry| AgentOption {
            name: entry.name,
            runtime: entry.runtime,
            status: entry.status,
            configured: entry.configured,
            recipe_id: entry.recipe_id,
            description: entry.description,
            command_summary: entry.command_summary,
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn agent_options_from_presets(
    presets: &BTreeMap<String, AgentPreset>,
) -> Vec<AgentOption> {
    let mut out: Vec<AgentOption> = presets
        .iter()
        .map(|(name, preset)| {
            let cmd = if preset.args.is_empty() {
                preset.command.clone()
            } else {
                format!("{} {}", preset.command, preset.args.join(" "))
            };
            AgentOption {
                name: name.clone(),
                runtime: preset.runtime,
                status: crate::agents::probe::AgentAvailability::Available,
                configured: true,
                recipe_id: None,
                description: preset.description.clone(),
                command_summary: sanitize_single_line(&cmd),
            }
        })
        .collect();
    out.sort_by(|a, b| a.runtime.cmp(&b.runtime).then_with(|| a.name.cmp(&b.name)));
    out
}

pub(crate) fn sandbox_options_from_presets(
    presets: &BTreeMap<String, SandboxConfig>,
) -> Vec<SandboxOption> {
    if presets.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(presets.len() + 1);
    out.push(SandboxOption {
        name: None,
        driver: None,
        platform: None,
        description: Some("Disable sandbox".to_string()),
    });
    out.extend(presets.iter().map(|(name, cfg)| SandboxOption {
        name: Some(name.clone()),
        driver: Some(cfg.driver),
        platform: cfg.effective_platform(),
        description: cfg.description.as_deref().map(sanitize_single_line),
    }));
    if let Some(rest) = out.get_mut(1..) {
        rest.sort_by(|a, b| a.driver.cmp(&b.driver).then_with(|| a.name.cmp(&b.name)));
    }
    out
}

fn handle_session_create_error(
    err: &anyhow::Error,
    auth_methods: &[AuthMethod],
    has_terminal_login: bool,
    retry_action: PendingChatAction,
    app: &mut AppState,
    pending_slot: &mut Option<PendingChatAction>,
) -> bool {
    if is_auth_required_error(err) && (!auth_methods.is_empty() || has_terminal_login) {
        *pending_slot = Some(retry_action);
        app.open_auth_dialog(auth_methods, has_terminal_login, None);
        app.items.push(ChatItem::SystemNotice(
            "ACP agent requires authentication.".to_string(),
        ));
        true
    } else {
        app.items.push(ChatItem::SystemNotice(format!(
            "Failed to create ACP session: {}",
            sanitize_single_line(&err.to_string())
        )));
        false
    }
}

enum SessionCreateFail {
    NewSession {
        repo: RepoContext,
        retry_action: PendingChatAction,
    },
    RuntimeError {
        status: String,
        restore_prompt: Option<String>,
    },
}

async fn prompt_agent_selection_for_chat(
    repo_ctx: RepoContext,
    pending_action: PendingChatAction,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    delete_agent_session_on_exit: bool,
) {
    runtime_mgr
        .close_active_session_and_shutdown(app, logger, delete_agent_session_on_exit)
        .await;
    clear_agent_selection(app, runtime_mgr);
    app.repo = repo_ctx.clone();
    runtime_mgr.pending_start_repo = Some(repo_ctx);
    runtime_mgr.pending_action = Some(pending_action);
    runtime_mgr.sync_cockpit_status(app).await;
    app.agent_status = "select agent".to_string();
    app.items.push(ChatItem::SystemNotice(
        "Select an ACP agent to start...".to_string(),
    ));
    app.flushed_item_count = app.items.len();
    app.open_agent_picker();
}

#[derive(Default)]
struct DrainedAttachEvents {
    events: Vec<AcpEvent>,
}

fn is_replay_session_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentMessageChunkWithId { .. }
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::AgentThoughtChunkWithId { .. }
            | SessionUpdate::AgentMessageUpsert { .. }
            | SessionUpdate::AgentThoughtUpsert { .. }
            | SessionUpdate::UserMessageChunk
            | SessionUpdate::UserMessageUpsert { .. }
            | SessionUpdate::ToolCall { .. }
            | SessionUpdate::ToolCallUpdate { .. }
            | SessionUpdate::ReplayComplete
            | SessionUpdate::Unknown
    )
}

fn drain_attach_meta_updates(
    event_rx: &mut tokio::sync::mpsc::Receiver<AcpEvent>,
    target_session_id: &str,
) -> DrainedAttachEvents {
    let mut drained = DrainedAttachEvents::default();
    while let Ok(ev) = event_rx.try_recv() {
        match ev {
            AcpEvent::SessionUpdate { session_id, update } => {
                if session_id
                    .as_deref()
                    .is_some_and(|sid| !sid.is_empty() && sid != target_session_id)
                {
                    continue;
                }
                if is_replay_session_update(&update) {
                    continue;
                }
                drained
                    .events
                    .push(AcpEvent::SessionUpdate { session_id, update });
            }
            other => {
                drained.events.push(other);
            }
        }
    }
    drained
}

fn apply_drained_attach_meta(
    app: &mut AppState,
    meta: DrainedAttachEvents,
) -> Option<Option<String>> {
    let mut agent_exited = None;
    for ev in meta.events {
        match ev {
            AcpEvent::AgentExited { reason } => {
                agent_exited = Some(reason);
            }
            other => {
                crate::tui::runner::events::handle_acp_event(app, other, &mut None);
            }
        }
    }
    agent_exited
}

fn stop_active_turn_before_session_replace(app: &mut AppState, runtime_mgr: &RuntimeManager) {
    if !app.is_generating {
        return;
    }
    if let Some(client) = runtime_mgr.ready_client()
        && !app.session_id.is_empty()
    {
        let _ = client.cancel(app.session_id.clone());
    }
    app.stop_turn();
    app.cancel_acp_interactions();
    crate::tui::runner::events::dismiss_mcp_permission_modal(app);
    app.reset_stream_sanitizers();
    app.deferred_queued_prompt_dispatch = false;
}

struct NativeAttachedSession {
    sess: SessionInitState,
    meta: DrainedAttachEvents,
    how: &'static str,
}

enum NativeAttachAttempt {
    Attached(Box<NativeAttachedSession>),
    AuthRequired(anyhow::Error),
    Fallback,
}

async fn try_native_attach_acp_session(
    rt: &mut crate::tui::runner::runtime::RepoRuntime,
    acp_sid: &str,
    has_terminal_login: bool,
) -> NativeAttachAttempt {
    let mut try_load = rt.init.supports_load_session();
    if rt.init.supports_session_resume() {
        match rt
            .client
            .session_resume(
                acp_sid.to_string(),
                &rt.repo,
                rt.attached_servers.clone(),
                None,
            )
            .await
        {
            Ok(sess) => {
                let meta = drain_attach_meta_updates(&mut rt.event_rx, &sess.session_id);
                return NativeAttachAttempt::Attached(Box::new(NativeAttachedSession {
                    sess,
                    meta,
                    how: "native agent session/resume",
                }));
            }
            Err(e)
                if is_auth_required_error(&e)
                    && (!rt.init.auth_methods.is_empty() || has_terminal_login) =>
            {
                return NativeAttachAttempt::AuthRequired(e);
            }
            Err(e) if is_resource_not_found_error(&e) => {
                tracing::debug!(
                    "ACP session '{}' not found on agent ({}); creating fresh session",
                    acp_sid,
                    e
                );
                try_load = false;
            }
            Err(e) => {
                tracing::warn!(
                    "ACP session/resume failed for '{}': {}; falling back",
                    acp_sid,
                    e
                );
            }
        }
    }

    if try_load {
        match rt
            .client
            .session_load(acp_sid.to_string(), &rt.repo, rt.attached_servers.clone())
            .await
        {
            Ok(sess) => {
                let meta = drain_attach_meta_updates(&mut rt.event_rx, &sess.session_id);
                return NativeAttachAttempt::Attached(Box::new(NativeAttachedSession {
                    sess,
                    meta,
                    how: "native agent session/load",
                }));
            }
            Err(e)
                if is_auth_required_error(&e)
                    && (!rt.init.auth_methods.is_empty() || has_terminal_login) =>
            {
                return NativeAttachAttempt::AuthRequired(e);
            }
            Err(e) => {
                if is_resource_not_found_error(&e) {
                    tracing::debug!(
                        "ACP session '{}' not found on agent ({}); creating fresh session",
                        acp_sid,
                        e
                    );
                } else {
                    tracing::warn!(
                        "ACP session/load failed for '{}': {}; falling back to session/new",
                        acp_sid,
                        e
                    );
                }
            }
        }
    }

    NativeAttachAttempt::Fallback
}

/// Request an asynchronous `quota/status` refresh when the active agent
/// advertises quota support and no refresh is already in flight.
pub(crate) fn trigger_quota_refresh_if_supported(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
) -> bool {
    if let RuntimeState::Ready(rt) = &runtime_mgr.state
        && rt.init.supports_quota()
    {
        app.agent_supports_quota = true;
        if !app.quota_loading {
            app.quota_loading = true;
            app.quota_error = None;
            rt.client.quota_status_async();
        }
        return true;
    }
    false
}

/// Tear down an active ACP session by deleting it when `delete_on_exit` is
/// configured and supported, or closing it without deleting history otherwise.
/// Returns `true` when the session was deleted on the agent.
pub(crate) async fn close_or_delete_acp_session(
    client: &AcpClient,
    init: &InitializeResult,
    session_id: &str,
    delete_on_exit: bool,
) -> bool {
    if delete_on_exit && init.supports_session_delete() {
        client.session_delete(session_id.to_string()).await.is_ok()
    } else {
        if !delete_on_exit && init.supports_session_close() {
            let _ = client.session_close(session_id.to_string()).await;
        }
        false
    }
}

/// Apply the pending chat action once the ACP runtime is ready.
pub(crate) async fn run_pending_chat_action(
    action: PendingChatAction,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    if let Some(prompt) = run_pending_chat_action_inner(action, app, runtime_mgr, logger, env).await
    {
        crate::tui::runner::keys_chat::forward_prompt_to_agent(
            app,
            runtime_mgr,
            logger,
            env,
            prompt,
        )
        .await;
    }
}

async fn run_pending_chat_action_inner(
    action: PendingChatAction,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) -> Option<String> {
    let (store, sess_cfg, initial_defaults) = (env.store, env.sess_cfg, env.initial_defaults);
    crate::tui::runner::events::flush_unlogged_items(app, logger);

    // Close any previous ACP session on the same runtime before creating/attaching another.
    if !app.session_id.is_empty()
        && let RuntimeState::Ready(rt) = &mut runtime_mgr.state
    {
        let agent_deleted = close_or_delete_acp_session(
            &rt.client,
            &rt.init,
            &app.session_id,
            sess_cfg.delete_agent_session_on_exit,
        )
        .await;
        if let Some(log) = logger.as_mut() {
            let _ = log.mark_end(agent_deleted);
        }
        app.cancel_acp_interactions();
        app.session_id.clear();
    }
    *logger = None;

    let workspace_hint = runtime_mgr.isolated_workspace_hint();
    let has_terminal_login = runtime_mgr.has_terminal_login();
    let create_outcome: std::result::Result<Option<String>, SessionCreateFail> = 'outcome: {
        let RuntimeState::Ready(rt) = &mut runtime_mgr.state else {
            return None;
        };

        match action {
            PendingChatAction::NewSession {
                parent_session_id,
                replay_context,
                title,
            } => {
                let sess = match rt
                    .client
                    .session_new(&rt.repo, rt.attached_servers.clone())
                    .await
                {
                    Ok(s) => s,
                    Err(e) => {
                        let handled_auth = handle_session_create_error(
                            &e,
                            &rt.init.auth_methods,
                            has_terminal_login,
                            PendingChatAction::NewSession {
                                parent_session_id: parent_session_id.clone(),
                                replay_context: replay_context.clone(),
                                title: title.clone(),
                            },
                            app,
                            &mut runtime_mgr.pending_action,
                        );
                        if handled_auth {
                            return None;
                        }
                        break 'outcome Err(SessionCreateFail::NewSession {
                            repo: rt.repo.clone(),
                            retry_action: PendingChatAction::NewSession {
                                parent_session_id,
                                replay_context,
                                title,
                            },
                        });
                    }
                };

                app.attach_agent_session(
                    rt.repo.clone(),
                    &rt.init,
                    &sess,
                    rt.mcp_label.clone(),
                    rt.mcp_call_count.as_ref().map(Arc::clone),
                );
                apply_initial_mode(
                    &rt.client,
                    app,
                    initial_defaults.mode_for_agent(&app.agent_label),
                )
                .await;
                apply_initial_model(
                    &rt.client,
                    app,
                    initial_defaults.model_for_agent(&app.agent_label),
                )
                .await;

                app.items.clear();
                app.clear_plans();
                app.transcript_cache.invalidate_all();
                app.pending_replay_context = replay_context;
                app.pending_workspace_hint = workspace_hint;
                app.pending_sandbox_notice = None;
                app.active_parent_session_id = parent_session_id.clone();
                app.session_title = if title.is_empty() {
                    None
                } else {
                    Some(title.clone())
                };
                app.scroll_offset = 0;
                app.auto_scroll = true;
                app.window_start_seq = None;

                if sess_cfg.enabled
                    && let Ok(sid) = generate_session_id()
                {
                    let params = CreateSessionParams {
                        id: sid.clone(),
                        parent_session_id: parent_session_id.clone(),
                        repo_root: rt.repo.root.to_string_lossy().into_owned(),
                        repo_name: rt.repo.repo_name(),
                        git_branch: rt.repo.branch.clone().unwrap_or_default(),
                        agent: app.agent_label.clone(),
                        model: app.current_model.clone(),
                        mode: app.current_mode.clone(),
                        sandbox: app.sandbox_name.clone().unwrap_or_default(),
                        acp_session_id: sess.session_id.clone(),
                        title,
                        ts: unix_now(),
                    };
                    if let Ok(l) = SessionLogger::create_deferred(store, params) {
                        app.devacp_session_id = Some(sid);
                        runtime_mgr.set_active_session_id(app.devacp_session_id.as_deref());
                        *logger = Some(l);
                    }
                } else {
                    app.devacp_session_id = None;
                    runtime_mgr.set_active_session_id(None);
                }
                if let Some(pid) = &parent_session_id {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Branched from session {pid}."
                    )));
                }
                app.flushed_item_count = app.items.len();
                let _ = app.index.refresh(store);
                Ok(None)
            }
            PendingChatAction::AttachExisting { loaded } => {
                let same_agent = loaded.last_agent.as_deref() == Some(app.agent_label.as_str());
                let can_native_attach = !sess_cfg.delete_agent_session_on_exit
                    && !loaded.agent_session_deleted
                    && same_agent;

                let mut load_meta_updates = DrainedAttachEvents::default();
                let mut native_how: Option<&'static str> = None;
                let mut attached_sess: Option<SessionInitState> = None;

                if can_native_attach && let Some(ref acp_sid) = loaded.last_acp_session_id {
                    match try_native_attach_acp_session(rt, acp_sid, has_terminal_login).await {
                        NativeAttachAttempt::Attached(attached) => {
                            attached_sess = Some(attached.sess);
                            load_meta_updates = attached.meta;
                            native_how = Some(attached.how);
                        }
                        NativeAttachAttempt::AuthRequired(e) => {
                            handle_session_create_error(
                                &e,
                                &rt.init.auth_methods,
                                has_terminal_login,
                                PendingChatAction::AttachExisting { loaded },
                                app,
                                &mut runtime_mgr.pending_action,
                            );
                            return None;
                        }
                        NativeAttachAttempt::Fallback => {}
                    }
                }

                let sess = match attached_sess {
                    Some(s) => s,
                    None => match rt
                        .client
                        .session_new(&rt.repo, rt.attached_servers.clone())
                        .await
                    {
                        Ok(s) => s,
                        Err(e) => {
                            let handled_auth = handle_session_create_error(
                                &e,
                                &rt.init.auth_methods,
                                has_terminal_login,
                                PendingChatAction::AttachExisting { loaded },
                                app,
                                &mut runtime_mgr.pending_action,
                            );
                            if handled_auth {
                                return None;
                            }
                            break 'outcome Err(SessionCreateFail::RuntimeError {
                                status: format!(
                                    "error: {}",
                                    truncate_chars(&sanitize_single_line(&e.to_string()), 36)
                                ),
                                restore_prompt: None,
                            });
                        }
                    },
                };

                app.attach_agent_session(
                    rt.repo.clone(),
                    &rt.init,
                    &sess,
                    rt.mcp_label.clone(),
                    rt.mcp_call_count.as_ref().map(Arc::clone),
                );
                populate_app_from_loaded(app, &loaded);
                if let Some(ctx) = runtime_mgr.store_ctx.as_ref() {
                    ctx.set_current_session_id(app.devacp_session_id.as_deref());
                }
                let agent_exited = apply_drained_attach_meta(app, load_meta_updates);
                let (restore_mode, restore_model) = if same_agent {
                    (loaded.last_mode.as_deref(), loaded.last_model.as_deref())
                } else {
                    (initial_defaults.cli_mode.as_deref(), None)
                };
                if agent_exited.is_none() {
                    apply_initial_mode(&rt.client, app, restore_mode).await;
                    apply_initial_model(&rt.client, app, restore_model).await;
                }

                let resumed_natively = native_how.is_some();
                let how = if let Some(how_label) = native_how {
                    app.pending_workspace_hint = None;
                    app.pending_sandbox_notice = None;
                    how_label
                } else {
                    app.pending_workspace_hint = workspace_hint;
                    app.pending_sandbox_notice = None;
                    app.pending_replay_context =
                        build_replay_context_from_items(&loaded.items, sess_cfg.max_replay_bytes);
                    if app.pending_replay_context.is_some() {
                        "context replay on next prompt"
                    } else {
                        "fresh agent context"
                    }
                };
                let noun = if loaded.fork_from_seq.is_some()
                    || (loaded.parent_session_id.is_some() && !resumed_natively)
                {
                    "Branched"
                } else {
                    "Resumed"
                };
                app.items.push(ChatItem::SystemNotice(format!(
                    "{noun} session {} ({}).",
                    loaded.id, how
                )));
                app.flushed_item_count = app.items.len();

                if sess_cfg.enabled {
                    let sid = loaded.id.clone();
                    let agent = app.agent_label.clone();
                    let model = app.current_model.clone();
                    let mode = app.current_mode.clone();
                    let sandbox = loaded
                        .last_sandbox
                        .as_deref()
                        .or(app.sandbox_name.as_deref())
                        .unwrap_or("")
                        .to_string();
                    let acp_sid = sess.session_id.clone();
                    let git_branch = rt.repo.branch.as_deref().unwrap_or("").to_string();
                    let _ = store
                        .run_blocking(move |s| {
                            s.attach_resume_meta(ResumeMetaParams {
                                session_id: &sid,
                                agent: &agent,
                                model: &model,
                                mode: &mode,
                                sandbox: &sandbox,
                                acp_session_id: &acp_sid,
                                git_branch: &git_branch,
                            })
                        })
                        .await;
                    *logger = SessionLogger::from_existing(store, loaded.id.clone()).ok();
                }

                if let Some(reason) = agent_exited {
                    crate::tui::runner::events::handle_agent_exited(
                        reason,
                        app,
                        runtime_mgr,
                        logger,
                        env,
                    )
                    .await;
                    return None;
                }

                if let Some(ref sandbox_name) = loaded.last_sandbox {
                    crate::tui::runner::events::switch_sandbox_preset(
                        Some(sandbox_name),
                        app,
                        runtime_mgr,
                        env.sandboxes,
                    )
                    .await;
                }

                let _ = app.index.refresh(store);
                Ok(None)
            }
            PendingChatAction::ContinueCurrentSession(params) => {
                let is_same_agent_reconnect = params.handoff_from_agent.is_none();
                let can_native_attach =
                    is_same_agent_reconnect && !sess_cfg.delete_agent_session_on_exit;
                let mut load_meta_updates = DrainedAttachEvents::default();
                let mut native_how: Option<&'static str> = None;
                let mut attached_sess: Option<SessionInitState> = None;

                if can_native_attach && let Some(ref acp_sid) = params.resume_acp_session_id {
                    match try_native_attach_acp_session(rt, acp_sid, has_terminal_login).await {
                        NativeAttachAttempt::Attached(attached) => {
                            attached_sess = Some(attached.sess);
                            load_meta_updates = attached.meta;
                            native_how = Some(attached.how);
                        }
                        NativeAttachAttempt::AuthRequired(e) => {
                            handle_session_create_error(
                                &e,
                                &rt.init.auth_methods,
                                has_terminal_login,
                                PendingChatAction::ContinueCurrentSession(params),
                                app,
                                &mut runtime_mgr.pending_action,
                            );
                            app.flushed_item_count = app.items.len();
                            return None;
                        }
                        NativeAttachAttempt::Fallback => {}
                    }
                }

                let sess = match attached_sess {
                    Some(s) => s,
                    None => match rt
                        .client
                        .session_new(&rt.repo, rt.attached_servers.clone())
                        .await
                    {
                        Ok(s) => s,
                        Err(e) => {
                            let restore_prompt = params.auto_send_prompt.clone();
                            let handled_auth = handle_session_create_error(
                                &e,
                                &rt.init.auth_methods,
                                has_terminal_login,
                                PendingChatAction::ContinueCurrentSession(params),
                                app,
                                &mut runtime_mgr.pending_action,
                            );
                            app.flushed_item_count = app.items.len();
                            if handled_auth {
                                return None;
                            }
                            break 'outcome Err(SessionCreateFail::RuntimeError {
                                status: format!(
                                    "error: {}",
                                    truncate_chars(&sanitize_single_line(&e.to_string()), 36)
                                ),
                                restore_prompt,
                            });
                        }
                    },
                };

                let crate::tui::runner::ContinueSessionParams {
                    was_persisted,
                    deferred_tags,
                    handoff_from_agent,
                    restore_mode,
                    restore_model,
                    resume_acp_session_id: _,
                    auto_send_prompt,
                } = *params;

                app.attach_agent_session(
                    rt.repo.clone(),
                    &rt.init,
                    &sess,
                    rt.mcp_label.clone(),
                    rt.mcp_call_count.as_ref().map(Arc::clone),
                );
                let agent_exited = apply_drained_attach_meta(app, load_meta_updates);
                let mode_opt = if is_same_agent_reconnect {
                    restore_mode
                        .as_deref()
                        .or_else(|| initial_defaults.mode_for_agent(&app.agent_label))
                } else {
                    initial_defaults.mode_for_agent(&app.agent_label)
                };
                let model_opt = if is_same_agent_reconnect {
                    restore_model
                        .as_deref()
                        .or_else(|| initial_defaults.model_for_agent(&app.agent_label))
                } else {
                    initial_defaults.model_for_agent(&app.agent_label)
                };
                if agent_exited.is_none() {
                    apply_initial_mode(&rt.client, app, mode_opt).await;
                    apply_initial_model(&rt.client, app, model_opt).await;
                }

                if native_how.is_some() {
                    app.pending_replay_context = None;
                    app.pending_workspace_hint = None;
                } else {
                    let active_turns = app.active_replay_turns();
                    app.pending_replay_context = match handoff_from_agent {
                        Some(ref from_agent) => {
                            let repo_for_task = rt.repo.clone();
                            let (task_brief, key_memories, diff_stat) = store
                                .run_blocking(move |s| {
                                    let tb = s
                                        .get_memory(&repo_for_task.root, "task-brief")
                                        .ok()
                                        .flatten();
                                    let km = s
                                        .list_memories(Some(&repo_for_task.root), "")
                                        .unwrap_or_default();
                                    let ds = repo_for_task.git_diff_stat();
                                    Ok((tb, km, ds))
                                })
                                .await
                                .unwrap_or((None, Vec::new(), None));
                            let handoff_params = HandoffContextParams {
                                from_agent,
                                to_agent: &app.agent_label,
                                repo_name: &rt.repo.repo_name(),
                                git_branch: rt.repo.branch.as_deref(),
                                task_brief: task_brief.as_ref(),
                                key_memories: &key_memories,
                                git_diff_stat: diff_stat.as_deref(),
                                recent_turns: &active_turns,
                            };
                            build_handoff_context(&handoff_params, sess_cfg.max_replay_bytes)
                        }
                        None => build_replay_context(&active_turns, sess_cfg.max_replay_bytes),
                    };
                    app.pending_workspace_hint = workspace_hint;
                }
                app.pending_sandbox_notice = None;
                app.needs_acp_rebuild = false;

                if sess_cfg.enabled {
                    if was_persisted && let Some(ref sid) = app.devacp_session_id {
                        let sid_c = sid.clone();
                        let agent = app.agent_label.clone();
                        let model = app.current_model.clone();
                        let mode = app.current_mode.clone();
                        let sandbox = app.sandbox_name.as_deref().unwrap_or("").to_string();
                        let acp_sid = sess.session_id.clone();
                        let git_branch = rt.repo.branch.as_deref().unwrap_or("").to_string();
                        let _ = store
                            .run_blocking(move |s| {
                                s.attach_resume_meta(ResumeMetaParams {
                                    session_id: &sid_c,
                                    agent: &agent,
                                    model: &model,
                                    mode: &mode,
                                    sandbox: &sandbox,
                                    acp_session_id: &acp_sid,
                                    git_branch: &git_branch,
                                })
                            })
                            .await;
                        *logger = SessionLogger::from_existing(store, sid.clone()).ok();
                    } else if let Some(sid) = app
                        .devacp_session_id
                        .clone()
                        .or_else(|| generate_session_id().ok())
                    {
                        let create_params = CreateSessionParams {
                            id: sid.clone(),
                            parent_session_id: app.active_parent_session_id.clone(),
                            repo_root: rt.repo.root.to_string_lossy().into_owned(),
                            repo_name: rt.repo.repo_name(),
                            git_branch: rt.repo.branch.clone().unwrap_or_default(),
                            agent: app.agent_label.clone(),
                            model: app.current_model.clone(),
                            mode: app.current_mode.clone(),
                            sandbox: app.sandbox_name.clone().unwrap_or_default(),
                            acp_session_id: sess.session_id.clone(),
                            title: app.session_title.clone().unwrap_or_default(),
                            ts: unix_now(),
                        };
                        if let Ok(mut l) = SessionLogger::create_deferred(store, create_params) {
                            if !deferred_tags.is_empty() {
                                let _ = l.modify_tags(&deferred_tags, &[]);
                            }
                            app.devacp_session_id = Some(sid);
                            runtime_mgr.set_active_session_id(app.devacp_session_id.as_deref());
                            *logger = Some(l);
                        }
                    }
                }

                let ctx_desc = if let Some(how) = native_how {
                    how.to_string()
                } else {
                    match (
                        app.pending_replay_context.is_some(),
                        handoff_from_agent.as_deref(),
                    ) {
                        (true, Some(from)) => {
                            format!("structured handoff from {from} on next prompt")
                        }
                        (true, None) => "context replay on next prompt".to_string(),
                        (false, _) => "fresh agent context".to_string(),
                    }
                };
                let verb = if is_same_agent_reconnect {
                    "Reconnected to"
                } else {
                    "Switched to"
                };
                app.items.push(ChatItem::SystemNotice(format!(
                    "{verb} agent {} ({ctx_desc}).",
                    app.agent_name
                )));
                app.flushed_item_count = app.items.len();
                if let Some(reason) = agent_exited {
                    crate::tui::runner::events::handle_agent_exited(
                        reason,
                        app,
                        runtime_mgr,
                        logger,
                        env,
                    )
                    .await;
                    return None;
                }
                let _ = app.index.refresh(store);
                Ok(auto_send_prompt)
            }
        }
    };
    match create_outcome {
        Ok(prompt) => prompt,
        Err(SessionCreateFail::NewSession { repo, retry_action }) => {
            app.devacp_session_id = None;
            runtime_mgr.set_active_session_id(None);
            prompt_agent_selection_for_chat(
                repo,
                retry_action,
                app,
                runtime_mgr,
                logger,
                sess_cfg.delete_agent_session_on_exit,
            )
            .await;
            None
        }
        Err(SessionCreateFail::RuntimeError {
            status,
            restore_prompt,
        }) => {
            runtime_mgr.fail_ready_runtime(app, status);
            if let Some(prompt) = restore_prompt {
                app.restore_input_if_empty(prompt);
            }
            app.flushed_item_count = app.items.len();
            None
        }
    }
}

/// Start a new chat session, connecting the runtime if needed.
pub(crate) async fn start_new_chat_session(
    repo_ctx: RepoContext,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    stop_active_turn_before_session_replace(app, runtime_mgr);
    crate::tui::runner::events::flush_unlogged_items(app, logger);
    app.view = AppView::Chat;
    app.exit_transcript_focus();
    app.close_minibuffer();
    app.clear_active_session_state();
    app.pending_attachments.clear();
    app.clear_queued_prompts();
    app.repo = repo_ctx.clone();
    runtime_mgr.set_active_session_id(None);
    let action = PendingChatAction::NewSession {
        parent_session_id: None,
        replay_context: None,
        title: String::new(),
    };

    if !runtime_mgr.has_active_agent() {
        prompt_agent_selection_for_chat(
            repo_ctx,
            action,
            app,
            runtime_mgr,
            logger,
            env.sess_cfg.delete_agent_session_on_exit,
        )
        .await;
        return;
    }

    if runtime_mgr.ready_for(&repo_ctx.root) {
        run_pending_chat_action(action, app, runtime_mgr, logger, env).await;
    } else {
        app.items = vec![ChatItem::SystemNotice(format!(
            "Connecting to ACP agent for {}...",
            repo_ctx.root.display()
        ))];
        app.transcript_cache.invalidate_all();
        app.flushed_item_count = app.items.len();
        app.window_start_seq = None;
        runtime_mgr.pending_action = Some(action);
        runtime_mgr
            .ensure_repo_connected(
                repo_ctx,
                app,
                logger,
                env.sess_cfg.delete_agent_session_on_exit,
            )
            .await;
    }
}

/// Open an existing session from the store and attach it to the runtime.
pub(crate) async fn open_existing_session(
    session_id: &str,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) {
    let (store, sess_cfg) = (env.store, env.sess_cfg);
    let sid_owned = session_id.to_string();
    let loaded = match store
        .run_blocking(move |s| s.load_session(&sid_owned))
        .await
    {
        Ok(l) => l,
        Err(e) => {
            app.index.status_flash = Some(format!("Failed to load session: {e}"));
            return;
        }
    };

    let repo_ctx_res = RepoContext::discover(Some(PathBuf::from(&loaded.repo_root).as_path()));
    let mut missing_agent_notice: Option<String> = None;

    if let Ok(ref repo_ctx) = repo_ctx_res {
        match resolve_saved_session_agent(
            loaded.last_agent.as_deref(),
            &runtime_mgr.agent_label,
            &runtime_mgr.presets,
        ) {
            SavedAgentResolution::SwitchTo(saved_name, new_preset) => {
                runtime_mgr
                    .close_active_session_and_shutdown(
                        app,
                        logger,
                        sess_cfg.delete_agent_session_on_exit,
                    )
                    .await;
                apply_agent_selection(&saved_name, *new_preset, app, runtime_mgr);
            }
            SavedAgentResolution::MissingPreset(missing) => {
                missing_agent_notice = Some(if runtime_mgr.has_active_agent() {
                    format!(
                        "Saved session used agent '{missing}', which is not configured; continuing with '{}'.",
                        app.agent_label
                    )
                } else {
                    format!(
                        "Saved session used agent '{missing}', which is not configured; select an agent to continue."
                    )
                });
            }
            SavedAgentResolution::KeepCurrent => {}
        }

        // Fast path: returning to the already-active live session on the same runtime & agent.
        if app.devacp_session_id.as_deref() == Some(loaded.id.as_str())
            && !app.session_id.is_empty()
            && runtime_mgr.ready_for(&repo_ctx.root)
        {
            app.view = AppView::Chat;
            return;
        }
    }

    stop_active_turn_before_session_replace(app, runtime_mgr);
    app.view = AppView::Chat;
    populate_app_from_loaded(app, &loaded);
    runtime_mgr.set_active_session_id(app.devacp_session_id.as_deref());
    if let Some(notice) = missing_agent_notice {
        app.items.push(ChatItem::SystemNotice(notice));
    }

    let Ok(repo_ctx) = repo_ctx_res else {
        runtime_mgr
            .close_active_session_and_shutdown(app, logger, sess_cfg.delete_agent_session_on_exit)
            .await;
        app.read_only = true;
        app.agent_status = "read-only".to_string();
        app.items.push(ChatItem::SystemNotice(format!(
            "Repository directory '{}' does not exist; opened read-only.",
            loaded.repo_root
        )));
        app.flushed_item_count = app.items.len();
        return;
    };

    app.read_only = false;
    let should_pick_agent = runtime_mgr.active_preset().is_none()
        || (!runtime_mgr.has_active_agent()
            && loaded.last_agent.as_deref() != Some(runtime_mgr.agent_label.as_str()));
    let action = PendingChatAction::AttachExisting {
        loaded: Box::new(loaded),
    };
    if should_pick_agent {
        prompt_agent_selection_for_chat(
            repo_ctx,
            action,
            app,
            runtime_mgr,
            logger,
            sess_cfg.delete_agent_session_on_exit,
        )
        .await;
    } else if runtime_mgr.ready_for(&repo_ctx.root) {
        run_pending_chat_action(action, app, runtime_mgr, logger, env).await;
    } else {
        app.items.push(ChatItem::SystemNotice(format!(
            "Starting ACP agent for {}...",
            repo_ctx.root.display()
        )));
        app.flushed_item_count = app.items.len();
        runtime_mgr.pending_action = Some(action);
        runtime_mgr
            .ensure_repo_connected(repo_ctx, app, logger, sess_cfg.delete_agent_session_on_exit)
            .await;
    }
}

/// Fork an existing session and attach the fork to the runtime.
pub(crate) async fn fork_session_and_attach(
    source_session_id: &str,
    up_to_seq: Option<i64>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: crate::tui::runner::RunnerEnv<'_>,
) -> std::result::Result<(), String> {
    let (store, sess_cfg) = (env.store, env.sess_cfg);
    if !sess_cfg.enabled {
        return Err("Cannot fork: session persistence is disabled.".to_string());
    }
    let source = store
        .load_session(source_session_id)
        .map_err(|e| format!("Failed to load session for fork: {e}"))?;
    if !PathBuf::from(&source.repo_root).exists() {
        return Err(format!(
            "Cannot fork: directory '{}' does not exist.",
            source.repo_root
        ));
    }
    let new_id =
        generate_session_id().map_err(|e| format!("Failed to allocate session id: {e}"))?;
    let title = if source.title.is_empty() {
        String::new()
    } else {
        truncate_chars(&format!("Fork: {}", source.title), 200)
    };
    let same_source_agent = source.last_agent.is_none()
        || source.last_agent.as_deref() == Some(app.agent_label.as_str());
    let forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: source.id,
            new_session_id: new_id,
            up_to_seq,
            title,
            agent: source.last_agent.unwrap_or_else(|| app.agent_label.clone()),
            model: source.last_model.unwrap_or_else(|| {
                if same_source_agent {
                    app.current_model.clone()
                } else {
                    String::new()
                }
            }),
            mode: source.last_mode.unwrap_or_else(|| {
                if same_source_agent {
                    app.current_mode.clone()
                } else {
                    String::new()
                }
            }),
            sandbox: source
                .last_sandbox
                .unwrap_or_else(|| app.sandbox_name.clone().unwrap_or_default()),
            ts: unix_now(),
        })
        .map_err(|e| format!("Failed to fork session: {e}"))?;

    let _ = app.index.refresh(store);
    open_existing_session(&forked.id, app, runtime_mgr, logger, env).await;
    Ok(())
}

/// Rebuild the ACP session context from active (non-excluded) messages.
pub(crate) async fn rebuild_acp_session_for_context(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    sess_cfg: &SessionsConfig,
) -> Result<()> {
    let workspace_hint = runtime_mgr.isolated_workspace_hint();
    let RuntimeState::Ready(rt) = &mut runtime_mgr.state else {
        return Err(anyhow::anyhow!("ACP runtime is not ready"));
    };

    // Ensure the full transcript is resident before building replay context.
    // In windowed mode only a subset of items may be in memory; reload the
    // complete session from the store so `active_replay_turns()` sees everything.
    let mut loaded_last_sandbox: Option<String> = None;
    if let Some(sid) = app.devacp_session_id.clone()
        && let Ok(loaded) = store.run_blocking(move |s| s.load_session(&sid)).await
    {
        loaded_last_sandbox = loaded.last_sandbox;
        app.items = loaded.items;
        app.transcript_cache.invalidate_all();
        app.flushed_item_count = app.items.len();
        app.window_start_seq = None;
    }

    app.cancel_acp_interactions();
    if !app.session_id.is_empty() {
        let _ = close_or_delete_acp_session(
            &rt.client,
            &rt.init,
            &app.session_id,
            rt.init.supports_session_delete(),
        )
        .await;
    }

    let sess = rt
        .client
        .session_new(&rt.repo, rt.attached_servers.clone())
        .await?;

    let prev_mode = app.current_mode.clone();
    let prev_model = app.current_model.clone();
    app.apply_session_metadata(&rt.init, &sess);

    if !prev_mode.is_empty() {
        let mode_config_id = app.config_option_id("mode").map(str::to_string);
        if let Ok(res) = apply_mode_selection(
            &rt.client,
            sess.session_id.clone(),
            mode_config_id.as_deref(),
            prev_mode.clone(),
        )
        .await
        {
            app.apply_mode_result(&prev_mode, res);
        }
    }
    if !prev_model.is_empty() {
        let model_config_id = app.config_option_id("model").map(str::to_string);
        if let Ok(res) = request_model_selection(
            &rt.client,
            sess.session_id.clone(),
            model_config_id.as_deref(),
            prev_model.clone(),
        )
        .await
        {
            app.apply_model_result(&prev_model, res);
        }
    }

    if sess_cfg.enabled
        && let Some(ref sid) = app.devacp_session_id
    {
        let sid_c = sid.clone();
        let agent = app.agent_label.clone();
        let model = app.current_model.clone();
        let mode = app.current_mode.clone();
        let sandbox = app
            .sandbox_name
            .as_deref()
            .or(loaded_last_sandbox.as_deref())
            .unwrap_or("")
            .to_string();
        let acp_sid = sess.session_id.clone();
        let git_branch = rt.repo.branch.as_deref().unwrap_or("").to_string();
        let _ = store
            .run_blocking(move |s| {
                s.attach_resume_meta(ResumeMetaParams {
                    session_id: &sid_c,
                    agent: &agent,
                    model: &model,
                    mode: &mode,
                    sandbox: &sandbox,
                    acp_session_id: &acp_sid,
                    git_branch: &git_branch,
                })
            })
            .await;
    }

    app.pending_replay_context =
        build_replay_context_from_items(&app.items, sess_cfg.max_replay_bytes);
    app.pending_workspace_hint = workspace_hint;
    app.pending_sandbox_notice = None;
    app.needs_acp_rebuild = false;
    app.items.push(ChatItem::SystemNotice(
        "Rebuilt agent context from active messages.".to_string(),
    ));
    app.flushed_item_count = app.items.len();
    Ok(())
}

fn pick_fallback_error(primary: anyhow::Error, fallback: anyhow::Error) -> anyhow::Error {
    if is_method_not_found_error(&primary) && !is_method_not_found_error(&fallback) {
        fallback
    } else {
        primary
    }
}

async fn apply_initial_mode(
    client: &Arc<AcpClient>,
    app: &mut AppState,
    initial_mode: Option<&str>,
) {
    let Some(mode_id) = initial_mode else {
        return;
    };
    if mode_id.is_empty() || mode_id == app.current_mode {
        return;
    }
    let mode_config_id = app.config_option_id("mode").map(str::to_string);
    if let Ok(res) = apply_mode_selection(
        client,
        app.session_id.clone(),
        mode_config_id.as_deref(),
        mode_id.to_string(),
    )
    .await
    {
        app.apply_mode_result(mode_id, res);
    }
}

async fn apply_initial_model(
    client: &Arc<AcpClient>,
    app: &mut AppState,
    initial_model: Option<&str>,
) {
    let Some(model_id) = initial_model else {
        return;
    };
    if model_id.is_empty() || model_id == app.current_model {
        return;
    }
    let model_config_id = app.config_option_id("model").map(str::to_string);
    match request_model_selection(
        client,
        app.session_id.clone(),
        model_config_id.as_deref(),
        model_id.to_string(),
    )
    .await
    {
        Ok(res) => {
            app.apply_model_result(model_id, res);
        }
        Err(e) => {
            tracing::warn!("Failed to apply initial model '{}': {}", model_id, e);
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to restore model '{}': {}",
                sanitize_single_line(model_id),
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

/// Switch the ACP mode, logging the change.
pub(crate) async fn switch_mode(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    mode_id: String,
    display_name: &str,
    logger: &mut Option<SessionLogger>,
) {
    let mode_config_id = app.config_option_id("mode").map(str::to_string);
    match apply_mode_selection(
        client,
        app.session_id.clone(),
        mode_config_id.as_deref(),
        mode_id.clone(),
    )
    .await
    {
        Ok(res) => {
            app.apply_mode_result(&mode_id, res);
            if let Some(log) = logger.as_mut() {
                let _ = log.append(&SessionRecord::ModeChange {
                    ts: unix_now(),
                    mode: app.current_mode.clone(),
                });
            }
            app.items.push(ChatItem::SystemNotice(format!(
                "Mode switched to '{}'.",
                sanitize_single_line(display_name)
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to switch mode: {}",
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

pub(crate) async fn apply_mode_selection(
    client: &Arc<AcpClient>,
    session_id: String,
    mode_config_id: Option<&str>,
    mode_id: String,
) -> Result<Option<SetSessionConfigOptionResult>> {
    if let Some(config_id) = mode_config_id {
        match client
            .set_config_option(
                session_id.clone(),
                config_id.to_string(),
                ConfigOptionValue::String(mode_id.clone()),
            )
            .await
        {
            Ok(res) => return Ok(Some(res)),
            Err(cfg_err) => {
                return match client.set_mode(session_id, mode_id).await {
                    Ok(()) => Ok(None),
                    Err(mode_err) => Err(pick_fallback_error(cfg_err, mode_err)),
                };
            }
        }
    }
    client.set_mode(session_id, mode_id).await.map(|()| None)
}

pub(crate) async fn request_model_selection(
    client: &Arc<AcpClient>,
    session_id: String,
    model_config_id: Option<&str>,
    model_id: String,
) -> Result<Option<SetSessionConfigOptionResult>> {
    if let Some(config_id) = model_config_id {
        match client
            .set_config_option(
                session_id.clone(),
                config_id.to_string(),
                ConfigOptionValue::String(model_id.clone()),
            )
            .await
        {
            Ok(res) => return Ok(Some(res)),
            Err(cfg_err) => {
                return match client.set_model(session_id, model_id).await {
                    Ok(()) => Ok(None),
                    Err(model_err) => Err(pick_fallback_error(cfg_err, model_err)),
                };
            }
        }
    }
    client.set_model(session_id, model_id).await.map(|()| None)
}

/// Apply any `SessionConfigOption` value (select or boolean) via ACP `session/set_config_option`.
pub(crate) async fn apply_generic_config_option(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    config_id: String,
    value: ConfigOptionValue,
    logger: &mut Option<SessionLogger>,
) {
    let clean_id = sanitize_single_line(&config_id);
    match client
        .set_config_option(app.session_id.clone(), config_id.clone(), value.clone())
        .await
    {
        Ok(res) => {
            let prev_mode = app.current_mode.clone();
            let prev_model = app.current_model.clone();
            app.apply_config_option_result(&config_id, &value, res);
            if app.current_mode != prev_mode
                && let Some(log) = logger.as_mut()
            {
                let _ = log.append(&SessionRecord::ModeChange {
                    ts: unix_now(),
                    mode: app.current_mode.clone(),
                });
            }
            if app.current_model != prev_model
                && let Some(log) = logger.as_mut()
            {
                let _ = log.append(&SessionRecord::ModelChange {
                    ts: unix_now(),
                    model: app.current_model.clone(),
                });
            }
            let val_label = match &value {
                ConfigOptionValue::Bool(true) => "on".to_string(),
                ConfigOptionValue::Bool(false) => "off".to_string(),
                ConfigOptionValue::String(s) => sanitize_single_line(s),
            };
            app.items.push(ChatItem::SystemNotice(format!(
                "Config '{clean_id}' set to '{val_label}'."
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to update config '{clean_id}': {}",
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

fn reset_app_agent_fields(
    app: &mut AppState,
    label: &str,
    msg_format: crate::config::MessageFormat,
) {
    app.cancel_acp_interactions();
    app.agent_label = label.to_string();
    app.agent_name = sanitize_single_line(label);
    app.agent_version.clear();
    app.current_mode.clear();
    app.available_modes.clear();
    app.current_model.clear();
    app.available_models.clear();
    app.config_options.clear();
    app.reset_usage();
    app.reset_quota();
    app.message_format = msg_format;
    app.rebuild_slash_matcher();
}

/// Apply the selected agent preset to app and runtime state.
pub(crate) fn apply_agent_selection(
    label: &str,
    preset: AgentPreset,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
) {
    let msg_format = runtime_mgr.effective_message_format(&preset);
    runtime_mgr.set_active_agent(label.to_string(), preset);
    reset_app_agent_fields(app, label, msg_format);
}

/// Clear the active agent selection from app and runtime state.
pub(crate) fn clear_agent_selection(app: &mut AppState, runtime_mgr: &mut RuntimeManager) {
    let msg_format = runtime_mgr.default_message_format();
    runtime_mgr.clear_active_agent();
    reset_app_agent_fields(app, "", msg_format);
}

/// Apply the selected model, logging the change.
pub(crate) async fn apply_model_selection(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    model_id: String,
    logger: &mut Option<SessionLogger>,
) {
    let model_config_id = app.config_option_id("model").map(str::to_string);
    let res = request_model_selection(
        client,
        app.session_id.clone(),
        model_config_id.as_deref(),
        model_id.clone(),
    )
    .await;
    match res {
        Ok(opt_res) => {
            app.apply_model_result(&model_id, opt_res);
            if let Some(log) = logger.as_mut() {
                let _ = log.append(&SessionRecord::ModelChange {
                    ts: unix_now(),
                    model: app.current_model.clone(),
                });
            }
            app.items.push(ChatItem::SystemNotice(format!(
                "Model switched to '{}'.",
                app.current_model
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to switch model: {}",
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

pub(crate) const MAX_ATTACH_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_PENDING_ATTACHMENTS: usize = 8;
const MAX_MENTIONED_FILES: usize = 8;

fn image_mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn audio_mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "wav" => Some("audio/wav"),
        "mp3" => Some("audio/mpeg"),
        "ogg" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "m4a" => Some("audio/mp4"),
        _ => None,
    }
}

fn guess_mime_type(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    if let Some(m) = image_mime_for_ext(&ext).or_else(|| audio_mime_for_ext(&ext)) {
        return Some(m.to_string());
    }
    let m = match ext.as_str() {
        "rs" => "text/x-rust",
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "ts" | "tsx" => "text/typescript",
        "js" | "jsx" => "text/javascript",
        "py" => "text/x-python",
        "c" | "h" => "text/x-c",
        "cpp" | "hpp" | "cc" => "text/x-c++",
        "go" => "text/x-go",
        "txt" | "log" | "sh" => "text/plain",
        _ => return None,
    };
    Some(m.to_string())
}

fn read_bounded_attachment(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX_ATTACH_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_ATTACH_BYTES {
        return Err(anyhow!(
            "Attachment '{}' exceeds {} MiB limit",
            path.display(),
            MAX_ATTACH_BYTES / (1024 * 1024)
        ));
    }
    Ok(buf)
}

fn file_mtime_iso(path: &Path) -> Option<String> {
    let secs = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format_unix_iso8601(secs))
}

/// Async wrapper offloading attachment file reading and base64 encoding off Tokio workers.
pub(crate) async fn build_attachment_from_path_async(
    repo: RepoContext,
    raw_path: String,
    caps: PromptCapabilities,
) -> Result<PendingAttachment> {
    tokio::task::spawn_blocking(move || build_attachment_from_path(&repo, &raw_path, &caps))
        .await
        .map_err(|e| anyhow!("Attachment task panicked: {e}"))?
}

/// Build a capability-checked `PendingAttachment` from a repository-contained file path.
pub(crate) fn build_attachment_from_path(
    repo: &RepoContext,
    raw_path: &str,
    caps: &PromptCapabilities,
) -> Result<PendingAttachment> {
    let trimmed = raw_path.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return Err(anyhow!("Usage: /attach <path> or /attach clear"));
    }
    let resolved = repo.resolve_safe_path(trimmed)?;
    if repo.is_git_internal_path(&resolved) {
        return Err(anyhow!("Access to .git/ internals is forbidden"));
    }
    if !resolved.is_file() {
        return Err(anyhow!(
            "Not a regular file: {}",
            repo.relative_display(&resolved)
        ));
    }
    let rel = repo.relative_display(&resolved);
    let uri = format!("file://{}", resolved.display());
    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let annotations = Some(PromptAnnotations {
        audience: Some(vec!["assistant".to_string()]),
        priority: Some(0.8),
        last_modified: file_mtime_iso(&resolved),
    });

    if let Some(mime) = image_mime_for_ext(&ext) {
        if !caps.image {
            return Err(anyhow!(
                "Active ACP agent does not advertise promptCapabilities.image"
            ));
        }
        let bytes = read_bounded_attachment(&resolved)?;
        return Ok(PendingAttachment {
            label: format!("{rel} (image, {} bytes)", bytes.len()),
            block: PromptBlock::Image {
                data: encode_base64(&bytes),
                mime_type: mime.to_string(),
                uri: Some(uri),
                annotations,
            },
        });
    }

    if let Some(mime) = audio_mime_for_ext(&ext) {
        if !caps.audio {
            return Err(anyhow!(
                "Active ACP agent does not advertise promptCapabilities.audio"
            ));
        }
        let bytes = read_bounded_attachment(&resolved)?;
        return Ok(PendingAttachment {
            label: format!("{rel} (audio, {} bytes)", bytes.len()),
            block: PromptBlock::Audio {
                data: encode_base64(&bytes),
                mime_type: mime.to_string(),
                annotations,
            },
        });
    }

    if caps.embedded_context {
        let bytes = read_bounded_attachment(&resolved)?;
        let len = bytes.len();
        let mime_type = guess_mime_type(&resolved);
        let resource = match String::from_utf8(bytes) {
            Ok(text) => EmbeddedResourceContent::Text {
                uri,
                mime_type: mime_type.or_else(|| Some("text/plain".to_string())),
                text,
            },
            Err(e) => EmbeddedResourceContent::Blob {
                uri,
                mime_type: mime_type.or_else(|| Some("application/octet-stream".to_string())),
                blob: encode_base64(e.as_bytes()),
            },
        };
        return Ok(PendingAttachment {
            label: format!("{rel} (embedded, {len} bytes)"),
            block: PromptBlock::EmbeddedResource {
                resource,
                annotations,
            },
        });
    }

    Err(anyhow!(
        "Agent does not advertise promptCapabilities.embeddedContext; reference @{rel} via MCP repo_read instead"
    ))
}

fn collect_at_file_mentions(repo: &RepoContext, prompt_text: &str) -> Vec<(String, PathBuf, u64)> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for tok in prompt_text.split_whitespace() {
        let Some(after_at) = tok.strip_prefix('@') else {
            continue;
        };
        let clean = after_at.trim_end_matches([',', '.', ':', ';', ')', '>', ']']);
        if clean.is_empty() {
            continue;
        }
        let Ok(resolved) = repo.resolve_safe_path(clean) else {
            continue;
        };
        if repo.is_git_internal_path(&resolved) || !resolved.is_file() {
            continue;
        }
        let rel = repo.relative_display(&resolved);
        if seen.contains(&rel) {
            continue;
        }
        let size = std::fs::metadata(&resolved).map(|m| m.len()).unwrap_or(0);
        seen.push(rel.clone());
        out.push((rel, resolved, size));
        if out.len() >= MAX_MENTIONED_FILES {
            break;
        }
    }
    out
}

/// Assemble outgoing `PromptBlock` entries for `session/prompt`, referencing
/// `@path` mentions via MCP `repo_read`, attaching staged `/attach` items, and
/// applying `PromptCapabilities` gating.
pub(crate) fn build_prompt_blocks_for_submit(
    app: &mut AppState,
    prompt_text: &str,
    mut wire_prompt: String,
    caps: &PromptCapabilities,
) -> (Vec<PromptBlock>, Vec<String>) {
    let mentions = collect_at_file_mentions(&app.repo, prompt_text);

    if !mentions.is_empty() {
        let paths: Vec<&str> = mentions.iter().map(|(rel, _, _)| rel.as_str()).collect();
        wire_prompt.push_str(&format!(
            "\n\n[Referenced repository files (read via MCP `repo_read`): {}]",
            paths.join(", ")
        ));
    }

    let mut blocks = vec![PromptBlock::text(wire_prompt)];
    for att in app.pending_attachments.drain(..) {
        blocks.push(att.block);
    }

    filter_prompt_blocks_for_capabilities(blocks, caps)
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_actions.rs"]
mod tests;
