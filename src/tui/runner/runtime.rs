// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::boot::{McpAttachOptions, boot_agent_reusing_mcp_cancellable};
use crate::acp::client::{AcpClient, AcpEvent};
use crate::acp::types::{InitializeResult, McpServerSpec};
use crate::agents::build_config::AgentBuildConfig;
use crate::agents::probe::ProbeSnapshot;
use crate::checkpoint::{CheckpointManager, RollbackError, RollbackReport};
use crate::config::{
    AgentPreset, AgentRuntime, ClipboardCommand, McpAccessMode, MessageFormat, ProjectConfig,
    resolve_refs_for_repo, resolve_sandbox_allow_commands_for_repo, resolve_sandbox_for_repo,
    resolve_skills_for_repo,
};
use crate::lifecycle::{DEFAULT_MAX_AUTO_RESTARTS, DEFAULT_RESTART_WINDOW, RestartBudget};
use crate::mcp::gate::{ChannelPermissionGate, McpApprovalEnvelope, McpPermissionPolicy};
use crate::mcp::http::EmbeddedHttpMcp;
use crate::mcp::tools::{McpStoreContext, McpToolContext};
use crate::refs::{RefRepoConfig, RefRepoRegistry};
use crate::repo::RepoContext;
use crate::sandbox::{
    ActiveSandbox, AtomicSandboxState, SandboxConfig, SandboxLiveState, SandboxPlatform,
    SandboxStartError, SharedSandbox, SharedSandboxPlatform, new_shared_sandbox,
};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::sessions::{LoadedSession, SessionLogger};
use crate::skills::SkillRegistry;
use crate::tool_display::McpToolEvent;
use crate::tui::app::{AppState, ChatFocus, RefOption};
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::TuiMcpOptions;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::{Mutex, mpsc, watch};

pub(crate) struct RepoRuntime {
    pub(crate) repo: RepoContext,
    pub(crate) agent_label: String,
    pub(crate) runtime_kind: AgentRuntime,
    pub(crate) client: Arc<AcpClient>,
    pub(crate) event_rx: mpsc::Receiver<AcpEvent>,
    pub(crate) mcp_approval_rx: mpsc::Receiver<McpApprovalEnvelope>,
    pub(crate) mcp_tool_rx: mpsc::Receiver<McpToolEvent>,
    pub(crate) init: InitializeResult,
    pub(crate) attached_servers: Vec<McpServerSpec>,
    pub(crate) mcp_label: String,
    pub(crate) mcp_server: Option<EmbeddedHttpMcp>,
    pub(crate) mcp_call_count: Option<Arc<AtomicU64>>,
    pub(crate) checkpoints: Arc<Mutex<CheckpointManager>>,
    pub(crate) sandbox: SharedSandbox,
    pub(crate) sandbox_state: Option<AtomicSandboxState>,
    pub(crate) sandbox_platform: Option<SharedSandboxPlatform>,
    pub(crate) approval_tx: mpsc::Sender<McpApprovalEnvelope>,
    pub(crate) mcp_tool_tx: mpsc::Sender<McpToolEvent>,
    pub(crate) mcp_policy: Arc<std::sync::RwLock<McpPermissionPolicy>>,
}

pub(crate) struct PreservedRepoInfra {
    pub(crate) mcp_server: Option<EmbeddedHttpMcp>,
    pub(crate) mcp_approval_rx: mpsc::Receiver<McpApprovalEnvelope>,
    pub(crate) approval_tx: mpsc::Sender<McpApprovalEnvelope>,
    pub(crate) mcp_tool_rx: mpsc::Receiver<McpToolEvent>,
    pub(crate) mcp_tool_tx: mpsc::Sender<McpToolEvent>,
    pub(crate) mcp_policy: Arc<std::sync::RwLock<McpPermissionPolicy>>,
    pub(crate) checkpoints: Arc<Mutex<CheckpointManager>>,
    pub(crate) sandbox: SharedSandbox,
    pub(crate) sandbox_state: Option<AtomicSandboxState>,
    pub(crate) sandbox_platform: Option<SharedSandboxPlatform>,
}

impl PreservedRepoInfra {
    pub(crate) async fn shutdown(self) {
        if let Some(srv) = self.mcp_server {
            srv.shutdown().await;
        }
        let active = {
            let mut guard = self.sandbox.write().await;
            guard.take()
        };
        if let Some(active) = active {
            active.shutdown().await;
        }
    }
}

impl RepoRuntime {
    pub(crate) async fn shutdown(self) {
        self.client.shutdown().await;
        if let Some(srv) = self.mcp_server {
            srv.shutdown().await;
        }
        // Abort background startup/exec jobs and tear down the active sandbox.
        let active = {
            let mut guard = self.sandbox.write().await;
            guard.take()
        };
        if let Some(active) = active {
            active.shutdown().await;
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

/// Static defaults and trusted per-repo project bindings used to
/// automatically select sandboxes, `sandbox_prepare` overrides, and reference
/// trees when connecting or switching repositories in the cockpit.
#[derive(Clone, Default)]
pub(crate) struct ProjectRuntimeDefaults {
    pub projects: BTreeMap<String, ProjectConfig>,
    pub sandboxes: BTreeMap<String, SandboxConfig>,
    pub default_sandbox: Option<String>,
    pub cli_sandbox: Option<String>,
    pub base_refs: BTreeMap<String, RefRepoConfig>,
    pub cli_refs: Vec<(String, PathBuf)>,
    pub base_skills_dir: Option<PathBuf>,
    pub base_sandbox_allow_commands: Vec<Vec<String>>,
}

struct ActiveBoot {
    generation: u64,
    cancel_tx: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
}

pub(crate) struct RuntimeManager {
    pub(crate) state: RuntimeState,
    generation: u64,
    auth_attempt_seq: u64,
    active_auth_attempt_id: Option<u64>,
    active_boot: Option<ActiveBoot>,
    cleanup_tasks: Vec<tokio::task::JoinHandle<()>>,
    pub(crate) agent_label: String,
    preset: Option<AgentPreset>,
    pub(crate) presets: BTreeMap<String, AgentPreset>,
    pub(crate) container_build: AgentBuildConfig,
    pub(crate) sourced_globs: Vec<(PathBuf, String)>,
    pub(crate) probe_snapshot: Option<ProbeSnapshot>,
    pub(crate) pending_start_repo: Option<RepoContext>,
    default_message_format: MessageFormat,
    pub(crate) clipboard_command: Option<ClipboardCommand>,
    pub(crate) mcp_opts: TuiMcpOptions,
    pub(crate) store_ctx: Option<McpStoreContext>,
    pub(crate) refs: Arc<RefRepoRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
    pub(crate) sandbox_allow_commands: Vec<Vec<String>>,
    pub(crate) project_defaults: ProjectRuntimeDefaults,
    pub(crate) config_path: Option<PathBuf>,
    restart_budget: RestartBudget,
    boot_tx: mpsc::Sender<RuntimeBootMsg>,
    pub(crate) pipe_tx: mpsc::Sender<PipeDoneMsg>,
    inline_cmd_task: Option<tokio::task::JoinHandle<()>>,
    sandbox_err_tx: mpsc::Sender<SandboxStartError>,
    pub(crate) pending_action: Option<PendingChatAction>,
}

/// Configuration required to initialize [`RuntimeManager`].
pub(crate) struct RuntimeManagerConfig {
    pub(crate) agent_label: String,
    pub(crate) preset: Option<AgentPreset>,
    pub(crate) presets: BTreeMap<String, AgentPreset>,
    pub(crate) container_build: AgentBuildConfig,
    pub(crate) sourced_globs: Vec<(PathBuf, String)>,
    pub(crate) default_message_format: MessageFormat,
    pub(crate) clipboard_command: Option<ClipboardCommand>,
    pub(crate) mcp_opts: TuiMcpOptions,
    pub(crate) store_ctx: Option<McpStoreContext>,
    pub(crate) refs: Arc<RefRepoRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
    pub(crate) project_defaults: ProjectRuntimeDefaults,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) boot_tx: mpsc::Sender<RuntimeBootMsg>,
    pub(crate) pipe_tx: mpsc::Sender<PipeDoneMsg>,
    pub(crate) sandbox_err_tx: mpsc::Sender<SandboxStartError>,
}

impl RuntimeManager {
    pub(crate) fn new(cfg: RuntimeManagerConfig) -> Self {
        let sandbox_allow_commands = cfg.project_defaults.base_sandbox_allow_commands.clone();
        Self {
            state: RuntimeState::Idle,
            generation: 0,
            auth_attempt_seq: 0,
            active_auth_attempt_id: None,
            active_boot: None,
            cleanup_tasks: Vec::new(),
            agent_label: cfg.agent_label,
            preset: cfg.preset,
            presets: cfg.presets,
            container_build: cfg.container_build,
            sourced_globs: cfg.sourced_globs,
            probe_snapshot: None,
            pending_start_repo: None,
            default_message_format: cfg.default_message_format,
            clipboard_command: cfg.clipboard_command,
            mcp_opts: cfg.mcp_opts,
            store_ctx: cfg.store_ctx,
            refs: cfg.refs,
            skills: cfg.skills,
            sandbox_cfg: cfg.sandbox_cfg,
            sandbox_allow_commands,
            project_defaults: cfg.project_defaults,
            config_path: cfg.config_path,
            restart_budget: RestartBudget::new(DEFAULT_MAX_AUTO_RESTARTS, DEFAULT_RESTART_WINDOW),
            boot_tx: cfg.boot_tx,
            pipe_tx: cfg.pipe_tx,
            inline_cmd_task: None,
            sandbox_err_tx: cfg.sandbox_err_tx,
            pending_action: None,
        }
    }

    pub(crate) fn effective_message_format(&self, preset: &AgentPreset) -> MessageFormat {
        preset.message_format.unwrap_or(self.default_message_format)
    }

    pub(crate) fn default_message_format(&self) -> MessageFormat {
        self.default_message_format
    }

    pub(crate) fn active_preset(&self) -> Option<&AgentPreset> {
        self.preset.as_ref()
    }

    pub(crate) fn has_active_agent(&self) -> bool {
        self.preset.is_some() && !matches!(self.state, RuntimeState::Error { .. })
    }

    pub(crate) fn allow_auto_restart(&mut self) -> bool {
        self.restart_budget.allow_now()
    }

    pub(crate) fn reset_restart_budget(&mut self) {
        self.restart_budget.reset();
    }

    pub(crate) fn has_terminal_login(&self) -> bool {
        self.preset
            .as_ref()
            .is_some_and(|p| !p.login_args.is_empty())
    }

    pub(crate) fn set_active_agent(&mut self, label: String, preset: AgentPreset) {
        self.agent_label = label.clone();
        self.preset = Some(preset);
        if let Some(ctx) = self.store_ctx.as_ref() {
            ctx.set_agent_label(&label);
        }
    }

    pub(crate) fn clear_active_agent(&mut self) {
        self.agent_label.clear();
        self.preset = None;
        if let Some(ctx) = self.store_ctx.as_ref() {
            ctx.set_agent_label("");
        }
    }

    pub(crate) fn fail_ready_runtime(&mut self, app: &mut AppState, status: String) {
        self.cancel_active_auth_attempt();
        let prev = std::mem::replace(&mut self.state, RuntimeState::Idle);
        if let RuntimeState::Ready(rt) = prev {
            self.state = RuntimeState::Error {
                repo_root: rt.repo.root.clone(),
            };
            self.spawn_runtime_cleanup(*rt);
        } else {
            self.state = prev;
        }
        app.detach_agent_runtime(status);
    }

    pub(crate) fn set_active_session_id(&self, session_id: Option<&str>) {
        if let Some(ctx) = self.store_ctx.as_ref() {
            ctx.set_current_session_id(session_id);
        }
    }

    pub(crate) fn mcp_access_is_edit(&self) -> bool {
        self.mcp_opts.access == McpAccessMode::Edit
    }

    /// Hot-swap the active sandbox without restarting the ACP agent or MCP
    /// server. Shuts down the previous sandbox cleanly, starts the new one in
    /// the background when `mcp.access == edit`, and updates cockpit status.
    pub(crate) async fn hot_swap_sandbox(
        &mut self,
        next: Option<(String, Arc<SandboxConfig>)>,
        app: &mut AppState,
    ) {
        self.sandbox_cfg = next.clone();
        app.pending_sandbox_error = None;
        let is_edit = self.mcp_access_is_edit();
        let refs = Arc::clone(&self.refs);
        let err_tx = self.sandbox_err_tx.clone();
        if let RuntimeState::Ready(ref mut rt) = self.state {
            let old = {
                let mut guard = rt.sandbox.write().await;
                guard.take()
            };
            rt.sandbox_state = None;
            rt.sandbox_platform = None;
            if let Some(old) = old {
                old.shutdown().await;
            }
            if let Some((name, cfg)) = next {
                let skills_dir = self.skills.root().map(std::path::Path::to_path_buf);
                let mut active =
                    ActiveSandbox::new(name, cfg, Arc::new(rt.repo.clone()), refs, skills_dir);
                if is_edit {
                    active.spawn_eager_start(Some(err_tx));
                }
                let state = active.live_state.clone();
                let platform = active.platform.clone();
                *rt.sandbox.write().await = Some(active);
                rt.sandbox_state = Some(state);
                rt.sandbox_platform = Some(platform);
            }
        }
        self.sync_cockpit_status(app).await;
    }

    /// Retry starting the active sandbox after a failed eager start.
    /// Returns `true` when the active runtime matched `name` and was restarted.
    pub(crate) async fn retry_sandbox_start(&mut self, name: &str, app: &mut AppState) -> bool {
        if !matches!(self.state, RuntimeState::Ready(_)) {
            return false;
        }
        let Some((cfg_name, cfg)) = self.sandbox_cfg.clone() else {
            return false;
        };
        if cfg_name != name {
            return false;
        }
        self.hot_swap_sandbox(Some((cfg_name, cfg)), app).await;
        true
    }

    pub(crate) fn current_runtime_repo_root(&self) -> Option<PathBuf> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(rt.repo.root.clone()),
            RuntimeState::Connecting { repo_root, .. } | RuntimeState::Error { repo_root } => {
                Some(repo_root.clone())
            }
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

    pub(crate) fn active_mcp_policy(&self) -> Option<Arc<std::sync::RwLock<McpPermissionPolicy>>> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(Arc::clone(&rt.mcp_policy)),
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
            !self.skills.is_empty(),
            self.sandbox_cfg.is_some(),
        )
    }

    pub(crate) async fn finish_active_turn_checkpoint(&self) {
        if let RuntimeState::Ready(rt) = &self.state {
            let mut guard = Arc::clone(&rt.checkpoints).lock_owned().await;
            let _ = tokio::task::spawn_blocking(move || guard.finish_turn()).await;
        }
    }

    pub(crate) async fn inspect_checkpoints(
        &self,
    ) -> Vec<crate::checkpoint::CheckpointDiffSummary> {
        let RuntimeState::Ready(rt) = &self.state else {
            return Vec::new();
        };
        let guard = Arc::clone(&rt.checkpoints).lock_owned().await;
        tokio::task::spawn_blocking(move || guard.inspect_checkpoints())
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn rollback_to_checkpoint(
        &self,
        checkpoint_id: u64,
        force: bool,
    ) -> std::result::Result<RollbackReport, RollbackError> {
        let RuntimeState::Ready(rt) = &self.state else {
            return Err(RollbackError::Empty);
        };
        let mut guard = Arc::clone(&rt.checkpoints).lock_owned().await;
        tokio::task::spawn_blocking(move || guard.rollback_to(checkpoint_id, force))
            .await
            .map_err(|e| RollbackError::Other(anyhow::anyhow!("Rollback task failed: {e}")))?
    }

    pub(crate) async fn rollback_latest_checkpoint(
        &self,
        force: bool,
    ) -> std::result::Result<RollbackReport, RollbackError> {
        let RuntimeState::Ready(rt) = &self.state else {
            return Err(RollbackError::Empty);
        };
        let mut guard = Arc::clone(&rt.checkpoints).lock_owned().await;
        tokio::task::spawn_blocking(move || guard.rollback_latest(force))
            .await
            .map_err(|e| RollbackError::Other(anyhow::anyhow!("Rollback task failed: {e}")))?
    }

    /// Synchronize cockpit status bar counters from the active runtime without
    /// spawning subprocesses in the hot draw path.
    pub(crate) async fn sync_cockpit_status(&self, app: &mut AppState) {
        let repo = app.repo.clone();
        app.git_status_summary = tokio::task::spawn_blocking(move || {
            repo.query_worktree_status()
                .and_then(|s| s.format_compact())
        })
        .await
        .ok()
        .flatten();
        app.mcp_access = self.mcp_opts.access;
        app.refs_count = self.refs.len();
        app.ref_options = self
            .refs
            .iter()
            .map(|(_, entry)| {
                let ctx = entry.context();
                RefOption {
                    name: sanitize_single_line(&entry.name),
                    description: entry.description.as_deref().map(sanitize_single_line),
                    git_summary: if ctx.is_git {
                        format!(
                            "git branch={} HEAD={}",
                            ctx.branch.as_deref().unwrap_or("?"),
                            ctx.head_short.as_deref().unwrap_or("?")
                        )
                    } else {
                        "not a git repo".to_string()
                    },
                    mount: entry
                        .mount_in_sandbox
                        .then(|| format!("/refs/{}", sanitize_single_line(&entry.name))),
                }
            })
            .collect();
        app.sandbox_name = self.sandbox_cfg.as_ref().map(|(n, _)| n.clone());

        if let RuntimeState::Ready(rt) = &self.state {
            app.checkpoint_count = rt.checkpoints.lock().await.list().len();
            app.sandbox_state_handle = rt.sandbox_state.clone();
            app.sandbox_state = app.current_sandbox_state();
            app.sandbox_platform_handle = rt.sandbox_platform.clone();
            app.sandbox_platform = app.current_sandbox_platform();
        } else {
            app.checkpoint_count = 0;
            app.sandbox_state_handle = None;
            app.sandbox_state = SandboxLiveState::Idle;
            app.sandbox_platform_handle = None;
            app.sandbox_platform = self
                .sandbox_cfg
                .as_ref()
                .map(|(_, cfg)| SandboxPlatform::from_config(cfg))
                .unwrap_or_default();
        }
    }

    pub(crate) fn has_running_inline_cmd(&mut self) -> bool {
        if let Some(ref handle) = self.inline_cmd_task
            && handle.is_finished()
        {
            self.inline_cmd_task = None;
        }
        self.inline_cmd_task.is_some()
    }

    pub(crate) fn set_inline_cmd_task(&mut self, handle: tokio::task::JoinHandle<()>) {
        if let Some(prev) = self.inline_cmd_task.replace(handle) {
            prev.abort();
        }
    }

    pub(crate) fn cancel_inline_cmd(&mut self) -> bool {
        if let Some(handle) = self.inline_cmd_task.take()
            && !handle.is_finished()
        {
            handle.abort();
            return true;
        }
        false
    }

    fn prune_cleanup_tasks(&mut self) {
        self.cleanup_tasks.retain(|h| !h.is_finished());
    }

    fn cancel_active_boot_background(&mut self) {
        self.prune_cleanup_tasks();
        if let Some(boot) = self.active_boot.take() {
            let _ = boot.cancel_tx.send(true);
            if !boot.handle.is_finished() {
                self.cleanup_tasks.push(boot.handle);
            }
        }
    }

    pub(crate) fn clear_finished_boot(&mut self, generation: u64) {
        if self
            .active_boot
            .as_ref()
            .is_some_and(|b| b.generation == generation)
        {
            self.active_boot = None;
        }
    }

    pub(crate) fn spawn_runtime_cleanup(&mut self, stale: RepoRuntime) {
        self.prune_cleanup_tasks();
        self.cleanup_tasks.push(tokio::spawn(stale.shutdown()));
    }

    pub(crate) async fn drain_background_shutdowns(&mut self) {
        self.cancel_active_boot_background();
        let tasks = std::mem::take(&mut self.cleanup_tasks);
        if tasks.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async move {
            for task in tasks {
                let _ = task.await;
            }
        })
        .await;
    }

    pub(crate) async fn shutdown_on_exit(
        &mut self,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        self.close_active_session_and_shutdown(app, logger, delete_agent_session_on_exit)
            .await;
        self.drain_background_shutdowns().await;
    }

    pub(crate) fn next_auth_attempt_id(&mut self) -> u64 {
        self.auth_attempt_seq = self.auth_attempt_seq.wrapping_add(1);
        let id = self.auth_attempt_seq;
        self.active_auth_attempt_id = Some(id);
        id
    }

    pub(crate) fn cancel_active_auth_attempt(&mut self) {
        self.active_auth_attempt_id = None;
    }

    pub(crate) fn take_matching_auth_attempt(&mut self, attempt_id: u64) -> bool {
        if self.active_auth_attempt_id == Some(attempt_id) {
            self.active_auth_attempt_id = None;
            true
        } else {
            false
        }
    }

    pub(crate) async fn close_active_session_and_shutdown(
        &mut self,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        self.cancel_active_auth_attempt();
        self.cancel_active_boot_background();
        let _ = self.cancel_inline_cmd();
        crate::tui::runner::events::flush_unlogged_items(app, logger);
        app.stop_turn();

        let old = std::mem::replace(&mut self.state, RuntimeState::Idle);
        if let RuntimeState::Ready(rt) = old {
            if !app.session_id.is_empty() {
                let agent_deleted = crate::tui::runner::actions::close_or_delete_acp_session(
                    &rt.client,
                    &rt.init,
                    &app.session_id,
                    delete_agent_session_on_exit,
                )
                .await;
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
    /// (`EmbeddedHttpMcp`, approval channel, `CheckpointManager`, `SharedSandbox`).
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

        self.cancel_active_auth_attempt();
        crate::tui::runner::events::flush_unlogged_items(app, logger);
        app.stop_turn();

        let RuntimeState::Ready(rt) = std::mem::replace(&mut self.state, RuntimeState::Idle) else {
            return None;
        };

        if !app.session_id.is_empty() {
            let agent_deleted = crate::tui::runner::actions::close_or_delete_acp_session(
                &rt.client,
                &rt.init,
                &app.session_id,
                delete_agent_session_on_exit,
            )
            .await;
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
            mcp_tool_rx: rt.mcp_tool_rx,
            mcp_tool_tx: rt.mcp_tool_tx,
            mcp_policy: rt.mcp_policy,
            checkpoints: rt.checkpoints,
            sandbox: rt.sandbox,
            sandbox_state: rt.sandbox_state,
            sandbox_platform: rt.sandbox_platform,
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

    /// Resolve and apply any trusted `[projects.*]` profile matching `repo`
    /// before booting a repository runtime, updating sandbox and refs cleanly.
    pub(crate) async fn apply_project_for_repo(&mut self, repo: &RepoContext, app: &mut AppState) {
        if !self.project_defaults.sandboxes.is_empty()
            || !self.project_defaults.projects.is_empty()
            || !self.project_defaults.base_refs.is_empty()
            || !self.project_defaults.cli_refs.is_empty()
            || self.project_defaults.base_skills_dir.is_some()
        {
            match resolve_sandbox_for_repo(
                &self.project_defaults.sandboxes,
                &self.project_defaults.projects,
                self.project_defaults.default_sandbox.as_deref(),
                self.project_defaults.cli_sandbox.as_deref(),
                Some(repo),
            ) {
                Ok(sb) => self.sandbox_cfg = sb,
                Err(err) => {
                    app.push_notice(sanitize_single_line(&format!(
                        "Project sandbox configuration error: {err:#}"
                    )));
                    self.sandbox_cfg = resolve_sandbox_for_repo(
                        &self.project_defaults.sandboxes,
                        &self.project_defaults.projects,
                        self.project_defaults.default_sandbox.as_deref(),
                        self.project_defaults.cli_sandbox.as_deref(),
                        None,
                    )
                    .ok()
                    .flatten();
                }
            }

            match resolve_refs_for_repo(
                &self.project_defaults.base_refs,
                &self.project_defaults.projects,
                &self.project_defaults.cli_refs,
                Some(repo),
            ) {
                Ok(refs) => self.refs = Arc::new(refs),
                Err(err) => {
                    app.push_notice(sanitize_single_line(&format!(
                        "Project reference repository error: {err:#}"
                    )));
                    if let Ok(base) = RefRepoRegistry::build(
                        &self.project_defaults.base_refs,
                        &self.project_defaults.cli_refs,
                    ) {
                        self.refs = Arc::new(base);
                    }
                }
            }
            match resolve_skills_for_repo(
                self.project_defaults.base_skills_dir.as_deref(),
                &self.project_defaults.projects,
                Some(repo),
            ) {
                Ok(skills) => self.skills = Arc::new(skills),
                Err(err) => {
                    app.push_notice(sanitize_single_line(&format!(
                        "Project skills_dir error: {err:#}"
                    )));
                    if let Ok(base) =
                        SkillRegistry::discover(self.project_defaults.base_skills_dir.as_deref())
                    {
                        self.skills = Arc::new(base);
                    }
                }
            }
            app.set_skills(Arc::clone(&self.skills));
            self.sandbox_allow_commands = resolve_sandbox_allow_commands_for_repo(
                &self.project_defaults.base_sandbox_allow_commands,
                &self.project_defaults.projects,
                Some(repo),
            );
            self.sync_cockpit_status(app).await;
        }
    }

    pub(crate) async fn ensure_repo_connected(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        if self.preset.is_none() {
            self.pending_start_repo = Some(repo);
            app.agent_status = "select agent".to_string();
            return;
        }
        if self.ready_for(&repo.root) || self.connecting_for(&repo.root) {
            return;
        }

        self.close_active_session_and_shutdown(app, logger, delete_agent_session_on_exit)
            .await;

        self.apply_project_for_repo(&repo, app).await;
        self.spawn_repo_boot(repo, app, None);
    }

    /// Tear down an already-exited ACP agent client while preserving repo
    /// infrastructure (`EmbeddedHttpMcp`, approval channel, checkpoints,
    /// `SharedSandbox`) for reconnect. Does not send `session/close` or
    /// `session/delete` because the agent transport is already dead.
    pub(crate) async fn detach_dead_agent_preserving_infra(
        &mut self,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        status: String,
    ) -> Option<(RepoContext, PreservedRepoInfra)> {
        crate::tui::runner::events::flush_unlogged_items(app, logger);
        app.stop_turn();

        let prev = std::mem::replace(&mut self.state, RuntimeState::Idle);
        let RuntimeState::Ready(rt) = prev else {
            self.state = prev;
            app.detach_agent_runtime(status);
            return None;
        };
        let repo = rt.repo.clone();
        let root = repo.root.clone();
        self.state = RuntimeState::Error { repo_root: root };
        *logger = None;
        rt.client.shutdown().await;
        app.detach_agent_runtime(status);

        Some((
            repo,
            PreservedRepoInfra {
                mcp_server: rt.mcp_server,
                mcp_approval_rx: rt.mcp_approval_rx,
                approval_tx: rt.approval_tx,
                mcp_tool_rx: rt.mcp_tool_rx,
                mcp_tool_tx: rt.mcp_tool_tx,
                mcp_policy: rt.mcp_policy,
                checkpoints: rt.checkpoints,
                sandbox: rt.sandbox,
                sandbox_state: rt.sandbox_state,
                sandbox_platform: rt.sandbox_platform,
            },
        ))
    }

    pub(crate) fn spawn_repo_boot(
        &mut self,
        repo: RepoContext,
        app: &mut AppState,
        preserved: Option<PreservedRepoInfra>,
    ) {
        let Some(preset) = self.preset.clone() else {
            self.pending_start_repo = Some(repo);
            app.agent_status = "select agent".to_string();
            return;
        };
        self.cancel_active_auth_attempt();
        self.cancel_active_boot_background();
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

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let mcp_opts = self.mcp_opts.clone();
        let tool_ctx = McpToolContext {
            store: self.store_ctx.clone(),
            refs: Arc::clone(&self.refs),
            skills: Arc::clone(&self.skills),
            access_mode: self.mcp_opts.access,
            loop_guard: self.mcp_opts.loop_guard.clone(),
            ..Default::default()
        };
        let sandbox_cfg = self.sandbox_cfg.clone();
        let skills_dir = self.skills.root().map(std::path::Path::to_path_buf);
        let sandbox_allow_commands = self.sandbox_allow_commands.clone();
        let container_build = self.container_build.clone();
        let config_path = self.config_path.clone();
        let tx = self.boot_tx.clone();
        let sandbox_err_tx = self.sandbox_err_tx.clone();

        let handle = tokio::spawn(async move {
            let result = boot_repo_runtime(RepoBootParams {
                repo,
                agent_label,
                preset,
                mcp_opts,
                tool_ctx,
                sandbox_cfg,
                skills_dir,
                sandbox_allow_commands,
                container_build,
                sandbox_err_tx,
                config_path,
                preserved,
                cancel_rx,
            })
            .await;
            let _ = tx
                .send(RuntimeBootMsg {
                    generation,
                    repo_root,
                    result,
                })
                .await;
        });
        self.active_boot = Some(ActiveBoot {
            generation,
            cancel_tx,
            handle,
        });
    }
}

pub(crate) enum RuntimeChannelEvent {
    Acp(Option<AcpEvent>),
    McpApproval(McpApprovalEnvelope),
    McpTool(McpToolEvent),
}

pub(crate) fn try_recv_acp_event(state: &mut RuntimeState) -> Option<AcpEvent> {
    let RuntimeState::Ready(rt) = state else {
        return None;
    };
    rt.event_rx.try_recv().ok()
}

pub(crate) fn try_recv_mcp_tool_event(state: &mut RuntimeState) -> Option<McpToolEvent> {
    let RuntimeState::Ready(rt) = state else {
        return None;
    };
    rt.mcp_tool_rx.try_recv().ok()
}

pub(crate) async fn recv_runtime_event(
    state: &mut RuntimeState,
    allow_mcp_approval: bool,
) -> RuntimeChannelEvent {
    match state {
        RuntimeState::Ready(rt) => {
            tokio::select! {
                ev = rt.event_rx.recv() => RuntimeChannelEvent::Acp(ev),
                maybe_tool = rt.mcp_tool_rx.recv() => {
                    match maybe_tool {
                        Some(ev) => RuntimeChannelEvent::McpTool(ev),
                        None => std::future::pending().await,
                    }
                }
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

/// Owned parameters for booting a [`RepoRuntime`] inside a background task.
pub(crate) struct RepoBootParams {
    pub(crate) repo: RepoContext,
    pub(crate) agent_label: String,
    pub(crate) preset: AgentPreset,
    pub(crate) mcp_opts: TuiMcpOptions,
    pub(crate) tool_ctx: McpToolContext,
    pub(crate) sandbox_cfg: Option<(String, Arc<SandboxConfig>)>,
    pub(crate) skills_dir: Option<PathBuf>,
    pub(crate) sandbox_allow_commands: Vec<Vec<String>>,
    pub(crate) container_build: AgentBuildConfig,
    pub(crate) sandbox_err_tx: mpsc::Sender<SandboxStartError>,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) preserved: Option<PreservedRepoInfra>,
    pub(crate) cancel_rx: watch::Receiver<bool>,
}

struct BootInfra {
    existing_mcp: Option<EmbeddedHttpMcp>,
    mcp_approval_rx: mpsc::Receiver<McpApprovalEnvelope>,
    approval_tx: mpsc::Sender<McpApprovalEnvelope>,
    mcp_tool_rx: mpsc::Receiver<McpToolEvent>,
    mcp_tool_tx: mpsc::Sender<McpToolEvent>,
    mcp_policy: Arc<std::sync::RwLock<McpPermissionPolicy>>,
    checkpoints: Arc<Mutex<CheckpointManager>>,
    sandbox: SharedSandbox,
    sandbox_state: Option<AtomicSandboxState>,
    sandbox_platform: Option<SharedSandboxPlatform>,
}

pub(crate) async fn boot_repo_runtime(
    params: RepoBootParams,
) -> std::result::Result<RepoRuntime, RuntimeBootError> {
    let RepoBootParams {
        repo,
        agent_label,
        preset,
        mcp_opts,
        mut tool_ctx,
        sandbox_cfg,
        skills_dir,
        sandbox_allow_commands,
        container_build,
        sandbox_err_tx,
        config_path,
        preserved,
        mut cancel_rx,
    } = params;
    let repo_arc = Arc::new(repo.clone());
    let infra = match preserved {
        Some(p) => {
            if let Ok(mut guard) = p.mcp_policy.write() {
                guard.set_configured_prefixes(sandbox_allow_commands);
            }
            BootInfra {
                existing_mcp: p.mcp_server,
                mcp_approval_rx: p.mcp_approval_rx,
                approval_tx: p.approval_tx,
                mcp_tool_rx: p.mcp_tool_rx,
                mcp_tool_tx: p.mcp_tool_tx,
                mcp_policy: p.mcp_policy,
                checkpoints: p.checkpoints,
                sandbox: p.sandbox,
                sandbox_state: p.sandbox_state,
                sandbox_platform: p.sandbox_platform,
            }
        }
        None => {
            let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo_arc))));
            let active = sandbox_cfg.map(|(sandbox_name, cfg)| {
                let mut active = ActiveSandbox::new(
                    sandbox_name,
                    cfg,
                    Arc::clone(&repo_arc),
                    Arc::clone(&tool_ctx.refs),
                    skills_dir.clone(),
                );
                if tool_ctx.access_mode == McpAccessMode::Edit {
                    active.spawn_eager_start(Some(sandbox_err_tx));
                }
                active
            });
            let state = active.as_ref().map(|a| a.live_state.clone());
            let platform = active.as_ref().map(|a| a.platform.clone());
            let sandbox = new_shared_sandbox(active);
            let (approval_tx, mcp_approval_rx) = mpsc::channel(64);
            let (mcp_tool_tx, mcp_tool_rx) = mpsc::channel(256);
            let mcp_policy = Arc::new(std::sync::RwLock::new(McpPermissionPolicy::new(
                sandbox_allow_commands,
            )));
            BootInfra {
                existing_mcp: None,
                mcp_approval_rx,
                approval_tx,
                mcp_tool_rx,
                mcp_tool_tx,
                mcp_policy,
                checkpoints,
                sandbox,
                sandbox_state: state,
                sandbox_platform: platform,
            }
        }
    };
    let BootInfra {
        existing_mcp,
        mcp_approval_rx,
        approval_tx,
        mcp_tool_rx,
        mcp_tool_tx,
        mcp_policy,
        checkpoints,
        sandbox,
        sandbox_state,
        sandbox_platform,
    } = infra;
    tool_ctx.permission_gate = Arc::new(ChannelPermissionGate::with_policy(
        approval_tx.clone(),
        Arc::clone(&mcp_policy),
    ));
    tool_ctx.checkpoints = Some(Arc::clone(&checkpoints));
    tool_ctx.sandbox = Arc::clone(&sandbox);
    tool_ctx.tool_event_tx = Some(mcp_tool_tx.clone());

    let booted = match boot_agent_reusing_mcp_cancellable(
        repo_arc,
        &agent_label,
        &preset,
        McpAttachOptions {
            enabled: mcp_opts.enabled,
            transport: mcp_opts.transport,
            bind: &mcp_opts.bind,
            advertise_url: mcp_opts.advertise_url.as_deref(),
            isolate_image: mcp_opts.isolate_image.as_deref(),
            container_build: Some(&container_build),
            tool_ctx,
            config_path: config_path.as_deref(),
        },
        existing_mcp,
        Some(&mut cancel_rx),
    )
    .await
    {
        Ok(b) => b,
        Err(err) => {
            // Do not leak a live sandbox container/VM when agent boot fails.
            let active = {
                let mut guard = sandbox.write().await;
                guard.take()
            };
            if let Some(active) = active {
                active.shutdown().await;
            }
            return Err(RuntimeBootError::from_error(err));
        }
    };

    let rt = RepoRuntime {
        repo,
        agent_label,
        runtime_kind: preset.runtime,
        client: booted.client,
        event_rx: booted.event_rx,
        mcp_approval_rx,
        mcp_tool_rx,
        init: booted.init,
        attached_servers: booted.attached.servers,
        mcp_label: booted.attached.label,
        mcp_server: booted.attached.server,
        mcp_call_count: booted.attached.call_count,
        checkpoints,
        sandbox,
        sandbox_state,
        sandbox_platform,
        approval_tx,
        mcp_tool_tx,
        mcp_policy,
    };
    if *cancel_rx.borrow() {
        rt.shutdown().await;
        return Err(RuntimeBootError::from_error(anyhow::anyhow!(
            "Agent startup cancelled"
        )));
    }
    Ok(rt)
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
    app.plans = loaded.plans.clone();
    app.last_updated_plan_id = None;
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
    app.pending_sandbox_notice = None;
    app.chat_focus = ChatFocus::Input;
    app.close_minibuffer();
    app.selected_message_key = None;
    app.selection_pinned = true;
    app.needs_acp_rebuild = false;
    app.scroll_offset = 0;
    app.auto_scroll = true;
    // Full transcript is resident after a resume load.
    app.window_start_seq = None;
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_runtime.rs"]
mod tests;
