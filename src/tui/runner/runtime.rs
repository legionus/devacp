// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::{AcpClient, AcpEvent, boot_agent_reusing_mcp};
use crate::acp::protocol::{InitializeResult, McpServerConfig};
use crate::checkpoint::{CheckpointManager, RollbackError, RollbackReport};
use crate::config::{AgentPreset, AgentRuntime, ClipboardCommand, McpTransportMode, MessageFormat};
use crate::sandbox::jobs::SandboxJobRegistry;
use crate::sandbox::{AtomicSandboxState, SandboxConfig, SandboxLiveState, SandboxSession};
use crate::mcp::gate::{ChannelPermissionGate, McpApprovalEnvelope};
use crate::mcp::http::EmbeddedHttpMcp;
use crate::mcp::tools::{McpStoreContext, McpToolContext};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::sessions::{LoadedSession, SessionLogger};
use crate::tui::app::{AppState, ChatFocus};
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::TuiMcpOptions;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::{Mutex, mpsc};

pub(crate) struct RepoRuntime {
    pub(crate) repo: RepoContext,
    pub(crate) agent_label: String,
    pub(crate) runtime_kind: AgentRuntime,
    pub(crate) client: Arc<AcpClient>,
    pub(crate) event_rx: mpsc::UnboundedReceiver<AcpEvent>,
    pub(crate) mcp_approval_rx: mpsc::UnboundedReceiver<McpApprovalEnvelope>,
    pub(crate) init: InitializeResult,
    pub(crate) attached_servers: Vec<McpServerConfig>,
    pub(crate) mcp_label: String,
    pub(crate) mcp_server: Option<EmbeddedHttpMcp>,
    pub(crate) mcp_call_count: Option<Arc<AtomicU64>>,
    pub(crate) checkpoints: Arc<Mutex<CheckpointManager>>,
    pub(crate) sandbox_session: Option<Arc<Mutex<SandboxSession>>>,
    pub(crate) sandbox_jobs: Option<Arc<SandboxJobRegistry>>,
    pub(crate) sandbox_state: Option<AtomicSandboxState>,
    pub(crate) approval_tx: mpsc::UnboundedSender<McpApprovalEnvelope>,
}

pub(crate) struct PreservedRepoInfra {
    pub(crate) mcp_server: Option<EmbeddedHttpMcp>,
    pub(crate) mcp_approval_rx: mpsc::UnboundedReceiver<McpApprovalEnvelope>,
    pub(crate) approval_tx: mpsc::UnboundedSender<McpApprovalEnvelope>,
    pub(crate) checkpoints: Arc<Mutex<CheckpointManager>>,
    pub(crate) sandbox_session: Option<Arc<Mutex<SandboxSession>>>,
    pub(crate) sandbox_jobs: Option<Arc<SandboxJobRegistry>>,
    pub(crate) sandbox_state: Option<AtomicSandboxState>,
}

impl RepoRuntime {
    pub(crate) async fn shutdown(self) {
        self.client.shutdown().await;
        if let Some(srv) = self.mcp_server {
            srv.shutdown().await;
        }
        // Abort background env jobs first: they hold the session mutex for the
        // whole build, so shutting the session down first would block until the
        // running command finishes. Aborting kills children via kill_on_drop.
        if let Some(sandbox_jobs) = self.sandbox_jobs {
            sandbox_jobs.abort_all().await;
        }
        if let Some(sandbox_sess) = self.sandbox_session {
            sandbox_sess.lock().await.shutdown().await;
        }
    }
}

pub(crate) enum RuntimeState {
    Idle,
    Connecting {
        repo_root: PathBuf,
        agent_label: String,
        generation: u64,
    },
    Ready(Box<RepoRuntime>),
    Error {
        repo_root: PathBuf,
        #[allow(dead_code)]
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuntimeBootError {
    pub(crate) summary: String,
    pub(crate) details: String,
}

impl RuntimeBootError {
    pub(crate) fn from_error(err: anyhow::Error) -> Self {
        let details = sanitize_terminal_text(&format!("{err:#}"));
        let summary = details
            .lines()
            .map(sanitize_single_line)
            .find(|l| !l.is_empty())
            .unwrap_or_else(|| "Agent failed to start".to_string());
        Self { summary, details }
    }
}

pub(crate) struct RuntimeBootMsg {
    pub(crate) generation: u64,
    pub(crate) repo_root: PathBuf,
    pub(crate) result: std::result::Result<RepoRuntime, RuntimeBootError>,
}

pub(crate) struct PipeDoneMsg {
    pub(crate) session_id: Option<String>,
    pub(crate) summary: String,
}

pub(crate) struct RuntimeManager {
    pub(crate) state: RuntimeState,
    generation: u64,
    pub(crate) agent_label: String,
    preset: AgentPreset,
    pub(crate) presets: BTreeMap<String, AgentPreset>,
    default_message_format: MessageFormat,
    pub(crate) clipboard_command: Option<ClipboardCommand>,
    mcp_opts: TuiMcpOptions,
    pub(crate) store_ctx: Option<McpStoreContext>,
    pub(crate) refs: Arc<RefRepoRegistry>,
    pub(crate) sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
    config_path: Option<PathBuf>,
    boot_tx: mpsc::UnboundedSender<RuntimeBootMsg>,
    pub(crate) pipe_tx: mpsc::UnboundedSender<PipeDoneMsg>,
    pub(crate) pending_action: Option<PendingChatAction>,
}

impl RuntimeManager {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        agent_label: String,
        preset: AgentPreset,
        presets: BTreeMap<String, AgentPreset>,
        default_message_format: MessageFormat,
        clipboard_command: Option<ClipboardCommand>,
        mcp_opts: TuiMcpOptions,
        store_ctx: Option<McpStoreContext>,
        refs: Arc<RefRepoRegistry>,
        sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
        config_path: Option<PathBuf>,
        boot_tx: mpsc::UnboundedSender<RuntimeBootMsg>,
        pipe_tx: mpsc::UnboundedSender<PipeDoneMsg>,
    ) -> Self {
        Self {
            state: RuntimeState::Idle,
            generation: 0,
            agent_label,
            preset,
            presets,
            default_message_format,
            clipboard_command,
            mcp_opts,
            store_ctx,
            refs,
            sandbox_cfg,
            config_path,
            boot_tx,
            pipe_tx,
            pending_action: None,
        }
    }

    pub(crate) fn effective_message_format(&self, preset: &AgentPreset) -> MessageFormat {
        preset.message_format.unwrap_or(self.default_message_format)
    }

    pub(crate) fn set_active_agent(&mut self, label: String, preset: AgentPreset) {
        self.agent_label = label.clone();
        self.preset = preset;
        if let Some(ctx) = self.store_ctx.as_ref() {
            ctx.set_agent_label(&label);
        }
    }

    /// Replace the active sandbox configuration. The next repo boot rebuilds
    /// the `SandboxSession` from this value (callers must not preserve old
    /// sandbox infra when switching).
    pub(crate) fn set_sandbox_cfg(&mut self, cfg: Option<(String, Arc<SandboxConfig>)>) {
        self.sandbox_cfg = cfg;
    }

    /// Switch the active sandbox preset on the current repo, rebuilding the
    /// runtime without preserving the old sandbox session/jobs (they belong to
    /// the previous sandbox). MCP infra and checkpoints are preserved.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn switch_sandbox_preserving_infra(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        if let Some(mut preserved) = self
            .take_preserved_infra_closing_agent(
                &repo.root,
                app,
                logger,
                delete_agent_session_on_exit,
            )
            .await
        {
            // Drop the old sandbox infra so `boot_repo_runtime` recreates it
            // from the new `sandbox_cfg`.
            preserved.sandbox_session = None;
            preserved.sandbox_jobs = None;
            preserved.sandbox_state = None;
            self.spawn_repo_boot(repo, app, Some(preserved));
        } else {
            self.ensure_repo_connected(repo, app, logger, delete_agent_session_on_exit)
                .await;
        }
    }

    pub(crate) fn current_runtime_repo_root(&self) -> Option<PathBuf> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(rt.repo.root.clone()),
            RuntimeState::Connecting { repo_root, .. }
            | RuntimeState::Error { repo_root, .. } => Some(repo_root.clone()),
            RuntimeState::Idle => None,
        }
    }

    pub(crate) fn ready_for(&self, repo_root: &PathBuf) -> bool {
        matches!(
            &self.state,
            RuntimeState::Ready(rt)
                if &rt.repo.root == repo_root && rt.agent_label == self.agent_label
        )
    }

    pub(crate) fn connecting_for(&self, repo_root: &PathBuf) -> bool {
        matches!(
            &self.state,
            RuntimeState::Connecting { repo_root: r, agent_label: a, .. }
                if r == repo_root && a == &self.agent_label
        )
    }

    pub(crate) fn ready_client(&self) -> Option<Arc<AcpClient>> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(Arc::clone(&rt.client)),
            _ => None,
        }
    }

    pub(crate) fn isolated_workspace_hint(&self) -> Option<String> {
        let RuntimeState::Ready(rt) = &self.state else {
            return None;
        };
        if rt.mcp_label == "off" {
            return None;
        }
        crate::sessions::build_isolated_workspace_hint(
            rt.runtime_kind,
            self.mcp_opts.access,
            !self.refs.is_empty(),
            self.sandbox_cfg.is_some(),
        )
    }

    pub(crate) async fn finish_active_turn_checkpoint(&self) {
        if let RuntimeState::Ready(rt) = &self.state {
            rt.checkpoints.lock().await.finish_turn();
        }
    }

    pub(crate) async fn rollback_latest_checkpoint(
        &self,
        force: bool,
    ) -> std::result::Result<RollbackReport, RollbackError> {
        let RuntimeState::Ready(rt) = &self.state else {
            return Err(RollbackError::Empty);
        };
        let mut guard = rt.checkpoints.lock().await;
        guard.rollback_latest(force)
    }

    /// Synchronize cockpit status bar counters from the active runtime without
    /// spawning subprocesses in the hot draw path.
    pub(crate) async fn sync_cockpit_status(&self, app: &mut AppState) {
        app.git_status_summary = app
            .repo
            .query_worktree_status()
            .and_then(|s| s.format_compact());
        app.mcp_access = self.mcp_opts.access;
        app.refs_count = self.refs.len();
        app.sandbox_name = self.sandbox_cfg.as_ref().map(|(n, _)| n.clone());

        if let RuntimeState::Ready(rt) = &self.state {
            app.checkpoint_count = rt.checkpoints.lock().await.list().len();
            app.sandbox_state_handle = rt.sandbox_state.clone();
            app.sandbox_state = app.current_sandbox_state();
        } else {
            app.checkpoint_count = 0;
            app.sandbox_state_handle = None;
            app.sandbox_state = SandboxLiveState::Idle;
        }
    }

    pub(crate) async fn close_active_session_and_shutdown(
        &mut self,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        crate::tui::runner::events::flush_unlogged_items(app, logger);
        app.is_generating = false;

        let old = std::mem::replace(&mut self.state, RuntimeState::Idle);
        if let RuntimeState::Ready(rt) = old {
            if !app.session_id.is_empty() {
                let agent_deleted = if delete_agent_session_on_exit
                    && rt.init.supports_session_delete()
                {
                    rt.client
                        .session_delete(app.session_id.clone())
                        .await
                        .is_ok()
                } else {
                    false
                };
                if let Some(log) = logger.as_mut() {
                    let _ = log.mark_end(agent_deleted);
                }
            }
            rt.shutdown().await;
        }
        *logger = None;
        app.detach_agent_runtime("idle".to_string());
    }

    /// Close the active agent session and shut down only the ACP agent process/container
    /// when switching agents on the same repository, returning preserved infra
    /// (`EmbeddedHttpMcp`, approval channel, `CheckpointManager`, `SandboxSession`).
    pub(crate) async fn take_preserved_infra_closing_agent(
        &mut self,
        repo_root: &PathBuf,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) -> Option<PreservedRepoInfra> {
        let same_ready_repo = matches!(
            &self.state,
            RuntimeState::Ready(rt) if &rt.repo.root == repo_root
        );
        if !same_ready_repo {
            return None;
        }

        crate::tui::runner::events::flush_unlogged_items(app, logger);
        app.is_generating = false;

        let RuntimeState::Ready(rt) = std::mem::replace(&mut self.state, RuntimeState::Idle) else {
            return None;
        };

        if !app.session_id.is_empty() {
            let agent_deleted = if delete_agent_session_on_exit && rt.init.supports_session_delete()
            {
                rt.client
                    .session_delete(app.session_id.clone())
                    .await
                    .is_ok()
            } else {
                false
            };
            if let Some(log) = logger.as_mut() {
                let _ = log.mark_end(agent_deleted);
            }
        }
        *logger = None;
        rt.client.shutdown().await;
        app.detach_agent_runtime("switching...".to_string());

        Some(PreservedRepoInfra {
            mcp_server: rt.mcp_server,
            mcp_approval_rx: rt.mcp_approval_rx,
            approval_tx: rt.approval_tx,
            checkpoints: rt.checkpoints,
            sandbox_session: rt.sandbox_session,
            sandbox_jobs: rt.sandbox_jobs,
            sandbox_state: rt.sandbox_state,
        })
    }

    pub(crate) async fn switch_agent_preserving_infra(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        if let Some(preserved) = self
            .take_preserved_infra_closing_agent(
                &repo.root,
                app,
                logger,
                delete_agent_session_on_exit,
            )
            .await
        {
            self.spawn_repo_boot(repo, app, Some(preserved));
        } else {
            self.ensure_repo_connected(repo, app, logger, delete_agent_session_on_exit)
                .await;
        }
    }

    pub(crate) async fn ensure_repo_connected(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        if self.ready_for(&repo.root) || self.connecting_for(&repo.root) {
            return;
        }

        self.close_active_session_and_shutdown(app, logger, delete_agent_session_on_exit)
            .await;

        self.spawn_repo_boot(repo, app, None);
    }

    fn spawn_repo_boot(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        preserved: Option<PreservedRepoInfra>,
    ) {
        self.generation += 1;
        let generation = self.generation;
        let repo_root = repo.root.clone();
        let agent_label = self.agent_label.clone();
        self.state = RuntimeState::Connecting {
            repo_root: repo_root.clone(),
            agent_label: agent_label.clone(),
            generation,
        };
        app.agent_status = "connecting...".to_string();

        let preset = self.preset.clone();
        let enabled = self.mcp_opts.enabled;
        let transport = self.mcp_opts.transport;
        let bind = self.mcp_opts.bind.clone();
        let advertise_url = self.mcp_opts.advertise_url.clone();
        let tool_ctx = McpToolContext {
            store: self.store_ctx.clone(),
            refs: Arc::clone(&self.refs),
            access_mode: self.mcp_opts.access,
            ..Default::default()
        };
        let sandbox_cfg = self.sandbox_cfg.clone();
        let config_path = self.config_path.clone();
        let tx = self.boot_tx.clone();

        tokio::spawn(async move {
            let result = boot_repo_runtime(
                repo,
                agent_label,
                &preset,
                enabled,
                transport,
                &bind,
                advertise_url.as_deref(),
                tool_ctx,
                sandbox_cfg,
                config_path.as_deref(),
                preserved,
            )
            .await;
            let _ = tx.send(RuntimeBootMsg {
                generation,
                repo_root,
                result,
            });
        });
    }
}

pub(crate) enum RuntimeChannelEvent {
    Acp(Option<AcpEvent>),
    McpApproval(McpApprovalEnvelope),
}

pub(crate) async fn recv_runtime_event(
    state: &mut RuntimeState,
    allow_mcp_approval: bool,
) -> RuntimeChannelEvent {
    match state {
        RuntimeState::Ready(rt) => {
            tokio::select! {
                ev = rt.event_rx.recv() => RuntimeChannelEvent::Acp(ev),
                maybe_req = rt.mcp_approval_rx.recv(), if allow_mcp_approval => {
                    match maybe_req {
                        Some(env) => RuntimeChannelEvent::McpApproval(env),
                        None => std::future::pending().await,
                    }
                }
            }
        }
        _ => std::future::pending().await,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn boot_repo_runtime(
    repo: RepoContext,
    agent_label: String,
    preset: &AgentPreset,
    mcp_enabled: bool,
    mcp_transport: McpTransportMode,
    mcp_bind: &str,
    mcp_advertise_url: Option<&str>,
    mut tool_ctx: McpToolContext,
    sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
    config_path: Option<&std::path::Path>,
    preserved: Option<PreservedRepoInfra>,
) -> std::result::Result<RepoRuntime, RuntimeBootError> {
    let repo_arc = Arc::new(repo.clone());
    let (existing_mcp, mcp_approval_rx, approval_tx, checkpoints, sandbox_session, sandbox_jobs, sandbox_state) =
        match preserved {
            Some(p) => (
                p.mcp_server,
                p.mcp_approval_rx,
                p.approval_tx,
                p.checkpoints,
                p.sandbox_session,
                p.sandbox_jobs,
                p.sandbox_state,
            ),
            None => {
                let checkpoints =
                    Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo_arc))));
                let (sandbox_session, sandbox_jobs, sandbox_state) = match sandbox_cfg {
                    Some((sandbox_name, cfg)) => {
                        let sess = SandboxSession::new(
                            sandbox_name,
                            cfg,
                            Arc::clone(&repo_arc),
                            Arc::clone(&tool_ctx.refs),
                        );
                        let state = sess.state_handle();
                        (
                            Some(Arc::new(Mutex::new(sess))),
                            Some(Arc::new(SandboxJobRegistry::new())),
                            Some(state),
                        )
                    }
                    None => (None, None, None),
                };
                let (approval_tx, mcp_approval_rx) = mpsc::unbounded_channel();
                (
                    None,
                    mcp_approval_rx,
                    approval_tx,
                    checkpoints,
                    sandbox_session,
                    sandbox_jobs,
                    sandbox_state,
                )
            }
        };
    tool_ctx.permission_gate = Arc::new(ChannelPermissionGate::new(approval_tx.clone()));
    tool_ctx.checkpoints = Some(Arc::clone(&checkpoints));
    tool_ctx.sandbox_session = sandbox_session.clone();
    tool_ctx.sandbox_jobs = sandbox_jobs.clone();

    let booted = boot_agent_reusing_mcp(
        repo_arc,
        &agent_label,
        preset,
        mcp_enabled,
        mcp_transport,
        mcp_bind,
        mcp_advertise_url,
        tool_ctx,
        config_path,
        existing_mcp,
    )
    .await
    .map_err(RuntimeBootError::from_error)?;

    Ok(RepoRuntime {
        repo,
        agent_label,
        runtime_kind: preset.runtime,
        client: booted.client,
        event_rx: booted.event_rx,
        mcp_approval_rx,
        init: booted.init,
        attached_servers: booted.attached.servers,
        mcp_label: booted.attached.label,
        mcp_server: booted.attached.server,
        mcp_call_count: booted.attached.call_count,
        checkpoints,
        sandbox_session,
        sandbox_jobs,
        sandbox_state,
        approval_tx,
    })
}

/// Resolve which agent preset a saved session should resume with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SavedAgentResolution {
    KeepCurrent,
    SwitchTo(String, Box<AgentPreset>),
    MissingPreset(String),
}

pub(crate) fn resolve_saved_session_agent(
    saved_agent: Option<&str>,
    current_agent: &str,
    presets: &BTreeMap<String, AgentPreset>,
) -> SavedAgentResolution {
    let Some(raw) = saved_agent else {
        return SavedAgentResolution::KeepCurrent;
    };
    if raw.trim().is_empty() || raw == current_agent {
        return SavedAgentResolution::KeepCurrent;
    }
    if let Some(preset) = presets.get(raw) {
        SavedAgentResolution::SwitchTo(raw.to_string(), Box::new(preset.clone()))
    } else {
        SavedAgentResolution::MissingPreset(sanitize_single_line(raw))
    }
}

/// Attach a loaded session record to the app state when resuming.
pub(crate) fn populate_app_from_loaded(app: &mut AppState, loaded: &LoadedSession) {
    app.items = loaded.items.clone();
    app.transcript_cache.invalidate_all();
    app.flushed_item_count = app.items.len();
    app.devacp_session_id = Some(loaded.id.clone());
    app.active_parent_session_id = loaded.parent_session_id.clone();
    app.session_title = if loaded.title.is_empty() {
        None
    } else {
        Some(loaded.title.clone())
    };
    app.pending_replay_context = None;
    app.pending_workspace_hint = None;
    app.chat_focus = ChatFocus::Input;
    app.close_pipe_prompt();
    app.selected_message_key = None;
    app.selection_pinned = true;
    app.needs_acp_rebuild = false;
    app.scroll_offset = 0;
    app.auto_scroll = true;
    // Full transcript is resident after a resume load.
    app.window_start_seq = app.min_resident_seq();
}