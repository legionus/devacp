// SPDX-License-Identifier: GPL-2.0-or-later

pub(crate) mod actions;
pub(crate) mod commands;
pub(crate) mod events;
pub(crate) mod keys_chat;
pub(crate) mod keys_minibuffer;
pub(crate) mod keys_modal;
pub(crate) mod runtime;
pub(crate) mod terminal;

use crate::acp::types::{
    AcpEvent, PermissionOption, PermissionOptionKind, PermissionOutcome, PermissionRequest,
    PermissionToolCall, ToolCallLocation,
};
use crate::agents::build_config::AgentBuildConfig;
use crate::agents::builder::{BuildOptions, build_agent_image};
use crate::agents::probe::{ProbeSnapshot, probe_podman_images};
use crate::agents::recipes::AgentRecipe;
use crate::config::{
    AgentPreset, McpAccessMode, McpTransportMode, MemoryConfig, MessageFormat, PlanBannerMode,
    SessionsConfig,
};
use crate::keybindings::{BindContext, ChordFeedResult};
use crate::mcp::gate::{
    McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, McpPermissionPolicy,
    SessionPermissionRule, format_argv_inline, suggest_safe_command_prefix,
};
use crate::mcp::tools::McpStoreContext;
use crate::rc::commands::CommandId;
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::{SandboxConfig, SandboxStartError};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::sessions::{LoadedSession, SessionLogger, SessionStore};
use crate::skills::SkillRegistry;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tui::app::{
    ActiveModal, AgentBuildPhase, AppState, ChatFocus, ChatItem, MemoryEditorField,
};
use crate::tui::index::{AppView, IndexMode};
use crate::tui::runner::actions::{agent_options_from_catalog, sandbox_options_from_presets};
use crate::util::{truncate_chars, truncate_utf8_bytes};

use crate::tui::runner::commands::execute_command_seq;
use crate::tui::runner::events::{handle_runtime_boot_msg, load_older_window};
use crate::tui::runner::keys_minibuffer::handle_minibuffer_key;
use crate::tui::runner::keys_modal::handle_modal_key;
use crate::tui::runner::runtime::{
    PipeDoneMsg, RuntimeBootMsg, RuntimeChannelEvent, RuntimeManager, RuntimeManagerConfig,
    RuntimeState, recv_runtime_event,
};
use crate::tui::runner::terminal::{
    ExternalActionOutcome, TerminalExternalAction, restore_terminal, run_external_action,
};
pub(crate) use actions::build_agent_catalog;
use anyhow::Result;
use crossterm::event::{Event, EventStream, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
pub(crate) use runtime::ProjectRuntimeDefaults;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[derive(Clone)]
pub(crate) struct TuiMcpOptions {
    pub enabled: bool,
    pub transport: McpTransportMode,
    pub access: McpAccessMode,
    pub bind: String,
    pub advertise_url: Option<String>,
    pub isolate_image: Option<String>,
    pub loop_guard: crate::loop_guard::LoopGuardConfig,
}

pub(crate) struct TuiUiConfig {
    pub keymap: crate::keybindings::KeyMap,
    pub commands: crate::rc::commands::CommandTable,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub show_thoughts: bool,
    pub collapse_tools: bool,
    pub notify_mode: crate::config::NotifyMode,
    pub window_title: bool,
    pub mouse: bool,
    pub plan_banner_mode: PlanBannerMode,
    pub default_message_format: MessageFormat,
    pub edit_preview_lines: usize,
    pub search_preview_lines: usize,
    pub clipboard_command: Option<crate::config::ClipboardCommand>,
    pub interactive_shell: Option<String>,
    pub agents: BTreeMap<String, AgentPreset>,
    pub container_build: AgentBuildConfig,
    pub sourced_globs: Vec<(PathBuf, String)>,
    pub sandboxes: BTreeMap<String, SandboxConfig>,
    pub loop_guard: crate::loop_guard::LoopGuardConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResumeTarget {
    Latest,
    Id(String),
}

pub(crate) enum TuiStartMode {
    Index {
        initial_repo: Option<RepoContext>,
    },
    RepoFirst {
        repo: RepoContext,
        explicit_agent_override: bool,
    },
    NewSession {
        repo: RepoContext,
    },
    ResumeSession {
        repo: Option<RepoContext>,
        target: ResumeTarget,
        explicit_agent_override: bool,
    },
}

/// Resolve the initial TUI entry mode from CLI flags and repository context.
pub(crate) fn resolve_tui_start_mode(
    force_new: bool,
    force_index: bool,
    resume: Option<&str>,
    explicit_repo: Option<RepoContext>,
    cwd_repo: Option<&RepoContext>,
    explicit_agent_override: bool,
) -> Result<TuiStartMode> {
    if force_new {
        let repo = match explicit_repo.or_else(|| cwd_repo.cloned()) {
            Some(r) => r,
            None => RepoContext::discover(None)?,
        };
        return Ok(TuiStartMode::NewSession { repo });
    }
    if let Some(raw_resume) = resume {
        let target = if raw_resume.trim().is_empty() {
            ResumeTarget::Latest
        } else {
            ResumeTarget::Id(raw_resume.to_string())
        };
        return Ok(TuiStartMode::ResumeSession {
            repo: explicit_repo,
            target,
            explicit_agent_override,
        });
    }
    if force_index {
        return Ok(TuiStartMode::Index {
            initial_repo: explicit_repo,
        });
    }
    if let Some(repo) = explicit_repo {
        return Ok(TuiStartMode::RepoFirst {
            repo,
            explicit_agent_override,
        });
    }
    if let Some(repo) = cwd_repo
        && repo.is_git
    {
        return Ok(TuiStartMode::RepoFirst {
            repo: repo.clone(),
            explicit_agent_override,
        });
    }
    Ok(TuiStartMode::Index { initial_repo: None })
}

/// Initial mode/model defaults for new ACP sessions.
///
/// Persisted session defaults (`saved_mode`, `saved_model`) are scoped to
/// `defaults_agent` so switching agents (via CLI `--agent`, agent picker, or
/// cross-agent resume) never sends another agent's model or mode IDs.
/// An explicit CLI `--mode` (`cli_mode`) applies regardless of the active agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InitialSessionDefaults {
    pub cli_mode: Option<String>,
    pub defaults_agent: Option<String>,
    pub saved_mode: Option<String>,
    pub saved_model: Option<String>,
}

impl InitialSessionDefaults {
    pub(crate) fn from_startup(
        cli_mode: Option<String>,
        session_defaults: crate::sessions::SessionStartupDefaults,
        active_agent: Option<&str>,
    ) -> Self {
        let same_agent = session_defaults
            .agent
            .as_deref()
            .is_some_and(|saved| active_agent == Some(saved));
        if same_agent {
            Self {
                cli_mode,
                defaults_agent: session_defaults.agent,
                saved_mode: session_defaults.mode,
                saved_model: session_defaults.model,
            }
        } else {
            Self {
                cli_mode,
                defaults_agent: None,
                saved_mode: None,
                saved_model: None,
            }
        }
    }

    pub(crate) fn mode_for_agent(&self, agent_label: &str) -> Option<&str> {
        self.cli_mode.as_deref().or_else(|| {
            (self.defaults_agent.as_deref() == Some(agent_label))
                .then_some(self.saved_mode.as_deref())
                .flatten()
        })
    }

    pub(crate) fn model_for_agent(&self, agent_label: &str) -> Option<&str> {
        (self.defaults_agent.as_deref() == Some(agent_label))
            .then_some(self.saved_model.as_deref())
            .flatten()
    }
}

pub(crate) struct TuiSessionOptions {
    pub config: SessionsConfig,
    pub memory: MemoryConfig,
    pub refs: Arc<RefRepoRegistry>,
    pub skills: Arc<SkillRegistry>,
    pub sandbox: Option<(String, Arc<SandboxConfig>)>,
    pub project_defaults: ProjectRuntimeDefaults,
    pub start: TuiStartMode,
    pub initial_defaults: InitialSessionDefaults,
    pub cwd_repo: Option<RepoContext>,
    pub config_path: Option<PathBuf>,
}

/// Parameters for [`PendingChatAction::ContinueCurrentSession`], covering both
/// cross-agent handoff and same-agent reconnect/crash recovery.
pub(crate) struct ContinueSessionParams {
    pub was_persisted: bool,
    pub deferred_tags: Vec<String>,
    pub handoff_from_agent: Option<String>,
    pub restore_mode: Option<String>,
    pub restore_model: Option<String>,
    pub resume_acp_session_id: Option<String>,
    pub auto_send_prompt: Option<String>,
}

pub(crate) enum PendingChatAction {
    NewSession {
        parent_session_id: Option<String>,
        replay_context: Option<String>,
        title: String,
    },
    AttachExisting {
        loaded: Box<LoadedSession>,
    },
    ContinueCurrentSession(Box<ContinueSessionParams>),
}

#[derive(Clone, Copy)]
pub(crate) struct RunnerEnv<'a> {
    pub(crate) store: &'a SessionStore,
    pub(crate) sess_cfg: &'a SessionsConfig,
    pub(crate) mem_cfg: &'a MemoryConfig,
    pub(crate) initial_defaults: &'a InitialSessionDefaults,
    pub(crate) interactive_shell: Option<&'a str>,
    pub(crate) sandboxes: &'a BTreeMap<String, SandboxConfig>,
}

fn mcp_label_hint(mcp: &TuiMcpOptions) -> String {
    if !mcp.enabled {
        "off".to_string()
    } else {
        match mcp.transport {
            McpTransportMode::Http => "http".to_string(),
            McpTransportMode::Stdio => "stdio".to_string(),
            McpTransportMode::Auto => "auto".to_string(),
        }
    }
}

pub(crate) async fn run_tui(
    initial_agent: Option<(String, AgentPreset)>,
    mcp_opts: TuiMcpOptions,
    ui_cfg: TuiUiConfig,
    sess_opts: TuiSessionOptions,
) -> Result<()> {
    let store = SessionStore::from_config(&sess_opts.config)?;
    let (boot_tx, mut boot_rx) = mpsc::channel::<RuntimeBootMsg>(16);
    let (pipe_tx, mut pipe_rx) = mpsc::channel::<PipeDoneMsg>(16);
    let (sandbox_err_tx, mut sandbox_err_rx) = mpsc::channel::<SandboxStartError>(16);
    let (mut agent_label, mut preset) = match initial_agent {
        Some((label, p)) => (label, Some(p)),
        None => (String::new(), None),
    };

    let resolved_start = match &sess_opts.start {
        TuiStartMode::Index { initial_repo } => ResolvedStartKind::Index {
            initial_repo: initial_repo.clone(),
        },
        TuiStartMode::NewSession { repo } => ResolvedStartKind::New { repo: repo.clone() },
        TuiStartMode::RepoFirst {
            repo,
            explicit_agent_override,
        } => {
            if sess_opts.config.enabled
                && let Ok(id) = store.resolve_session(Some(repo.root.as_path()), None)
            {
                ResolvedStartKind::Resume {
                    session_id: id,
                    fallback_repo: Some(repo.clone()),
                    explicit_agent_override: *explicit_agent_override,
                }
            } else {
                ResolvedStartKind::New { repo: repo.clone() }
            }
        }
        TuiStartMode::ResumeSession {
            repo,
            target,
            explicit_agent_override,
        } => {
            let repo_path = repo.as_ref().map(|r| r.root.as_path());
            let q = match target {
                ResumeTarget::Latest => None,
                ResumeTarget::Id(id) => Some(id.as_str()),
            };
            let id = store.resolve_session(repo_path, q)?;
            ResolvedStartKind::Resume {
                session_id: id,
                fallback_repo: repo.clone(),
                explicit_agent_override: *explicit_agent_override,
            }
        }
    };

    let mut resumed_loaded: Option<(LoadedSession, Option<RepoContext>)> = None;
    let mut initial_app = match &resolved_start {
        ResolvedStartKind::Index { initial_repo } => AppState::new_standalone(
            initial_repo.clone(),
            sess_opts.cwd_repo.clone(),
            agent_label.clone(),
            mcp_label_hint(&mcp_opts),
            ui_cfg.keymap.clone(),
            ui_cfg.theme.clone(),
            ui_cfg.status_bar.clone(),
        ),
        ResolvedStartKind::New { repo } => {
            let mut app = AppState::new_standalone(
                Some(repo.clone()),
                sess_opts.cwd_repo.clone(),
                agent_label.clone(),
                mcp_label_hint(&mcp_opts),
                ui_cfg.keymap.clone(),
                ui_cfg.theme.clone(),
                ui_cfg.status_bar.clone(),
            );
            app.view = AppView::Chat;
            app.items.push(ChatItem::SystemNotice(if preset.is_some() {
                "Connecting to ACP agent...".to_string()
            } else {
                "Select an ACP agent to start...".to_string()
            }));
            app
        }
        ResolvedStartKind::Resume {
            session_id,
            fallback_repo,
            explicit_agent_override,
        } => {
            let (app, loaded, target_repo_ctx) = prepare_resumed_app(
                &store,
                ResumeSpec {
                    session_id,
                    fallback_repo: fallback_repo.as_ref(),
                    cwd_repo: sess_opts.cwd_repo.as_ref(),
                    explicit_agent_override: *explicit_agent_override,
                },
                &mut agent_label,
                &mut preset,
                mcp_label_hint(&mcp_opts),
                &ui_cfg,
            )?;
            resumed_loaded = Some((loaded, target_repo_ctx));
            app
        }
    };

    initial_app.set_commands(ui_cfg.commands);
    initial_app.show_thoughts = ui_cfg.show_thoughts;
    initial_app.collapse_tools = ui_cfg.collapse_tools;
    initial_app.notify_mode = ui_cfg.notify_mode;
    initial_app.window_title = ui_cfg.window_title;
    initial_app.mouse = ui_cfg.mouse;
    initial_app.plan_banner_mode = ui_cfg.plan_banner_mode;
    initial_app.message_format = preset
        .as_ref()
        .and_then(|p| p.message_format)
        .unwrap_or(ui_cfg.default_message_format);
    initial_app.edit_preview_lines = ui_cfg.edit_preview_lines;
    initial_app.search_preview_lines = ui_cfg.search_preview_lines;
    initial_app.set_loop_guard(ui_cfg.loop_guard.clone());
    initial_app.available_agents =
        agent_options_from_catalog(&ui_cfg.agents, &ui_cfg.container_build, None);
    initial_app.available_sandboxes = sandbox_options_from_presets(&ui_cfg.sandboxes);
    initial_app.index.refresh(&store)?;

    let mcp_store_ctx = if sess_opts.config.enabled || sess_opts.memory.enabled {
        Some(McpStoreContext::with_agent_label(
            store.clone(),
            sess_opts.config.enabled,
            sess_opts.memory.clone(),
            initial_app.agent_label.clone(),
        ))
    } else {
        None
    };
    let mut runtime_mgr = RuntimeManager::new(RuntimeManagerConfig {
        agent_label,
        preset,
        presets: ui_cfg.agents,
        container_build: ui_cfg.container_build,
        sourced_globs: ui_cfg.sourced_globs,
        default_message_format: ui_cfg.default_message_format,
        clipboard_command: ui_cfg.clipboard_command,
        mcp_opts,
        store_ctx: mcp_store_ctx,
        refs: Arc::clone(&sess_opts.refs),
        skills: Arc::clone(&sess_opts.skills),
        sandbox_cfg: sess_opts.sandbox,
        project_defaults: sess_opts.project_defaults,
        config_path: sess_opts.config_path.clone(),
        boot_tx,
        pipe_tx,
        sandbox_err_tx,
    });
    initial_app.set_skills(Arc::clone(&sess_opts.skills));
    runtime_mgr.set_active_session_id(initial_app.devacp_session_id.as_deref());
    runtime_mgr.sync_cockpit_status(&mut initial_app).await;
    let mut logger: Option<SessionLogger> = None;

    let open_picker_on_start = runtime_mgr.active_preset().is_none();
    match &resolved_start {
        ResolvedStartKind::Index {
            initial_repo: Some(repo),
        } => {
            runtime_mgr
                .ensure_repo_connected(
                    repo.clone(),
                    &mut initial_app,
                    &mut logger,
                    sess_opts.config.delete_agent_session_on_exit,
                )
                .await;
        }
        ResolvedStartKind::Index { initial_repo: None } => {}
        ResolvedStartKind::New { repo } => {
            runtime_mgr.pending_action = Some(PendingChatAction::NewSession {
                parent_session_id: None,
                replay_context: None,
                title: String::new(),
            });
            runtime_mgr
                .ensure_repo_connected(
                    repo.clone(),
                    &mut initial_app,
                    &mut logger,
                    sess_opts.config.delete_agent_session_on_exit,
                )
                .await;
        }
        ResolvedStartKind::Resume { .. } => {
            if let Some((loaded, Some(repo_ctx))) = resumed_loaded {
                runtime_mgr.pending_action = Some(PendingChatAction::AttachExisting {
                    loaded: Box::new(loaded),
                });
                runtime_mgr
                    .ensure_repo_connected(
                        repo_ctx,
                        &mut initial_app,
                        &mut logger,
                        sess_opts.config.delete_agent_session_on_exit,
                    )
                    .await;
            }
        }
    }
    if open_picker_on_start {
        initial_app.agent_status = "select agent".to_string();
        initial_app.open_agent_picker();
    }

    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_terminal();
        orig_hook(info);
    }));

    let mut term_guard = terminal::TerminalGuard::enter(initial_app.mouse)?;
    initial_app.last_mouse_capture = Some(initial_app.mouse);
    let res = async {
        let backend = CrosstermBackend::new(io::stdout());
        let terminal = Terminal::new(backend)?;
        let mut fixed_terminal = crate::tui::render_pipeline::FixedDiffTerminal::new(terminal);
        fixed_terminal.clear()?;

        let env = RunnerEnv {
            store: &store,
            sess_cfg: &sess_opts.config,
            mem_cfg: &sess_opts.memory,
            initial_defaults: &sess_opts.initial_defaults,
            interactive_shell: ui_cfg.interactive_shell.as_deref(),
            sandboxes: &ui_cfg.sandboxes,
        };
        event_loop(
            &mut fixed_terminal,
            &mut initial_app,
            &mut runtime_mgr,
            (&mut boot_rx, &mut pipe_rx, &mut sandbox_err_rx),
            &mut logger,
            env,
        )
        .await
    }
    .await;

    let _ = term_guard.restore();
    runtime_mgr
        .shutdown_on_exit(
            &mut initial_app,
            &mut logger,
            sess_opts.config.delete_agent_session_on_exit,
        )
        .await;
    res
}

enum AgentBuildMsg {
    Line {
        id: u64,
        line: String,
    },
    Done {
        id: u64,
        result: std::result::Result<String, String>,
    },
}

const MAX_AGENT_BUILD_OUTPUT_LINES: usize = 200;

fn refresh_agent_picker_catalog(app: &mut AppState, runtime_mgr: &RuntimeManager) {
    let selected_name = match &app.modal {
        Some(ActiveModal::AgentPicker { filter }) => filter
            .selected_original()
            .and_then(|idx| app.available_agents.get(idx))
            .map(|a| a.name.clone()),
        _ => None,
    };
    app.available_agents = agent_options_from_catalog(
        &runtime_mgr.presets,
        &runtime_mgr.container_build,
        runtime_mgr.probe_snapshot.as_ref(),
    );
    if let Some(ActiveModal::AgentPicker { filter }) = &mut app.modal {
        let count = app.available_agents.len();
        if !filter.query.is_empty() {
            let query = filter.query.clone();
            filter.matches = (0..count)
                .filter(|&idx| {
                    app.available_agents.get(idx).is_some_and(|a| {
                        let hay = format!(
                            "{} {} {} {}",
                            a.name,
                            a.runtime.as_str(),
                            a.status.as_str(),
                            a.description.as_deref().unwrap_or("")
                        )
                        .to_ascii_lowercase();
                        hay.contains(&query.to_ascii_lowercase())
                    })
                })
                .collect();
        } else {
            filter.matches = (0..count).collect();
        }
        if let Some(name) = selected_name
            && let Some(vis_idx) = filter.matches.iter().position(|&orig| {
                app.available_agents
                    .get(orig)
                    .is_some_and(|a| a.name == name)
            })
        {
            filter.selected = vis_idx;
        } else if filter.selected >= filter.matches.len() {
            filter.selected = filter.matches.len().saturating_sub(1);
        }
    }
}

const RENDER_FRAME_INTERVAL: Duration = Duration::from_millis(20);
const MAX_STREAM_BATCH: usize = 64;
const MAX_STREAM_BATCH_BUDGET: Duration = Duration::from_millis(8);

struct AcpLoopEffect {
    immediate: bool,
    items_mutated: bool,
}

fn needs_animation_tick(app: &AppState) -> bool {
    app.is_generating
        || matches!(
            app.modal,
            Some(
                ActiveModal::AuthDialog {
                    in_progress: Some(_),
                    ..
                } | ActiveModal::AgentBuild(crate::tui::app::AgentBuildModalState {
                    phase: AgentBuildPhase::Building,
                    ..
                }) | ActiveModal::Permission { .. }
                    | ActiveModal::Elicitation(_)
            )
        )
}

fn is_streaming_acp_event(ev: &AcpEvent) -> bool {
    matches!(
        ev,
        AcpEvent::SessionUpdate { .. }
            | AcpEvent::StderrLine(_)
            | AcpEvent::RateLimitUpdate(_)
            | AcpEvent::QuotaStatusUpdate(_)
    )
}

async fn process_acp_event_in_loop(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
    ev: AcpEvent,
) -> AcpLoopEffect {
    if let AcpEvent::AgentExited { reason } = ev {
        events::handle_agent_exited(reason, app, runtime_mgr, logger, env).await;
        return AcpLoopEffect {
            immediate: true,
            items_mutated: true,
        };
    }
    if let AcpEvent::AuthFinished {
        attempt_id,
        method_id,
        result,
    } = ev
    {
        if !runtime_mgr.take_matching_auth_attempt(attempt_id) {
            tracing::debug!(
                "Ignoring stale AuthFinished (attempt_id={attempt_id}, method={method_id})"
            );
            return AcpLoopEffect {
                immediate: false,
                items_mutated: false,
            };
        }
        match result {
            Ok(()) => {
                if matches!(app.modal, Some(ActiveModal::AuthDialog { .. })) {
                    app.modal = None;
                    app.promote_next_acp_modal();
                }
                app.items.push(ChatItem::SystemNotice(format!(
                    "Authenticated with '{}' ({}).",
                    app.agent_name,
                    sanitize_single_line(&method_id)
                )));
                actions::trigger_quota_refresh_if_supported(app, runtime_mgr);
                if let Some(action) = runtime_mgr.pending_action.take() {
                    actions::run_pending_chat_action(action, app, runtime_mgr, logger, env).await;
                }
            }
            Err(err) => {
                let clean = sanitize_single_line(&err);
                if let Some(ActiveModal::AuthDialog {
                    in_progress, error, ..
                }) = &mut app.modal
                {
                    *in_progress = None;
                    *error = Some(clean);
                } else {
                    runtime_mgr.pending_action = None;
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Authentication failed: {clean}"
                    )));
                }
            }
        }
        return AcpLoopEffect {
            immediate: true,
            items_mutated: true,
        };
    }
    let streaming = is_streaming_acp_event(&ev);
    let notify_body = match &ev {
        AcpEvent::PermissionRequest { .. } => Some("Permission required"),
        AcpEvent::ElicitationRequest { .. } => Some("Input required"),
        _ => None,
    };
    if let Some(body) = notify_body
        && !app.terminal_focused
    {
        terminal::emit_terminal_notification(app.notify_mode, "devacp", body);
    }
    let turn_elapsed = app.turn_started_at.map(|s| s.elapsed());
    let turn_finished = matches!(
        &ev,
        AcpEvent::TurnFinished { session_id, .. }
            if session_id.is_empty()
                || app.session_id.is_empty()
                || session_id == &app.session_id
    );
    let turn_completed_ok = matches!(
        &ev,
        AcpEvent::TurnFinished {
            session_id,
            result: Ok(outcome),
        } if outcome.stop_reason == "end_turn"
            && (session_id.is_empty()
                || app.session_id.is_empty()
                || session_id == &app.session_id)
    );
    events::handle_acp_event(app, ev, logger);
    let mut immediate = !streaming;
    if app.is_generating
        && app.loop_guard.mode == crate::loop_guard::LoopGuardMode::Cancel
        && let Some(warn) = app.loop_warning.clone()
    {
        let msg = format!(
            "Auto-cancelled turn due to repeated read-only tool loop ({}).",
            warn.trim()
        );
        cancel_active_turn(app, runtime_mgr, logger, msg);
        immediate = true;
    }
    if turn_finished {
        immediate = true;
        if !app.terminal_focused && turn_elapsed.is_some_and(|d| d >= Duration::from_secs(10)) {
            terminal::emit_terminal_notification(app.notify_mode, "devacp", "Agent turn completed");
        }
        runtime_mgr.finish_active_turn_checkpoint().await;
        runtime_mgr.sync_cockpit_status(app).await;
        if turn_completed_ok
            && !app.is_generating
            && !app.read_only
            && !app.queued_prompts.is_empty()
        {
            if app.modal.is_none() {
                dispatch_next_queued_prompt(app, runtime_mgr, logger, env).await;
            } else {
                app.deferred_queued_prompt_dispatch = true;
            }
        }
    }
    AcpLoopEffect {
        immediate,
        items_mutated: true,
    }
}

async fn event_loop(
    terminal: &mut crate::tui::render_pipeline::FixedDiffTerminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    channels: (
        &mut mpsc::Receiver<RuntimeBootMsg>,
        &mut mpsc::Receiver<PipeDoneMsg>,
        &mut mpsc::Receiver<SandboxStartError>,
    ),
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Result<()> {
    let (boot_rx, pipe_rx, sandbox_err_rx) = channels;
    let mut term_events = EventStream::new();
    let mut tick_interval = tokio::time::interval(Duration::from_millis(100));
    tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sigterm = crate::util::SigtermWatcher::new();
    let (perm_expired_tx, mut perm_expired_rx) = mpsc::channel::<()>(64);
    let (file_index_tx, mut file_index_rx) =
        mpsc::channel::<crate::tui::file_complete::FileIndexResult>(4);
    app.file_index_tx = Some(file_index_tx);
    let (agent_probe_tx, mut agent_probe_rx) = mpsc::channel::<(u64, ProbeSnapshot)>(8);
    let mut agent_probe_seq: u64 = 0;
    let mut active_agent_probe_id: Option<u64> = None;
    let (agent_build_tx, mut agent_build_rx) = mpsc::channel::<AgentBuildMsg>(256);
    let mut agent_build_cancel_tx: Option<oneshot::Sender<()>> = None;
    let mut agent_build_recipe: Option<&'static AgentRecipe> = None;
    let mut agent_build_seq: u64 = 0;
    let mut active_agent_build_id: Option<u64> = None;
    let mut dirty = true;
    let mut immediate_draw = true;
    let mut last_draw = tokio::time::Instant::now()
        .checked_sub(RENDER_FRAME_INTERVAL)
        .unwrap_or_else(tokio::time::Instant::now);
    let mut render_deadline: Option<tokio::time::Instant> = None;
    let mut items_dirty = false;

    loop {
        if app.agent_probe_requested {
            app.agent_probe_requested = false;
            agent_probe_seq = agent_probe_seq.wrapping_add(1);
            let probe_id = agent_probe_seq;
            active_agent_probe_id = Some(probe_id);
            let tx = agent_probe_tx.clone();
            tokio::spawn(async move {
                let snap = probe_podman_images().await;
                let _ = tx.send((probe_id, snap)).await;
            });
        }
        if app.cancel_agent_build {
            app.cancel_agent_build = false;
            if let Some(cancel) = agent_build_cancel_tx.take() {
                let _ = cancel.send(());
            }
        }
        if let Some((recipe_id, upgrade)) = app.pending_agent_build_start.take()
            && let Some(recipe) = AgentRecipe::find(recipe_id)
        {
            if let Some(prev_cancel) = agent_build_cancel_tx.take() {
                let _ = prev_cancel.send(());
            }
            agent_build_seq = agent_build_seq.wrapping_add(1);
            let build_id = agent_build_seq;
            active_agent_build_id = Some(build_id);
            let (cancel_tx, cancel_rx) = oneshot::channel();
            agent_build_cancel_tx = Some(cancel_tx);
            agent_build_recipe = Some(recipe);
            let build_cfg = runtime_mgr.container_build.clone();
            let config_dir = runtime_mgr
                .config_path
                .as_deref()
                .and_then(|p| p.parent())
                .map(PathBuf::from);
            let btx = agent_build_tx.clone();
            let (line_tx, mut line_rx) = mpsc::channel::<String>(256);
            let fwd_tx = agent_build_tx.clone();
            tokio::spawn(async move {
                while let Some(line) = line_rx.recv().await {
                    if fwd_tx
                        .send(AgentBuildMsg::Line { id: build_id, line })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            tokio::spawn(async move {
                let res = build_agent_image(
                    recipe,
                    &build_cfg,
                    BuildOptions {
                        upgrade,
                        config_dir,
                    },
                    line_tx,
                    Some(cancel_rx),
                )
                .await;
                let result = match res {
                    Ok(outcome) => Ok(outcome.image),
                    Err(err) => Err(sanitize_single_line(&format!("{err:#}"))),
                };
                let _ = btx
                    .send(AgentBuildMsg::Done {
                        id: build_id,
                        result,
                    })
                    .await;
            });
        }

        if app.modal.is_none()
            && (app.promote_next_acp_modal() || app.promote_pending_sandbox_error())
        {
            dirty = true;
            immediate_draw = true;
        }
        if app.deferred_queued_prompt_dispatch && app.modal.is_none() {
            dispatch_next_queued_prompt(app, runtime_mgr, logger, env).await;
            dirty = true;
            immediate_draw = true;
            items_dirty = true;
        }
        if items_dirty {
            if app.cap_ephemeral_items() > 0 || app.evict_oldest_persisted_items() > 0 {
                app.transcript_cache.invalidate_all();
                dirty = true;
            }
            items_dirty = false;
        }
        if dirty {
            if immediate_draw || last_draw.elapsed() >= RENDER_FRAME_INTERVAL {
                terminal::sync_window_title(app);
                terminal::sync_mouse_capture(app);
                terminal.draw(|frame| {
                    crate::tui::ui::render(frame, app);
                    app.cursor_pos
                        .map(|(x, y)| ratatui::layout::Position::new(x, y))
                })?;
                dirty = false;
                immediate_draw = false;
                render_deadline = None;
                last_draw = tokio::time::Instant::now();
            } else if render_deadline.is_none() {
                render_deadline = Some(last_draw + RENDER_FRAME_INTERVAL);
            }
        }
        if app.should_quit {
            break;
        }

        let mut pending_ext_action: Option<TerminalExternalAction> = None;

        tokio::select! {
            _ = sigterm.recv() => {
                app.should_quit = true;
                break;
            }
            _ = async {
                if let Some(dl) = render_deadline {
                    tokio::time::sleep_until(dl).await;
                }
            }, if render_deadline.is_some() => {
                immediate_draw = true;
                render_deadline = None;
            }
            _ = tick_interval.tick(), if needs_animation_tick(app) => {
                if app.is_generating
                    || matches!(
                        app.modal,
                        Some(ActiveModal::AuthDialog {
                            in_progress: Some(_),
                            ..
                        }) | Some(ActiveModal::AgentBuild(crate::tui::app::AgentBuildModalState {
                            phase: AgentBuildPhase::Building,
                            ..
                        }))
                    )
                {
                    app.tick = app.tick.wrapping_add(1);
                    dirty = true;
                    immediate_draw = true;
                }
                if dismiss_expired_permission_modal(app) {
                    dirty = true;
                    immediate_draw = true;
                    items_dirty = true;
                }
            }
            Some(()) = perm_expired_rx.recv() => {
                if dismiss_expired_permission_modal(app) {
                    dirty = true;
                    immediate_draw = true;
                    items_dirty = true;
                }
            }
            Some(res) = file_index_rx.recv() => {
                if app.file_matcher.apply_loaded(res) {
                    app.refresh_file_popup();
                    dirty = true;
                    immediate_draw = true;
                }
            }
            maybe_probe = agent_probe_rx.recv() => {
                if let Some((probe_id, snap)) = maybe_probe
                    && accept_agent_probe(&mut active_agent_probe_id, probe_id)
                {
                    runtime_mgr.probe_snapshot = Some(snap);
                    refresh_agent_picker_catalog(app, runtime_mgr);
                    dirty = true;
                    immediate_draw = true;
                }
            }
            maybe_build = agent_build_rx.recv() => {
                if let Some(first_msg) = maybe_build {
                    let batch_start = tokio::time::Instant::now();
                    let mut next_msg = Some(first_msg);
                    let mut processed = 0usize;
                    while let Some(msg) = next_msg.take() {
                        processed += 1;
                        match msg {
                            AgentBuildMsg::Line { id, line } if active_agent_build_id == Some(id) => {
                                if let Some(ActiveModal::AgentBuild(state)) = &mut app.modal {
                                    if state.output_lines.len() >= MAX_AGENT_BUILD_OUTPUT_LINES {
                                        let drop_n = state.output_lines.len() - MAX_AGENT_BUILD_OUTPUT_LINES + 1;
                                        state.output_lines.drain(..drop_n);
                                    }
                                    state.output_lines.push(line);
                                    dirty = true;
                                }
                                if processed < MAX_STREAM_BATCH && batch_start.elapsed() < MAX_STREAM_BATCH_BUDGET {
                                    next_msg = agent_build_rx.try_recv().ok();
                                }
                            }
                            AgentBuildMsg::Done { id, result: Ok(image) } if active_agent_build_id == Some(id) => {
                                active_agent_build_id = None;
                                agent_build_cancel_tx = None;
                                let recipe = agent_build_recipe.take();
                                if let Some(snap) = runtime_mgr.probe_snapshot.as_mut() {
                                    snap.podman_installed = true;
                                    snap.podman_images.insert(image);
                                }
                                if let Some(recipe) = recipe {
                                    let preset = recipe.to_preset(
                                        crate::config::AgentRuntime::Podman,
                                        &runtime_mgr.container_build,
                                    );
                                    let _ = crate::acp::launcher::ensure_agent_dirs_exist(&preset);
                                    let target_name = keys_modal::ensure_recipe_preset_registered(
                                        recipe,
                                        crate::config::AgentRuntime::Podman,
                                        app,
                                        runtime_mgr,
                                    );
                                    app.modal = None;
                                    events::switch_agent_preset(
                                        &target_name,
                                        app,
                                        runtime_mgr,
                                        logger,
                                        env,
                                    )
                                    .await;
                                } else {
                                    app.modal = None;
                                }
                                dirty = true;
                                immediate_draw = true;
                                items_dirty = true;
                            }
                            AgentBuildMsg::Done { id, result: Err(err) } if active_agent_build_id == Some(id) => {
                                active_agent_build_id = None;
                                agent_build_cancel_tx = None;
                                agent_build_recipe = None;
                                if err.contains("cancelled by user") {
                                    app.push_notice("Agent container build cancelled.".to_string());
                                    app.open_agent_picker();
                                } else if let Some(ActiveModal::AgentBuild(state)) = &mut app.modal {
                                    state.phase = AgentBuildPhase::Failed(err);
                                } else {
                                    app.push_notice(format!("Agent container build failed: {err}"));
                                }
                                dirty = true;
                                immediate_draw = true;
                                items_dirty = true;
                            }
                            AgentBuildMsg::Line { .. } | AgentBuildMsg::Done { .. } => {}
                        }
                    }
                }
            }
            maybe_boot = boot_rx.recv() => {
                if let Some(msg) = maybe_boot {
                    handle_runtime_boot_msg(msg, app, runtime_mgr, logger, env).await;
                    dirty = true;
                    immediate_draw = true;
                    items_dirty = true;
                }
            }
            maybe_pipe = pipe_rx.recv() => {
                if let Some(msg) = maybe_pipe
                    && (msg.session_id.is_none() || msg.session_id == app.devacp_session_id)
                {
                    app.items.push(ChatItem::SystemNotice(msg.summary));
                    events::flush_unlogged_items(app, logger);
                    dirty = true;
                    immediate_draw = true;
                    items_dirty = true;
                }
            }
            maybe_err = sandbox_err_rx.recv() => {
                if let Some(err) = maybe_err {
                    handle_sandbox_start_error(err, app);
                    dirty = true;
                    immediate_draw = true;
                }
            }
            runtime_ev = recv_runtime_event(&mut runtime_mgr.state, app.modal.is_none()) => {
                match runtime_ev {
                    RuntimeChannelEvent::McpApproval((mcp_req, mcp_reply)) => {
                        if mcp_reply.is_closed() {
                            push_permission_notice(
                                app,
                                "Permission request expired before display",
                                &sanitize_single_line(&mcp_req.title),
                            );
                        } else {
                            let policy = runtime_mgr.active_mcp_policy().unwrap_or_else(|| {
                                Arc::new(std::sync::RwLock::new(McpPermissionPolicy::default()))
                            });
                            let pre_approved = policy
                                .read()
                                .ok()
                                .and_then(|p| p.check(&mcp_req.target))
                                .is_some();
                            if pre_approved {
                                let _ = mcp_reply.send(McpApprovalDecision::Approved);
                            } else {
                                if !app.terminal_focused {
                                    terminal::emit_terminal_notification(
                                        app.notify_mode,
                                        "devacp",
                                        "Permission required",
                                    );
                                }
                                app.modal = Some(build_mcp_permission_modal(
                                    mcp_req,
                                    mcp_reply,
                                    policy,
                                    perm_expired_tx.clone(),
                                ));
                            }
                        }
                        dirty = true;
                        immediate_draw = true;
                        items_dirty = true;
                    }
                    RuntimeChannelEvent::Acp(Some(first_ev)) => {
                        let batch_start = tokio::time::Instant::now();
                        let mut next_ev = Some(first_ev);
                        let mut processed = 0usize;
                        while let Some(ev) = next_ev.take() {
                            processed += 1;
                            let can_batch = is_streaming_acp_event(&ev);
                            let effect =
                                process_acp_event_in_loop(app, runtime_mgr, logger, env, ev).await;
                            dirty = true;
                            if effect.immediate {
                                immediate_draw = true;
                            }
                            if effect.items_mutated {
                                items_dirty = true;
                            }
                            if can_batch
                                && !effect.immediate
                                && processed < MAX_STREAM_BATCH
                                && batch_start.elapsed() < MAX_STREAM_BATCH_BUDGET
                            {
                                next_ev = runtime::try_recv_acp_event(&mut runtime_mgr.state);
                            }
                        }
                    }
                    RuntimeChannelEvent::McpTool(first_ev) => {
                        app.record_mcp_tool_event(first_ev);
                        let batch_start = tokio::time::Instant::now();
                        let mut processed = 1usize;
                        while processed < MAX_STREAM_BATCH
                            && batch_start.elapsed() < MAX_STREAM_BATCH_BUDGET
                        {
                            let Some(ev) = runtime::try_recv_mcp_tool_event(&mut runtime_mgr.state)
                            else {
                                break;
                            };
                            app.record_mcp_tool_event(ev);
                            processed += 1;
                        }
                        dirty = true;
                        items_dirty = true;
                    }
                    RuntimeChannelEvent::Acp(None) => {
                        events::handle_agent_exited(
                            Some("ACP agent channel closed".to_string()),
                            app,
                            runtime_mgr,
                            logger,
                            env,
                        )
                        .await;
                        dirty = true;
                        immediate_draw = true;
                        items_dirty = true;
                    }
                }
            }
            maybe_term = term_events.next() => {
                match maybe_term {
                    Some(Ok(Event::Key(key))) => {
                        if key.kind != KeyEventKind::Release {
                            pending_ext_action =
                                handle_key_event(app, runtime_mgr, key, logger, env).await;
                            dirty = true;
                            immediate_draw = true;
                            items_dirty = true;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        handle_mouse_event(app, mouse, env.store);
                        dirty = true;
                        immediate_draw = true;
                        items_dirty = true;
                    }
                    Some(Ok(Event::Paste(raw))) => {
                        handle_paste_event_with_runtime(app, Some(runtime_mgr), &raw).await;
                        dirty = true;
                        immediate_draw = true;
                        items_dirty = true;
                    }
                    Some(Ok(Event::FocusGained)) => {
                        app.terminal_focused = true;
                        terminal.invalidate();
                        dirty = true;
                        immediate_draw = true;
                    }
                    Some(Ok(Event::FocusLost)) => {
                        app.terminal_focused = false;
                    }
                    Some(Ok(Event::Resize(_, _))) => {
                        terminal.invalidate();
                        dirty = true;
                        immediate_draw = true;
                    }
                    Some(Err(e)) => {
                        app.items.push(ChatItem::SystemNotice(format!("Terminal error: {e}")));
                        break;
                    }
                    None => break,
                }
            }
        }

        if let Some(action) = pending_ext_action {
            drop(term_events);
            let outcome = run_external_action(
                terminal,
                app,
                action,
                env.store,
                env.mem_cfg,
                env.interactive_shell,
            )
            .await?;
            if outcome == ExternalActionOutcome::ReconnectAgent {
                if runtime_mgr.pending_action.is_none() && app.view == AppView::Chat {
                    events::reconnect_active_agent(app, runtime_mgr, logger, env, None).await;
                } else {
                    runtime_mgr
                        .switch_agent_preserving_infra(
                            app.repo.clone(),
                            app,
                            logger,
                            env.sess_cfg.delete_agent_session_on_exit,
                        )
                        .await;
                }
            }
            runtime_mgr.sync_cockpit_status(app).await;
            term_events = EventStream::new();
            dirty = true;
            immediate_draw = true;
            items_dirty = true;
        }
    }

    app.file_index_tx = None;
    Ok(())
}

fn rect_contains(rect: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

pub(crate) fn handle_mouse_event(app: &mut AppState, mouse: MouseEvent, store: &SessionStore) {
    if !app.mouse {
        return;
    }
    if let Some(modal) = &mut app.modal {
        match mouse.kind {
            MouseEventKind::ScrollUp => match modal {
                ActiveModal::Help => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_sub(3);
                    app.help_search.scroll_to_match = false;
                }
                ActiveModal::MemoryViewer { scroll, .. }
                | ActiveModal::Permission { scroll, .. }
                | ActiveModal::ErrorDialog { scroll, .. }
                | ActiveModal::SandboxError { scroll, .. }
                | ActiveModal::DetailViewer { scroll, .. }
                | ActiveModal::PlanViewer { scroll, .. }
                | ActiveModal::ContextViewer { scroll }
                | ActiveModal::AuthDialog { scroll, .. } => {
                    *scroll = scroll.saturating_sub(3);
                }
                ActiveModal::AgentBuild(state) => {
                    state.scroll = state.scroll.saturating_sub(3);
                }
                ActiveModal::Elicitation(state) => {
                    state.scroll = state.scroll.saturating_sub(3);
                }
                ActiveModal::DiffViewer(state) => {
                    state.scroll = state.scroll.saturating_sub(3);
                }
                _ => {}
            },
            MouseEventKind::ScrollDown => match modal {
                ActiveModal::Help => {
                    app.help_scroll.offset = app.help_scroll.offset.saturating_add(3);
                    app.help_search.scroll_to_match = false;
                }
                ActiveModal::MemoryViewer { scroll, .. }
                | ActiveModal::Permission { scroll, .. }
                | ActiveModal::ErrorDialog { scroll, .. }
                | ActiveModal::SandboxError { scroll, .. }
                | ActiveModal::DetailViewer { scroll, .. }
                | ActiveModal::PlanViewer { scroll, .. }
                | ActiveModal::ContextViewer { scroll }
                | ActiveModal::AuthDialog { scroll, .. } => {
                    *scroll = scroll.saturating_add(3);
                }
                ActiveModal::AgentBuild(state) => {
                    state.scroll = state.scroll.saturating_add(3);
                }
                ActiveModal::Elicitation(state) => {
                    state.scroll = state.scroll.saturating_add(3);
                }
                ActiveModal::DiffViewer(state) => {
                    state.scroll = state.scroll.saturating_add(3);
                }
                _ => {}
            },
            _ => {}
        }
        return;
    }

    let over_minibuffer = app.minibuffer.as_ref().is_some_and(|mb| {
        mb.viewport.max_scroll > 0 && mb.viewport.contains(mouse.column, mouse.row)
    });
    let over_input = app.view == AppView::Chat
        && app.minibuffer.is_none()
        && app.input_viewport.max_scroll > 0
        && app.input_viewport.contains(mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if over_minibuffer {
                app.scroll_minibuffer_up(1);
            } else if over_input {
                app.scroll_input_up(1);
            } else {
                match app.view {
                    AppView::Chat => {
                        app.scroll_up(3);
                        if app.scroll_offset == 0 {
                            load_older_window(app, store);
                        }
                    }
                    AppView::Index => app.index.move_up(),
                }
            }
        }
        MouseEventKind::ScrollDown => {
            if over_minibuffer {
                app.scroll_minibuffer_down(1);
            } else if over_input {
                app.scroll_input_down(1);
            } else {
                match app.view {
                    AppView::Chat => app.scroll_down(3),
                    AppView::Index => app.index.move_down(),
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            handle_left_click(app, mouse);
        }
        _ => {}
    }
}

fn handle_left_click(app: &mut AppState, mouse: MouseEvent) {
    match app.view {
        AppView::Chat => {
            if app
                .mouse_layout
                .plan_banner_area
                .is_some_and(|r| rect_contains(r, mouse.column, mouse.row))
            {
                app.plan_banner_mode = app.plan_banner_mode.cycle();
                return;
            }
            if app.minibuffer.is_none()
                && let Some(input_rect) = app.mouse_layout.input_area
                && rect_contains(input_rect, mouse.column, mouse.row)
            {
                app.exit_transcript_focus();
                let rel_row = mouse.row.saturating_sub(input_rect.y) as usize;
                let rel_col = mouse.column.saturating_sub(input_rect.x.saturating_add(2)) as usize;
                let width = if app.input_viewport.text_width > 0 {
                    app.input_viewport.text_width
                } else {
                    input_rect.width.saturating_sub(2).max(1) as usize
                };
                app.cursor_chars = crate::tui::app::cursor_char_at_click(
                    &app.input,
                    width,
                    app.input_viewport.scroll,
                    rel_row,
                    rel_col,
                );
                app.input_viewport.follow_cursor = true;
                app.last_transcript_click = None;
                return;
            }
            if app
                .mouse_layout
                .transcript_area
                .is_some_and(|r| rect_contains(r, mouse.column, mouse.row))
                && let Some(item_idx) = app
                    .mouse_layout
                    .transcript_row_items
                    .iter()
                    .find(|&&(y, _)| y == mouse.row)
                    .map(|&(_, idx)| idx)
                && let Some(item) = app.items.get(item_idx)
                && item.is_selectable(app.show_thoughts)
                && !crate::tui::app::is_folded_tool_member(&app.items, item_idx, app.collapse_tools)
            {
                app.chat_focus = ChatFocus::Transcript;
                app.auto_scroll = false;
                app.selection_pinned = true;
                app.selected_message_key = app.selection_key_at(item_idx);
                let now = std::time::Instant::now();
                let is_double = app
                    .last_transcript_click
                    .is_some_and(|(prev_idx, prev_ts)| {
                        prev_idx == item_idx
                            && now.saturating_duration_since(prev_ts) <= Duration::from_millis(400)
                    });
                if is_double {
                    app.last_transcript_click = None;
                    let _ = app.open_selected_item_viewer();
                } else {
                    app.last_transcript_click = Some((item_idx, now));
                }
            }
        }
        AppView::Index => {
            if app.minibuffer.is_none()
                && let Some(table_area) = app.mouse_layout.index_table_area
                && rect_contains(table_area, mouse.column, mouse.row)
                && mouse.row > table_area.y
            {
                let target = app
                    .mouse_layout
                    .index_scroll_offset
                    .saturating_add((mouse.row - table_area.y - 1) as usize);
                match app.index.mode {
                    IndexMode::Sessions => {
                        if target < app.index.rows.len() {
                            app.index.selected_row = target;
                        }
                    }
                    IndexMode::Memories => {
                        if target < app.index.memory_rows.len() {
                            app.index.selected_memory_row = target;
                        }
                    }
                }
            }
        }
    }
}

fn accept_agent_probe(active_id: &mut Option<u64>, probe_id: u64) -> bool {
    if *active_id == Some(probe_id) {
        *active_id = None;
        true
    } else {
        false
    }
}

async fn dispatch_next_queued_prompt(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    if app.is_generating || app.modal.is_some() {
        return;
    }
    app.deferred_queued_prompt_dispatch = false;
    if app.read_only || app.session_id.is_empty() {
        return;
    }
    if let Some(next_prompt) = app.pop_queued_prompt_front() {
        keys_chat::forward_prompt_to_agent(app, runtime_mgr, logger, env, next_prompt).await;
    }
}

pub(crate) fn cancel_active_turn(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    logger: &mut Option<SessionLogger>,
    notice: String,
) {
    if let Some(client) = runtime_mgr.ready_client()
        && !app.session_id.is_empty()
    {
        let _ = client.cancel(app.session_id.clone());
    }
    app.stop_turn();
    app.cancel_acp_interactions();
    events::dismiss_mcp_permission_modal(app);
    app.reset_stream_sanitizers();
    app.deferred_queued_prompt_dispatch = false;
    events::flush_unlogged_items(app, logger);
    app.items.push(ChatItem::SystemNotice(notice));
}

fn active_bind_context(app: &AppState) -> BindContext {
    match app.view {
        AppView::Index => match app.index.mode {
            IndexMode::Sessions => BindContext::Index,
            IndexMode::Memories => BindContext::Memories,
        },
        AppView::Chat => match app.chat_focus {
            ChatFocus::Input => BindContext::Chat,
            ChatFocus::Transcript => BindContext::Transcript,
        },
    }
}

async fn handle_key_event(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: crossterm::event::KeyEvent,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let ctx = active_bind_context(app);

    // Global quit/cancel takes priority even inside modals and active prompts.
    if app
        .keymap
        .matches_command(ctx, key, CommandId::QuitOrCancel)
    {
        app.chord_matcher.reset();
        if matches!(
            app.modal,
            Some(ActiveModal::AgentBuild(
                crate::tui::app::AgentBuildModalState {
                    phase: AgentBuildPhase::Building,
                    ..
                }
            ))
        ) {
            app.cancel_agent_build = true;
        } else if app.view == AppView::Chat && app.is_generating {
            cancel_active_turn(
                app,
                runtime_mgr,
                logger,
                "Generation cancelled.".to_string(),
            );
        } else if runtime_mgr.cancel_inline_cmd() {
            app.items.push(ChatItem::SystemNotice(
                "Inline sandbox command cancelled.".to_string(),
            ));
            events::flush_unlogged_items(app, logger);
        } else {
            app.should_quit = true;
        }
        return None;
    }

    if app.modal.is_some() {
        return handle_modal_key(app, runtime_mgr, key, logger, env).await;
    }

    if app.minibuffer.is_some() {
        return handle_minibuffer_key(app, runtime_mgr, key, logger, env).await;
    }

    // Inline autocomplete popups consume keys before chords/bindings.
    match ctx {
        BindContext::Index | BindContext::Memories => {
            app.index.status_flash = None;
        }
        BindContext::Chat => {
            if (app.slash_popup.is_some() || app.file_popup.is_some())
                && app.keymap.matches_command(ctx, key, CommandId::Cancel)
            {
                app.slash_popup = None;
                app.file_popup = None;
                return None;
            }
            if keys_chat::handle_chat_popup_key(app, key) {
                return None;
            }
        }
        BindContext::Transcript | BindContext::Global => {}
    }

    match app.chord_matcher.feed(key, ctx, &app.keymap) {
        ChordFeedResult::Fired(seq) => {
            return execute_command_seq(app, runtime_mgr, &seq, logger, env).await;
        }
        ChordFeedResult::Consumed => return None,
        ChordFeedResult::Passthrough => {}
    }

    if let Some(seq) = app.keymap.resolve_solo(ctx, key).cloned() {
        return execute_command_seq(app, runtime_mgr, &seq, logger, env).await;
    }

    if ctx == BindContext::Chat {
        keys_chat::handle_chat_text_input(app, key);
    }
    None
}

pub(crate) fn detect_dropped_repo_file_path(repo: &RepoContext, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                trimmed
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let (had_file_uri, without_uri) = match unquoted.strip_prefix("file://") {
        Some(rest) => (true, rest.replace("%20", " ")),
        None => (false, unquoted.to_string()),
    };
    let unescaped = without_uri.replace("\\ ", " ");
    if !had_file_uri && !unescaped.starts_with('/') {
        return None;
    }
    let resolved = repo.resolve_safe_path(&unescaped).ok()?;
    if repo.is_git_internal_path(&resolved) || !resolved.is_file() {
        return None;
    }
    Some(repo.relative_display(&resolved))
}

#[cfg(test)]
fn handle_paste_event(app: &mut AppState, raw: &str) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    handle_paste_text(app, &normalized);
}

async fn handle_paste_event_with_runtime(
    app: &mut AppState,
    runtime_mgr: Option<&RuntimeManager>,
    raw: &str,
) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    if app.modal.is_none()
        && app.view == AppView::Chat
        && app.chat_focus == ChatFocus::Input
        && let Some(rt_mgr) = runtime_mgr
        && let Some(rel_path) = detect_dropped_repo_file_path(&app.repo, &normalized)
        && !app.read_only
        && app.pending_attachments.len() < actions::MAX_PENDING_ATTACHMENTS
        && let RuntimeState::Ready(rt) = &rt_mgr.state
    {
        match actions::build_attachment_from_path_async(
            app.repo.clone(),
            rel_path.clone(),
            rt.init.agent_capabilities.prompt.clone(),
        )
        .await
        {
            Ok(att) => {
                let label = att.label.clone();
                app.pending_attachments.push(att);
                app.items.push(ChatItem::SystemNotice(format!(
                    "Attached dropped file: {label}"
                )));
            }
            Err(e) => {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Cannot attach dropped file '{}': {}",
                    sanitize_single_line(&rel_path),
                    sanitize_single_line(&e.to_string())
                )));
            }
        }
        return;
    }
    handle_paste_text(app, &normalized);
}

fn handle_paste_text(app: &mut AppState, normalized: &str) {
    if let Some(ActiveModal::MemoryEditor(ed)) = &mut app.modal {
        let is_content = ed.focus == MemoryEditorField::Content;
        let sanitized = if is_content {
            sanitize_terminal_text(normalized)
        } else {
            sanitize_single_line(normalized)
        };
        let remaining = crate::tui::editor::MAX_CHAT_EDITOR_BYTES
            .saturating_sub(ed.active_buffer_mut().text.len());
        let bounded = truncate_utf8_bytes(&sanitized, remaining);
        if !bounded.is_empty() {
            ed.active_buffer_mut().insert_str(bounded);
            ed.error = None;
        }
        return;
    }

    if let Some(ActiveModal::Elicitation(state)) = &mut app.modal {
        if let Some(buf) = state.focused_text_buffer_mut() {
            let sanitized = sanitize_single_line(normalized);
            let remaining = crate::acp::elicitation::MAX_ELICITATION_STRING_VALUE_BYTES
                .saturating_sub(buf.text.len());
            let bounded = truncate_utf8_bytes(&sanitized, remaining);
            if !bounded.is_empty() {
                buf.insert_str(bounded);
                state.error = None;
            }
        }
        return;
    }

    if matches!(app.modal, Some(ActiveModal::Help)) && app.help_search.editing {
        let sanitized = sanitize_single_line(normalized);
        let remaining = crate::tui::editor::MAX_CHAT_EDITOR_BYTES
            .saturating_sub(app.help_search.input.text.len());
        let bounded = truncate_utf8_bytes(&sanitized, remaining);
        if !bounded.is_empty() {
            app.help_search.input.insert_str(bounded);
            app.refresh_help_search_matches(true);
        }
        return;
    }

    if app.modal.is_some() {
        return;
    }

    if let Some(mb) = app.minibuffer.as_mut() {
        let sanitized = sanitize_single_line(normalized);
        let remaining = crate::tui::editor::MAX_CHAT_EDITOR_BYTES.saturating_sub(mb.buf.text.len());
        let bounded = truncate_utf8_bytes(&sanitized, remaining);
        if !bounded.is_empty() {
            let kind = mb.kind;
            mb.buf.insert_str(bounded);
            mb.viewport.follow_cursor = true;
            mb.history_idx = None;
            if kind == crate::tui::app::MinibufferKind::Command {
                app.refresh_command_popup();
            } else if kind == crate::tui::app::MinibufferKind::TranscriptSearch {
                let q = app
                    .minibuffer
                    .as_ref()
                    .map(|m| m.buf.text.clone())
                    .unwrap_or_default();
                app.update_transcript_search(q);
            } else if kind == crate::tui::app::MinibufferKind::HistorySearch {
                let q = app
                    .minibuffer
                    .as_ref()
                    .map(|m| m.buf.text.clone())
                    .unwrap_or_default();
                app.update_history_search(&q);
            }
        }
        return;
    }

    if app.view != AppView::Chat {
        return;
    }

    if app.chat_focus == ChatFocus::Input {
        let sanitized = sanitize_terminal_text(normalized);
        app.insert_pasted_text(&sanitized);
    }
}

fn push_permission_notice(app: &mut AppState, prefix: &str, tool_title: &str) {
    app.push_notice(format!("{prefix}: {}", sanitize_single_line(tool_title)));
}

fn sandbox_error_summary(clean_message: &str) -> &str {
    clean_message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_end_matches(':'))
        .filter(|line| !line.is_empty())
        .unwrap_or("unknown error")
}

fn handle_sandbox_start_error(err: SandboxStartError, app: &mut AppState) {
    let clean_name = sanitize_single_line(&err.name);
    let clean_message = sanitize_terminal_text(&err.message);
    let summary = sandbox_error_summary(&clean_message);
    app.push_notice(format!("Sandbox '{clean_name}' failed to start: {summary}"));
    if app.sandbox_name.as_deref() == Some(err.name.as_str()) {
        if app.modal.is_none() {
            app.modal = Some(ActiveModal::SandboxError {
                name: clean_name,
                message: clean_message,
                scroll: 0,
            });
        } else {
            app.pending_sandbox_error = Some(SandboxStartError {
                name: err.name,
                message: clean_message,
            });
        }
    }
}

/// Auto-dismiss an open `ActiveModal::Permission` or `ActiveModal::Elicitation`
/// whose reply receiver has been dropped (e.g., due to MCP HTTP client
/// timeout/disconnect, job cancel, or ACP `$/cancel_request`).
pub(crate) fn dismiss_expired_permission_modal(app: &mut AppState) -> bool {
    let expired_perm = matches!(
        &app.modal,
        Some(ActiveModal::Permission {
            reply: Some(tx),
            ..
        }) if tx.is_closed()
    );
    let expired_elicit = matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(state)) if state.is_reply_closed()
    );
    if !expired_perm && !expired_elicit {
        app.promote_next_acp_modal();
        return false;
    }
    if expired_perm {
        if let Some(ActiveModal::Permission { req, .. }) = app.modal.take() {
            let title = req.tool_call.title.unwrap_or_else(|| "tool".to_string());
            push_permission_notice(
                app,
                "Permission request expired (cancelled or timed out)",
                &title,
            );
        }
    } else if app.modal.take().is_some() {
        app.push_notice("Elicitation request expired (cancelled or timed out).".to_string());
    }
    app.promote_next_acp_modal();
    true
}

fn build_mcp_permission_options(
    target: &McpApprovalTarget,
) -> (Vec<PermissionOption>, Vec<(String, SessionPermissionRule)>) {
    let mut options = vec![PermissionOption {
        option_id: "allow".to_string(),
        name: "Allow once".to_string(),
        kind: Some(PermissionOptionKind::AllowOnce),
    }];
    let mut rules: Vec<(String, SessionPermissionRule)> = Vec::new();

    match target {
        McpApprovalTarget::SandboxExec {
            sandbox_name,
            driver,
            run_as,
            rel_cwd,
            argv,
        } => {
            // Root commands are never offered blanket session rules; every call
            // requires explicit per-invocation approval.
            if !run_as.is_root() {
                let exact_label =
                    truncate_chars(&sanitize_single_line(&format_argv_inline(argv)), 44);
                options.push(PermissionOption {
                    option_id: "allow_exact".to_string(),
                    name: format!("Allow exact command for session ({exact_label})"),
                    kind: Some(PermissionOptionKind::AllowAlways),
                });
                rules.push((
                    "allow_exact".to_string(),
                    SessionPermissionRule::SandboxExact {
                        sandbox_name: sandbox_name.clone(),
                        driver: *driver,
                        run_as: *run_as,
                        rel_cwd: rel_cwd.clone(),
                        argv: argv.clone(),
                    },
                ));

                if let Some(prefix) = suggest_safe_command_prefix(argv) {
                    let prefix_label =
                        truncate_chars(&sanitize_single_line(&format_argv_inline(&prefix)), 36);
                    options.push(PermissionOption {
                        option_id: "allow_prefix".to_string(),
                        name: format!(
                            "Allow '{} *' in '{}' for session",
                            prefix_label,
                            sanitize_single_line(sandbox_name)
                        ),
                        kind: Some(PermissionOptionKind::AllowAlways),
                    });
                    rules.push((
                        "allow_prefix".to_string(),
                        SessionPermissionRule::SandboxPrefix {
                            sandbox_name: sandbox_name.clone(),
                            driver: *driver,
                            run_as: *run_as,
                            prefix,
                        },
                    ));
                }

                options.push(PermissionOption {
                    option_id: "allow_sandbox_all".to_string(),
                    name: format!(
                        "Allow all sandbox_exec[user] in '{}' ({}) for session",
                        sanitize_single_line(sandbox_name),
                        driver.as_str()
                    ),
                    kind: Some(PermissionOptionKind::AllowAlways),
                });
                rules.push((
                    "allow_sandbox_all".to_string(),
                    SessionPermissionRule::SandboxAll {
                        sandbox_name: sandbox_name.clone(),
                        driver: *driver,
                        run_as: *run_as,
                    },
                ));
            }
        }
        McpApprovalTarget::RepoEdit { rel_paths } => {
            if let [single] = rel_paths.as_slice() {
                let path_label = truncate_chars(&sanitize_single_line(single), 44);
                options.push(PermissionOption {
                    option_id: "allow_file".to_string(),
                    name: format!("Allow edits to '{path_label}' for session"),
                    kind: Some(PermissionOptionKind::AllowAlways),
                });
                rules.push((
                    "allow_file".to_string(),
                    SessionPermissionRule::RepoEditPath {
                        rel_path: single.clone(),
                    },
                ));
            }
            options.push(PermissionOption {
                option_id: "allow_edit_all".to_string(),
                name: "Allow all repo edits for session".to_string(),
                kind: Some(PermissionOptionKind::AllowAlways),
            });
            rules.push((
                "allow_edit_all".to_string(),
                SessionPermissionRule::RepoEditAll,
            ));
        }
        McpApprovalTarget::Generic => {}
    }

    options.push(PermissionOption {
        option_id: "deny".to_string(),
        name: "Reject".to_string(),
        kind: Some(PermissionOptionKind::RejectOnce),
    });
    options.push(PermissionOption {
        option_id: "deny_reason".to_string(),
        name: "Reject with reason...".to_string(),
        kind: Some(PermissionOptionKind::RejectOnce),
    });

    (options, rules)
}

fn build_mcp_permission_modal(
    mcp_req: McpApprovalRequest,
    mut mcp_reply: oneshot::Sender<McpApprovalDecision>,
    policy: Arc<std::sync::RwLock<McpPermissionPolicy>>,
    expired_tx: mpsc::Sender<()>,
) -> ActiveModal {
    let locations = match &mcp_req.target {
        McpApprovalTarget::RepoEdit { rel_paths } => rel_paths
            .iter()
            .map(|p| ToolCallLocation {
                path: sanitize_single_line(p),
                line: None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let (options, option_rules) = build_mcp_permission_options(&mcp_req.target);
    let (ui_reply_tx, ui_reply_rx) = oneshot::channel::<PermissionOutcome>();
    tokio::spawn(async move {
        tokio::select! {
            res = ui_reply_rx => {
                let decision = match res {
                    Ok(PermissionOutcome::Selected(id)) if id == "allow" => {
                        McpApprovalDecision::Approved
                    }
                    Ok(PermissionOutcome::Selected(id)) => {
                        if let Some((_, rule)) = option_rules.into_iter().find(|(opt_id, _)| opt_id == &id) {
                            if let Ok(mut guard) = policy.write() {
                                guard.add_session_rule(rule);
                            }
                            McpApprovalDecision::Approved
                        } else if let Some(reason) = id.strip_prefix("deny:") {
                            let clean = sanitize_single_line(reason);
                            if clean.is_empty() {
                                McpApprovalDecision::Denied("Rejected by user".to_string())
                            } else {
                                McpApprovalDecision::Denied(clean)
                            }
                        } else {
                            McpApprovalDecision::Denied("Rejected by user".to_string())
                        }
                    }
                    _ => McpApprovalDecision::Denied("Cancelled by user".to_string()),
                };
                let _ = mcp_reply.send(decision);
            }
            _ = mcp_reply.closed() => {
                let _ = expired_tx.try_send(());
            }
        }
    });

    let req = PermissionRequest {
        session_id: None,
        tool_call: PermissionToolCall {
            tool_call_id: None,
            title: Some(sanitize_single_line(&mcp_req.title)),
            kind: Some(sanitize_single_line(&format!("mcp:{}", mcp_req.tool_name))),
            status: None,
            raw_input: Some(serde_json::Value::String(sanitize_terminal_text(
                &mcp_req.preview,
            ))),
            locations,
            text_content: None,
            diffs: Vec::new(),
        },
        options,
    };

    ActiveModal::Permission {
        req,
        reply: Some(ui_reply_tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    }
}

enum ResolvedStartKind {
    Index {
        initial_repo: Option<RepoContext>,
    },
    New {
        repo: RepoContext,
    },
    Resume {
        session_id: String,
        fallback_repo: Option<RepoContext>,
        explicit_agent_override: bool,
    },
}

struct ResumeSpec<'a> {
    session_id: &'a str,
    fallback_repo: Option<&'a RepoContext>,
    cwd_repo: Option<&'a RepoContext>,
    explicit_agent_override: bool,
}

fn prepare_resumed_app(
    store: &SessionStore,
    resume: ResumeSpec<'_>,
    agent_label: &mut String,
    preset: &mut Option<AgentPreset>,
    mcp_label: String,
    ui_cfg: &TuiUiConfig,
) -> Result<(AppState, LoadedSession, Option<RepoContext>)> {
    let loaded = store.load_session(resume.session_id)?;
    let target_repo_ctx =
        RepoContext::discover(Some(PathBuf::from(&loaded.repo_root).as_path())).ok();
    let mut missing_agent_notice: Option<String> = None;

    if !resume.explicit_agent_override && target_repo_ctx.is_some() {
        match runtime::resolve_saved_session_agent(
            loaded.last_agent.as_deref(),
            agent_label,
            &ui_cfg.agents,
        ) {
            runtime::SavedAgentResolution::SwitchTo(saved_name, new_preset) => {
                *agent_label = saved_name;
                *preset = Some(*new_preset);
            }
            runtime::SavedAgentResolution::MissingPreset(missing) => {
                if preset.is_some() {
                    missing_agent_notice = Some(format!(
                        "Saved session used agent '{missing}', which is not configured; continuing with '{agent_label}'."
                    ));
                } else {
                    missing_agent_notice = Some(format!(
                        "Saved session used agent '{missing}', which is not configured; select an agent to continue."
                    ));
                }
            }
            runtime::SavedAgentResolution::KeepCurrent => {}
        }
    }

    let mut app = AppState::new_standalone(
        target_repo_ctx
            .clone()
            .or_else(|| resume.fallback_repo.cloned()),
        resume.cwd_repo.cloned(),
        agent_label.clone(),
        mcp_label,
        ui_cfg.keymap.clone(),
        ui_cfg.theme.clone(),
        ui_cfg.status_bar.clone(),
    );
    app.view = AppView::Chat;
    runtime::populate_app_from_loaded(&mut app, &loaded);
    if let Some(notice) = missing_agent_notice {
        app.items.push(ChatItem::SystemNotice(notice));
    }
    if target_repo_ctx.is_none() {
        app.read_only = true;
        app.agent_status = "read-only".to_string();
        app.items.push(ChatItem::SystemNotice(format!(
            "Repository directory '{}' does not exist; opened session read-only.",
            loaded.repo_root
        )));
    } else if preset.is_some() {
        app.items.push(ChatItem::SystemNotice(
            "Connecting to ACP agent...".to_string(),
        ));
    } else {
        app.items.push(ChatItem::SystemNotice(
            "Select an ACP agent to start...".to_string(),
        ));
    }
    Ok((app, loaded, target_repo_ctx))
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner.rs"]
mod tests;
