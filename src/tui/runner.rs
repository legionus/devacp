// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
use crate::acp::protocol::{InitializeResult, McpServerConfig, PermissionOutcome};
use crate::config::{
    AgentPreset, ClipboardCommand, McpTransportMode, MemoryConfig, MessageFormat, SessionsConfig,
};
use crate::keybindings::KeyAction;
use crate::mcp::http::EmbeddedHttpMcp;
use crate::mcp::tools::McpStoreContext;
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::sessions::{
    CreateSessionParams, ForkSessionParams, LoadedSession, MemoryEntry, MemorySaveParams,
    MemorySource, SessionLogger, SessionRecord, SessionStore, build_replay_context,
    generate_session_id, parse_tag_list, prepend_replay_context, unix_now, validate_memory_key,
};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tui::app::{
    ActiveModal, AgentOption, AppState, ChatFocus, ChatItem, LocalCommandOutcome,
    MemoryEditorField, MemoryEditorState,
};
use crate::tui::clipboard;
use crate::tui::editor;
use crate::tui::index::{AppView, IndexFocus, IndexMode};
use crate::tui::markdown::extract_last_code_block;
use crate::tui::pipe;
use crate::tui::ui;
use crate::util::truncate_chars;
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

static KEYBOARD_ENHANCEMENT_ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct TuiMcpOptions {
    pub enabled: bool,
    pub transport: McpTransportMode,
    pub bind: String,
    pub advertise_url: Option<String>,
}

pub struct TuiUiConfig {
    pub keybindings: crate::keybindings::KeyBindings,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub default_message_format: MessageFormat,
    pub clipboard_command: Option<ClipboardCommand>,
    pub agents: BTreeMap<String, AgentPreset>,
}

#[derive(Debug, Clone)]
pub enum ResumeTarget {
    Latest,
    Id(String),
}

pub enum TuiStartMode {
    Index {
        initial_repo: Option<RepoContext>,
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

pub struct TuiSessionOptions {
    pub config: SessionsConfig,
    pub memory: MemoryConfig,
    pub start: TuiStartMode,
    pub initial_mode: Option<String>,
    pub cwd_repo: Option<RepoContext>,
    pub config_path: Option<PathBuf>,
}

struct RepoRuntime {
    repo: RepoContext,
    agent_label: String,
    client: Arc<AcpClient>,
    event_rx: mpsc::UnboundedReceiver<AcpEvent>,
    init: InitializeResult,
    attached_servers: Vec<McpServerConfig>,
    mcp_label: String,
    http_server: Option<EmbeddedHttpMcp>,
    mcp_call_count: Option<Arc<AtomicU64>>,
}

impl RepoRuntime {
    async fn shutdown(self) {
        self.client.shutdown().await;
        if let Some(srv) = self.http_server {
            srv.shutdown().await;
        }
    }
}

enum RuntimeState {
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

enum PendingChatAction {
    NewSession {
        parent_session_id: Option<String>,
        replay_context: Option<String>,
        title: String,
    },
    AttachExisting {
        loaded: Box<LoadedSession>,
    },
    ContinueCurrentSession {
        was_persisted: bool,
        deferred_tags: Vec<String>,
    },
}

struct RuntimeBootMsg {
    generation: u64,
    repo_root: PathBuf,
    result: std::result::Result<RepoRuntime, String>,
}

struct PipeDoneMsg {
    session_id: Option<String>,
    summary: String,
}

struct RuntimeManager {
    state: RuntimeState,
    generation: u64,
    agent_label: String,
    preset: AgentPreset,
    presets: BTreeMap<String, AgentPreset>,
    default_message_format: MessageFormat,
    clipboard_command: Option<ClipboardCommand>,
    mcp_opts: TuiMcpOptions,
    store_ctx: Option<McpStoreContext>,
    config_path: Option<PathBuf>,
    boot_tx: mpsc::UnboundedSender<RuntimeBootMsg>,
    pipe_tx: mpsc::UnboundedSender<PipeDoneMsg>,
    pending_action: Option<PendingChatAction>,
}

impl RuntimeManager {
    #[allow(clippy::too_many_arguments)]
    fn new(
        agent_label: String,
        preset: AgentPreset,
        presets: BTreeMap<String, AgentPreset>,
        default_message_format: MessageFormat,
        clipboard_command: Option<ClipboardCommand>,
        mcp_opts: TuiMcpOptions,
        store_ctx: Option<McpStoreContext>,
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
            config_path,
            boot_tx,
            pipe_tx,
            pending_action: None,
        }
    }

    fn effective_message_format(&self, preset: &AgentPreset) -> MessageFormat {
        preset.message_format.unwrap_or(self.default_message_format)
    }

    fn set_active_agent(&mut self, label: String, preset: AgentPreset) {
        self.agent_label = label.clone();
        self.preset = preset;
        if let Some(ctx) = self.store_ctx.as_mut() {
            ctx.agent_label = label;
        }
    }

    fn current_runtime_repo_root(&self) -> Option<PathBuf> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(rt.repo.root.clone()),
            RuntimeState::Connecting { repo_root, .. }
            | RuntimeState::Error { repo_root, .. } => Some(repo_root.clone()),
            RuntimeState::Idle => None,
        }
    }

    fn ready_for(&self, repo_root: &PathBuf) -> bool {
        matches!(
            &self.state,
            RuntimeState::Ready(rt)
                if &rt.repo.root == repo_root && rt.agent_label == self.agent_label
        )
    }

    fn connecting_for(&self, repo_root: &PathBuf) -> bool {
        matches!(
            &self.state,
            RuntimeState::Connecting { repo_root: r, agent_label: a, .. }
                if r == repo_root && a == &self.agent_label
        )
    }

    fn ready_client(&self) -> Option<Arc<AcpClient>> {
        match &self.state {
            RuntimeState::Ready(rt) => Some(Arc::clone(&rt.client)),
            _ => None,
        }
    }

    async fn close_active_session_and_shutdown(
        &mut self,
        app: &mut AppState,
        logger: &mut Option<SessionLogger>,
        delete_agent_session_on_exit: bool,
    ) {
        flush_unlogged_items(app, logger);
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

    async fn ensure_repo_connected(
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
        let store_ctx = self.store_ctx.clone();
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
                store_ctx,
                config_path.as_deref(),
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

pub(crate) fn build_agent_catalog(
    agents: HashMap<String, AgentPreset>,
    active_label: &str,
    active_preset: &AgentPreset,
) -> BTreeMap<String, AgentPreset> {
    let mut catalog: BTreeMap<String, AgentPreset> = agents.into_iter().collect();
    catalog.insert(active_label.to_string(), active_preset.clone());
    catalog
}

fn agent_options_from_presets(presets: &BTreeMap<String, AgentPreset>) -> Vec<AgentOption> {
    presets
        .iter()
        .map(|(name, preset)| {
            let cmd = if preset.args.is_empty() {
                preset.command.clone()
            } else {
                format!("{} {}", preset.command, preset.args.join(" "))
            };
            AgentOption {
                name: name.clone(),
                command_summary: sanitize_single_line(&cmd),
            }
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum SavedAgentResolution {
    KeepCurrent,
    SwitchTo(String, AgentPreset),
    MissingPreset(String),
}

fn resolve_saved_session_agent(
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
        SavedAgentResolution::SwitchTo(raw.to_string(), preset.clone())
    } else {
        SavedAgentResolution::MissingPreset(sanitize_single_line(raw))
    }
}

#[allow(clippy::too_many_arguments)]
async fn boot_repo_runtime(
    repo: RepoContext,
    agent_label: String,
    preset: &AgentPreset,
    mcp_enabled: bool,
    mcp_transport: McpTransportMode,
    mcp_bind: &str,
    mcp_advertise_url: Option<&str>,
    store_ctx: Option<McpStoreContext>,
    config_path: Option<&std::path::Path>,
) -> std::result::Result<RepoRuntime, String> {
    let (client, event_rx) = AcpClient::spawn(preset, &repo.root)
        .map_err(|e| sanitize_single_line(&format!("{e:#}")))?;
    let init = match client.initialize().await {
        Ok(v) => v,
        Err(e) => {
            client.shutdown().await;
            return Err(sanitize_single_line(&format!("{e:#}")));
        }
    };
    let attached = match attach_embedded_mcp(
        &repo,
        &init,
        mcp_enabled,
        mcp_transport,
        mcp_bind,
        mcp_advertise_url,
        store_ctx,
        config_path,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            client.shutdown().await;
            return Err(sanitize_single_line(&format!("{e:#}")));
        }
    };

    Ok(RepoRuntime {
        repo,
        agent_label,
        client,
        event_rx,
        init,
        attached_servers: attached.servers,
        mcp_label: attached.label,
        http_server: attached.http_server,
        mcp_call_count: attached.call_count,
    })
}

async fn recv_acp_event(state: &mut RuntimeState) -> Option<AcpEvent> {
    match state {
        RuntimeState::Ready(rt) => rt.event_rx.recv().await,
        _ => std::future::pending().await,
    }
}

pub async fn run_tui(
    mut agent_label: String,
    mut preset: AgentPreset,
    mcp_opts: TuiMcpOptions,
    ui_cfg: TuiUiConfig,
    sess_opts: TuiSessionOptions,
) -> Result<()> {
    let store = SessionStore::from_config(&sess_opts.config)?;
    let (boot_tx, mut boot_rx) = mpsc::unbounded_channel::<RuntimeBootMsg>();
    let (pipe_tx, mut pipe_rx) = mpsc::unbounded_channel::<PipeDoneMsg>();

    let mut resumed_loaded: Option<(LoadedSession, Option<RepoContext>)> = None;
    let mut initial_app = match &sess_opts.start {
        TuiStartMode::Index { initial_repo } => AppState::new_standalone(
            initial_repo.clone(),
            sess_opts.cwd_repo.clone(),
            agent_label.clone(),
            mcp_label_hint(&mcp_opts),
            ui_cfg.keybindings,
            ui_cfg.theme,
            ui_cfg.status_bar,
        ),
        TuiStartMode::NewSession { repo } => {
            let mut app = AppState::new_standalone(
                Some(repo.clone()),
                sess_opts.cwd_repo.clone(),
                agent_label.clone(),
                mcp_label_hint(&mcp_opts),
                ui_cfg.keybindings,
                ui_cfg.theme,
                ui_cfg.status_bar,
            );
            app.view = AppView::Chat;
            app.items
                .push(ChatItem::SystemNotice("Connecting to ACP agent...".to_string()));
            app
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
            let loaded = store.load_session(&id)?;
            let target_repo_ctx =
                RepoContext::discover(Some(PathBuf::from(&loaded.repo_root).as_path())).ok();
            let mut missing_agent_notice: Option<String> = None;

            if !explicit_agent_override && target_repo_ctx.is_some() {
                match resolve_saved_session_agent(
                    loaded.last_agent.as_deref(),
                    &agent_label,
                    &ui_cfg.agents,
                ) {
                    SavedAgentResolution::SwitchTo(saved_name, new_preset) => {
                        agent_label = saved_name;
                        preset = new_preset;
                    }
                    SavedAgentResolution::MissingPreset(missing) => {
                        missing_agent_notice = Some(format!(
                            "Saved session used agent '{missing}', which is not configured; continuing with '{agent_label}'."
                        ));
                    }
                    SavedAgentResolution::KeepCurrent => {}
                }
            }

            let mut app = AppState::new_standalone(
                target_repo_ctx.clone().or_else(|| repo.clone()),
                sess_opts.cwd_repo.clone(),
                agent_label.clone(),
                mcp_label_hint(&mcp_opts),
                ui_cfg.keybindings,
                ui_cfg.theme,
                ui_cfg.status_bar,
            );
            app.view = AppView::Chat;
            populate_app_from_loaded(&mut app, &loaded);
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
            } else {
                app.items
                    .push(ChatItem::SystemNotice("Connecting to ACP agent...".to_string()));
            }
            resumed_loaded = Some((loaded, target_repo_ctx));
            app
        }
    };

    initial_app.message_format = preset
        .message_format
        .unwrap_or(ui_cfg.default_message_format);
    initial_app.available_agents = agent_options_from_presets(&ui_cfg.agents);
    initial_app.index.refresh(&store)?;

    let mcp_store_ctx = if sess_opts.config.enabled || sess_opts.memory.enabled {
        Some(McpStoreContext {
            store: store.clone(),
            sessions_enabled: sess_opts.config.enabled,
            memory: sess_opts.memory.clone(),
            agent_label: initial_app.agent_label.clone(),
        })
    } else {
        None
    };
    let mut runtime_mgr = RuntimeManager::new(
        agent_label,
        preset,
        ui_cfg.agents,
        ui_cfg.default_message_format,
        ui_cfg.clipboard_command,
        mcp_opts,
        mcp_store_ctx,
        sess_opts.config_path.clone(),
        boot_tx,
        pipe_tx,
    );
    let mut logger: Option<SessionLogger> = None;

    match &sess_opts.start {
        TuiStartMode::Index {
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
        TuiStartMode::Index { initial_repo: None } => {}
        TuiStartMode::NewSession { repo } => {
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
        TuiStartMode::ResumeSession { .. } => {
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

    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_terminal();
        orig_hook(info);
    }));

    enter_tui_terminal()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let res = event_loop(
        &mut terminal,
        &mut initial_app,
        &mut runtime_mgr,
        &mut boot_rx,
        &mut pipe_rx,
        &store,
        &mut logger,
        &sess_opts.config,
        &sess_opts.memory,
        sess_opts.initial_mode.as_deref(),
    )
    .await;

    let _ = restore_terminal();
    runtime_mgr
        .close_active_session_and_shutdown(
            &mut initial_app,
            &mut logger,
            sess_opts.config.delete_agent_session_on_exit,
        )
        .await;
    res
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

fn enter_tui_terminal() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    if supports_keyboard_enhancement().unwrap_or(false)
        && execute!(
            stdout,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        KEYBOARD_ENHANCEMENT_ACTIVE.store(true, Ordering::SeqCst);
    }
    Ok(())
}

fn restore_terminal() -> Result<()> {
    let mut stdout = io::stdout();
    if KEYBOARD_ENHANCEMENT_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    disable_raw_mode()?;
    execute!(stdout, LeaveAlternateScreen, DisableMouseCapture)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalEditTarget {
    ChatInput,
    MemoryEditorContent,
}

#[allow(clippy::too_many_arguments)]
async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    boot_rx: &mut mpsc::UnboundedReceiver<RuntimeBootMsg>,
    pipe_rx: &mut mpsc::UnboundedReceiver<PipeDoneMsg>,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    mem_cfg: &MemoryConfig,
    initial_mode: Option<&str>,
) -> Result<()> {
    let mut term_events = EventStream::new();
    let mut tick_interval = tokio::time::interval(Duration::from_millis(100));

    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        if app.should_quit {
            break;
        }

        let mut pending_ext_edit: Option<ExternalEditTarget> = None;

        tokio::select! {
            _ = tick_interval.tick() => {
                if app.is_generating {
                    app.tick = app.tick.wrapping_add(1);
                }
            }
            maybe_boot = boot_rx.recv() => {
                if let Some(msg) = maybe_boot {
                    handle_runtime_boot_msg(
                        msg,
                        app,
                        runtime_mgr,
                        store,
                        logger,
                        sess_cfg,
                        initial_mode,
                    ).await;
                }
            }
            maybe_pipe = pipe_rx.recv() => {
                if let Some(msg) = maybe_pipe
                    && (msg.session_id.is_none() || msg.session_id == app.devacp_session_id)
                {
                    app.items.push(ChatItem::SystemNotice(msg.summary));
                }
            }
            maybe_ev = recv_acp_event(&mut runtime_mgr.state) => {
                match maybe_ev {
                    Some(ev) => handle_acp_event(app, ev, logger),
                    None => {
                        app.is_generating = false;
                        flush_unlogged_items(app, logger);
                        app.items.push(ChatItem::SystemNotice("ACP agent channel closed.".to_string()));
                        let old = std::mem::replace(&mut runtime_mgr.state, RuntimeState::Idle);
                        if let RuntimeState::Ready(rt) = old {
                            let root = rt.repo.root.clone();
                            rt.shutdown().await;
                            runtime_mgr.state = RuntimeState::Error {
                                repo_root: root,
                                message: "disconnected".to_string(),
                            };
                        }
                        app.detach_agent_runtime("disconnected".to_string());
                    }
                }
            }
            maybe_term = term_events.next() => {
                match maybe_term {
                    Some(Ok(Event::Key(key))) => {
                        if key.kind != KeyEventKind::Release {
                            pending_ext_edit = handle_key_event(
                                app,
                                runtime_mgr,
                                key,
                                store,
                                logger,
                                sess_cfg,
                                mem_cfg,
                                initial_mode,
                            ).await;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => match app.view {
                                AppView::Chat => app.scroll_up(3),
                                AppView::Index => app.index.move_up(),
                            },
                            MouseEventKind::ScrollDown => match app.view {
                                AppView::Chat => app.scroll_down(3),
                                AppView::Index => app.index.move_down(),
                            },
                            _ => {}
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        app.items.push(ChatItem::SystemNotice(format!("Terminal error: {e}")));
                        break;
                    }
                    None => break,
                }
            }
        }

        if let Some(target) = pending_ext_edit {
            drop(term_events);
            run_external_edit_target(terminal, app, target, mem_cfg).await?;
            term_events = EventStream::new();
        }
    }

    Ok(())
}

async fn run_external_edit_target(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    target: ExternalEditTarget,
    mem_cfg: &MemoryConfig,
) -> Result<()> {
    let (initial_text, max_bytes) = match target {
        ExternalEditTarget::ChatInput => (app.input.clone(), editor::MAX_CHAT_EDITOR_BYTES),
        ExternalEditTarget::MemoryEditorContent => match &app.modal {
            Some(ActiveModal::MemoryEditor(ed)) => {
                (ed.content.text.clone(), mem_cfg.max_memory_bytes)
            }
            _ => return Ok(()),
        },
    };

    restore_terminal()?;
    let edit_res = tokio::task::spawn_blocking(move || {
        editor::edit_in_external_editor(&initial_text, ".md", max_bytes)
    })
    .await;
    enter_tui_terminal()?;
    terminal.clear()?;

    let outcome = match edit_res {
        Ok(res) => res,
        Err(e) => Err(anyhow::anyhow!("External editor task failed: {e}")),
    };

    match target {
        ExternalEditTarget::ChatInput => match outcome {
            Ok(edited) => {
                app.input = edited;
                app.cursor_chars = app.input.chars().count();
                app.history_idx = None;
            }
            Err(e) => {
                app.items.push(ChatItem::SystemNotice(format!(
                    "External editor failed: {e}"
                )));
            }
        },
        ExternalEditTarget::MemoryEditorContent => {
            if let Some(ActiveModal::MemoryEditor(ed)) = &mut app.modal {
                match outcome {
                    Ok(edited) => {
                        ed.content.set_text(edited);
                        ed.error = None;
                    }
                    Err(e) => {
                        ed.error = Some(format!("External editor failed: {e}"));
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_runtime_boot_msg(
    msg: RuntimeBootMsg,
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
                run_pending_chat_action(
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

async fn run_pending_chat_action(
    action: PendingChatAction,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) {
    flush_unlogged_items(app, logger);

    // Close any previous ACP session on the same runtime before creating/attaching another.
    if !app.session_id.is_empty()
        && let RuntimeState::Ready(rt) = &mut runtime_mgr.state
    {
        let agent_deleted = if sess_cfg.delete_agent_session_on_exit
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
        app.session_id.clear();
    }
    *logger = None;

    let RuntimeState::Ready(rt) = &mut runtime_mgr.state else {
        return;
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
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Failed to create ACP session: {}",
                        sanitize_single_line(&e.to_string())
                    )));
                    return;
                }
            };

            app.attach_agent_session(
                rt.repo.clone(),
                &rt.init,
                &sess,
                rt.mcp_label.clone(),
                rt.mcp_call_count.as_ref().map(Arc::clone),
            );
            if let Some(mode_id) = initial_mode
                && apply_mode_selection(&rt.client, sess.session_id.clone(), mode_id.to_string())
                    .await
                    .is_ok()
            {
                app.current_mode = sanitize_single_line(mode_id);
            }

            app.items = app.connection_notices();
            app.pending_replay_context = replay_context;
            app.active_parent_session_id = parent_session_id.clone();
            app.session_title = if title.is_empty() {
                None
            } else {
                Some(title.clone())
            };
            app.scroll_offset = 0;
            app.auto_scroll = true;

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
                    acp_session_id: sess.session_id.clone(),
                    title,
                    ts: unix_now(),
                };
                if let Ok(l) = SessionLogger::create_deferred(store, params) {
                    app.devacp_session_id = Some(sid);
                    *logger = Some(l);
                }
            } else {
                app.devacp_session_id = None;
            }
            if let Some(pid) = &parent_session_id {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Branched from session {pid}."
                )));
            }
            app.flushed_item_count = app.items.len();
            let _ = app.index.refresh(store);
        }
        PendingChatAction::AttachExisting { loaded } => {
            let mut resumed_natively = false;
            let can_native_load = !sess_cfg.delete_agent_session_on_exit
                && !loaded.agent_session_deleted
                && rt.init.supports_load_session()
                && loaded.last_agent.as_deref() == Some(app.agent_label.as_str());

            let sess = if can_native_load && let Some(ref acp_sid) = loaded.last_acp_session_id {
                match rt
                    .client
                    .session_load(acp_sid.clone(), &rt.repo, rt.attached_servers.clone())
                    .await
                {
                    Ok(s) => {
                        while rt.event_rx.try_recv().is_ok() {}
                        resumed_natively = true;
                        s
                    }
                    Err(_) => match rt
                        .client
                        .session_new(&rt.repo, rt.attached_servers.clone())
                        .await
                    {
                        Ok(s) => s,
                        Err(e) => {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Failed to create ACP session: {e}"
                            )));
                            return;
                        }
                    },
                }
            } else {
                match rt
                    .client
                    .session_new(&rt.repo, rt.attached_servers.clone())
                    .await
                {
                    Ok(s) => s,
                    Err(e) => {
                        app.items.push(ChatItem::SystemNotice(format!(
                            "Failed to create ACP session: {e}"
                        )));
                        return;
                    }
                }
            };

            app.attach_agent_session(
                rt.repo.clone(),
                &rt.init,
                &sess,
                rt.mcp_label.clone(),
                rt.mcp_call_count.as_ref().map(Arc::clone),
            );
            populate_app_from_loaded(app, &loaded);
            app.items.extend(app.connection_notices());

            let how = if resumed_natively {
                "native agent session/load"
            } else {
                app.pending_replay_context =
                    build_replay_context(&loaded.replay_turns, sess_cfg.max_replay_bytes);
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
                let _ = store.attach_resume_meta(
                    &loaded.id,
                    &app.agent_label,
                    &app.current_model,
                    &app.current_mode,
                    &sess.session_id,
                    rt.repo.branch.as_deref().unwrap_or(""),
                );
                *logger = SessionLogger::from_existing(store, loaded.id.clone()).ok();
            }
            let _ = app.index.refresh(store);
        }
        PendingChatAction::ContinueCurrentSession {
            was_persisted,
            deferred_tags,
        } => {
            let sess = match rt
                .client
                .session_new(&rt.repo, rt.attached_servers.clone())
                .await
            {
                Ok(s) => s,
                Err(e) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Failed to create ACP session: {}",
                        sanitize_single_line(&e.to_string())
                    )));
                    app.flushed_item_count = app.items.len();
                    return;
                }
            };

            app.attach_agent_session(
                rt.repo.clone(),
                &rt.init,
                &sess,
                rt.mcp_label.clone(),
                rt.mcp_call_count.as_ref().map(Arc::clone),
            );
            if let Some(mode_id) = initial_mode
                && apply_mode_selection(&rt.client, sess.session_id.clone(), mode_id.to_string())
                    .await
                    .is_ok()
            {
                app.current_mode = sanitize_single_line(mode_id);
            }

            app.pending_replay_context =
                build_replay_context(&app.active_replay_turns(), sess_cfg.max_replay_bytes);
            app.needs_acp_rebuild = false;

            if sess_cfg.enabled {
                if was_persisted && let Some(ref sid) = app.devacp_session_id {
                    let _ = store.attach_resume_meta(
                        sid,
                        &app.agent_label,
                        &app.current_model,
                        &app.current_mode,
                        &sess.session_id,
                        rt.repo.branch.as_deref().unwrap_or(""),
                    );
                    *logger = SessionLogger::from_existing(store, sid.clone()).ok();
                } else if let Some(sid) = app
                    .devacp_session_id
                    .clone()
                    .or_else(|| generate_session_id().ok())
                {
                    let params = CreateSessionParams {
                        id: sid.clone(),
                        parent_session_id: app.active_parent_session_id.clone(),
                        repo_root: rt.repo.root.to_string_lossy().into_owned(),
                        repo_name: rt.repo.repo_name(),
                        git_branch: rt.repo.branch.clone().unwrap_or_default(),
                        agent: app.agent_label.clone(),
                        model: app.current_model.clone(),
                        mode: app.current_mode.clone(),
                        acp_session_id: sess.session_id.clone(),
                        title: app.session_title.clone().unwrap_or_default(),
                        ts: unix_now(),
                    };
                    if let Ok(mut l) = SessionLogger::create_deferred(store, params) {
                        if !deferred_tags.is_empty() {
                            let _ = l.modify_tags(&deferred_tags, &[]);
                        }
                        app.devacp_session_id = Some(sid);
                        *logger = Some(l);
                    }
                }
            }

            let ctx_desc = if app.pending_replay_context.is_some() {
                "context replay on next prompt"
            } else {
                "fresh agent context"
            };
            app.items.extend(app.connection_notices());
            app.items.push(ChatItem::SystemNotice(format!(
                "Switched to agent {} ({ctx_desc}).",
                app.agent_name
            )));
            app.flushed_item_count = app.items.len();
            let _ = app.index.refresh(store);
        }
    }
}

fn populate_app_from_loaded(app: &mut AppState, loaded: &LoadedSession) {
    app.items = loaded.items.clone();
    app.flushed_item_count = app.items.len();
    app.devacp_session_id = Some(loaded.id.clone());
    app.active_parent_session_id = loaded.parent_session_id.clone();
    app.session_title = if loaded.title.is_empty() {
        None
    } else {
        Some(loaded.title.clone())
    };
    app.pending_replay_context = None;
    app.chat_focus = ChatFocus::Input;
    app.close_pipe_prompt();
    app.selected_message_idx = None;
    app.needs_acp_rebuild = false;
    app.scroll_offset = 0;
    app.auto_scroll = true;
}

fn flush_unlogged_items(app: &mut AppState, logger: &mut Option<SessionLogger>) {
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

fn handle_acp_event(app: &mut AppState, ev: AcpEvent, logger: &mut Option<SessionLogger>) {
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

#[allow(clippy::too_many_arguments)]
async fn handle_key_event(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    mem_cfg: &MemoryConfig,
    initial_mode: Option<&str>,
) -> Option<ExternalEditTarget> {
    if app.keybindings.quit_or_cancel.matches(key) {
        if app.view == AppView::Chat && app.is_generating {
            if let Some(client) = runtime_mgr.ready_client()
                && !app.session_id.is_empty()
            {
                let _ = client.cancel(app.session_id.clone());
            }
            app.is_generating = false;
            app.reset_stream_sanitizers();
            flush_unlogged_items(app, logger);
            app.items
                .push(ChatItem::SystemNotice("Generation cancelled.".to_string()));
        } else {
            app.should_quit = true;
        }
        return None;
    }

    if app.modal.is_some() {
        return handle_modal_key(
            app,
            runtime_mgr,
            key,
            store,
            logger,
            sess_cfg,
            mem_cfg,
            initial_mode,
        )
        .await;
    }

    match app.view {
        AppView::Index => {
            handle_index_key(
                app,
                runtime_mgr,
                key,
                store,
                logger,
                sess_cfg,
                mem_cfg,
                initial_mode,
            )
            .await;
            None
        }
        AppView::Chat => {
            handle_chat_key(
                app,
                runtime_mgr,
                key,
                store,
                logger,
                sess_cfg,
                initial_mode,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_index_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    mem_cfg: &MemoryConfig,
    initial_mode: Option<&str>,
) {
    if app.index.limit_editing {
        if let Some(confirmed) = handle_prompt_edit_key(key, &mut app.index.limit_draft) {
            app.index.limit_editing = false;
            if confirmed {
                app.index.limit_query = std::mem::take(&mut app.index.limit_draft);
                app.index.selected_row = 0;
                app.index.scroll_offset = 0;
                app.index.selected_memory_row = 0;
                app.index.memory_scroll_offset = 0;
                if let Err(e) = app.index.refresh(store) {
                    app.index.status_flash = Some(format!("Filter failed: {e}"));
                }
            } else {
                app.index.limit_draft.clear();
            }
        }
        return;
    }

    if app.index.tag_editing {
        if let Some(confirmed) = handle_prompt_edit_key(key, &mut app.index.tag_draft) {
            if confirmed {
                if let Err(e) = app.index.apply_tag_edit(store) {
                    app.index.tag_editing = false;
                    app.index.tag_draft.clear();
                    app.index.status_flash = Some(format!("Tag update failed: {e}"));
                }
            } else {
                app.index.tag_editing = false;
                app.index.tag_draft.clear();
            }
        }
        return;
    }

    app.index.status_flash = None;

    if app.keybindings.help.matches(key) || key.code == KeyCode::Char('?') {
        app.modal = Some(ActiveModal::Help);
        return;
    }
    if app.keybindings.sessions_index.matches(key) {
        if !app.session_id.is_empty() || !app.items.is_empty() {
            app.view = AppView::Chat;
        }
        return;
    }
    if app.keybindings.agent_picker.matches(key) {
        app.open_agent_picker();
        return;
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => app.index.move_up(),
        KeyCode::Down | KeyCode::Char('j') => app.index.move_down(),
        KeyCode::PageUp => app.index.page_up(15),
        KeyCode::PageDown => app.index.page_down(15),
        KeyCode::Home | KeyCode::Char('g') => app.index.jump_top(),
        KeyCode::End | KeyCode::Char('G') => app.index.jump_bottom(),
        KeyCode::Tab => {
            if !app.index.sidebar_visible {
                app.index.sidebar_visible = true;
                app.index.focus = IndexFocus::Folders;
            } else {
                app.index.focus = match app.index.focus {
                    IndexFocus::Folders => IndexFocus::Sessions,
                    IndexFocus::Sessions => IndexFocus::Folders,
                };
            }
        }
        KeyCode::Char('b') => {
            app.index.sidebar_visible = !app.index.sidebar_visible;
            if !app.index.sidebar_visible {
                app.index.focus = IndexFocus::Sessions;
            }
        }
        KeyCode::Char('c') => {
            app.open_folder_picker();
        }
        KeyCode::Char('a') => {
            app.open_agent_picker();
        }
        KeyCode::Char('1') => app.index.set_mode(IndexMode::Sessions),
        KeyCode::Char('2') => app.index.set_mode(IndexMode::Memories),
        KeyCode::Char('M') => app.index.toggle_mode(),
        KeyCode::Char('T') => {
            app.index.begin_tag_edit();
        }
        KeyCode::Char('l') | KeyCode::Char('/') => {
            app.index.limit_draft = app.index.limit_query.clone();
            app.index.limit_editing = true;
        }
        KeyCode::Char('o') => {
            if let Err(e) = app.index.cycle_sort(store) {
                app.index.status_flash = Some(format!("Sort failed: {e}"));
            }
        }
        KeyCode::Char('d') => app.index.toggle_mark_delete(),
        KeyCode::Char('u') => app.index.unmark_delete(),
        KeyCode::Char('$') => {
            match app.index.expunge_marked(store) {
                Ok(deleted_ids) => {
                    if let Some(cur) = &app.devacp_session_id
                        && deleted_ids.iter().any(|d| d == cur)
                    {
                        runtime_mgr
                            .close_active_session_and_shutdown(
                                app,
                                logger,
                                sess_cfg.delete_agent_session_on_exit,
                            )
                            .await;
                        app.devacp_session_id = None;
                        app.items.clear();
                    }
                }
                Err(e) => {
                    app.index.status_flash = Some(format!("Expunge failed: {e}"));
                }
            }
        }
        KeyCode::Char('m') | KeyCode::Char('n') => {
            let Some(repo_ctx) = resolve_target_repo_for_new(app) else {
                app.index.status_flash =
                    Some("No existing repository directory selected.".to_string());
                return;
            };
            match app.index.mode {
                IndexMode::Sessions => {
                    start_new_chat_session(
                        repo_ctx,
                        None,
                        None,
                        String::new(),
                        app,
                        runtime_mgr,
                        store,
                        logger,
                        sess_cfg,
                        initial_mode,
                    )
                    .await;
                }
                IndexMode::Memories => {
                    if !mem_cfg.enabled {
                        app.index.status_flash =
                            Some("Memory storage is disabled in config.".to_string());
                        return;
                    }
                    app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::new_blank(
                        repo_ctx.root.clone(),
                        repo_ctx.repo_name(),
                    )));
                }
            }
        }
        KeyCode::Char('e') => {
            if app.index.mode == IndexMode::Memories {
                if !mem_cfg.enabled {
                    app.index.status_flash =
                        Some("Memory storage is disabled in config.".to_string());
                    return;
                }
                let Some(mem) = app.index.selected_memory().cloned() else {
                    app.index.status_flash = Some("No memory note selected to edit.".to_string());
                    return;
                };
                match store.get_memory_by_id(mem.id) {
                    Ok(Some(entry)) => {
                        app.modal =
                            Some(ActiveModal::MemoryEditor(MemoryEditorState::from_entry(&entry)));
                    }
                    Ok(None) => {
                        app.index.status_flash = Some("Memory note no longer exists.".into());
                        let _ = app.index.refresh(store);
                    }
                    Err(e) => {
                        app.index.status_flash = Some(format!("Failed to load memory: {e}"));
                    }
                }
            }
        }
        KeyCode::Char('f') => {
            let Some(summary) = app.index.selected_session().cloned() else {
                app.index.status_flash = Some("No session selected to fork.".to_string());
                return;
            };
            if let Err(msg) = fork_session_and_attach(
                &summary.id,
                None,
                app,
                runtime_mgr,
                store,
                logger,
                sess_cfg,
                initial_mode,
            )
            .await
            {
                app.index.status_flash = Some(msg);
            }
        }
        KeyCode::Enter => match app.index.focus {
            IndexFocus::Folders => {
                let idx = app.index.selected_folder;
                switch_folder_and_runtime(app, runtime_mgr, idx, store, logger, sess_cfg).await;
                app.index.focus = IndexFocus::Sessions;
            }
            IndexFocus::Sessions => match app.index.mode {
                IndexMode::Sessions => {
                    let Some(summary) = app.index.selected_session().cloned() else {
                        return;
                    };
                    open_existing_session(
                        &summary.id,
                        app,
                        runtime_mgr,
                        store,
                        logger,
                        sess_cfg,
                        initial_mode,
                    )
                    .await;
                }
                IndexMode::Memories => {
                    let Some(mem) = app.index.selected_memory().cloned() else {
                        return;
                    };
                    match store.get_memory_by_id(mem.id) {
                        Ok(Some(entry)) => {
                            app.modal = Some(ActiveModal::MemoryViewer { entry, scroll: 0 });
                        }
                        Ok(None) => {
                            app.index.status_flash = Some("Memory note no longer exists.".into());
                            let _ = app.index.refresh(store);
                        }
                        Err(e) => {
                            app.index.status_flash = Some(format!("Failed to load memory: {e}"));
                        }
                    }
                }
            },
        },
        _ => {}
    }
}

fn resolve_target_repo_for_new(app: &AppState) -> Option<RepoContext> {
    if let Some(ref filter) = app.index.active_repo_filter
        && let Ok(ctx) = RepoContext::discover(Some(filter.as_path()))
    {
        return Some(ctx);
    }
    if app.index.mode == IndexMode::Memories
        && let Some(mem) = app.index.selected_memory()
        && let Ok(ctx) = RepoContext::discover(Some(PathBuf::from(&mem.repo_root).as_path()))
    {
        return Some(ctx);
    }
    if let Some(sel) = app.index.selected_session()
        && let Ok(ctx) = RepoContext::discover(Some(PathBuf::from(&sel.repo_root).as_path()))
    {
        return Some(ctx);
    }
    app.cwd_repo.clone()
}

async fn switch_folder_and_runtime(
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

#[allow(clippy::too_many_arguments)]
async fn start_new_chat_session(
    repo_ctx: RepoContext,
    parent_session_id: Option<String>,
    replay_context: Option<String>,
    title: String,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) {
    let action = PendingChatAction::NewSession {
        parent_session_id,
        replay_context,
        title,
    };
    app.view = AppView::Chat;
    app.read_only = false;

    if runtime_mgr.ready_for(&repo_ctx.root) {
        run_pending_chat_action(action, app, runtime_mgr, store, logger, sess_cfg, initial_mode)
            .await;
    } else {
        app.items = vec![ChatItem::SystemNotice(format!(
            "Connecting to ACP agent for {}...",
            repo_ctx.root.display()
        ))];
        app.flushed_item_count = app.items.len();
        runtime_mgr.pending_action = Some(action);
        runtime_mgr
            .ensure_repo_connected(
                repo_ctx,
                app,
                logger,
                sess_cfg.delete_agent_session_on_exit,
            )
            .await;
    }
}

async fn open_existing_session(
    session_id: &str,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) {
    let loaded = match store.load_session(session_id) {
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
                apply_agent_selection(&saved_name, new_preset, app, runtime_mgr);
            }
            SavedAgentResolution::MissingPreset(missing) => {
                missing_agent_notice = Some(format!(
                    "Saved session used agent '{missing}', which is not configured; continuing with '{}'.",
                    app.agent_label
                ));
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

    app.view = AppView::Chat;
    populate_app_from_loaded(app, &loaded);
    if let Some(notice) = missing_agent_notice {
        app.items.push(ChatItem::SystemNotice(notice));
    }

    let Ok(repo_ctx) = repo_ctx_res else {
        runtime_mgr
            .close_active_session_and_shutdown(
                app,
                logger,
                sess_cfg.delete_agent_session_on_exit,
            )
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
    let action = PendingChatAction::AttachExisting {
        loaded: Box::new(loaded),
    };
    if runtime_mgr.ready_for(&repo_ctx.root) {
        run_pending_chat_action(action, app, runtime_mgr, store, logger, sess_cfg, initial_mode)
            .await;
    } else {
        app.items.push(ChatItem::SystemNotice(format!(
            "Starting ACP agent for {}...",
            repo_ctx.root.display()
        )));
        app.flushed_item_count = app.items.len();
        runtime_mgr.pending_action = Some(action);
        runtime_mgr
            .ensure_repo_connected(
                repo_ctx,
                app,
                logger,
                sess_cfg.delete_agent_session_on_exit,
            )
            .await;
    }
}

async fn handle_chat_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) -> Option<ExternalEditTarget> {
    if app.chat_focus == ChatFocus::Transcript {
        return handle_transcript_key(
            app,
            runtime_mgr,
            key,
            store,
            logger,
            sess_cfg,
            initial_mode,
        )
        .await;
    }

    if let Some(action) = app.keybindings.resolve(key) {
        match action {
            KeyAction::QuitOrCancel => {}
            KeyAction::Help => {
                app.modal = Some(ActiveModal::Help);
            }
            KeyAction::ExternalEditor => {
                if app.read_only {
                    app.items.push(ChatItem::SystemNotice(
                        "Session is read-only (repository directory missing on disk)."
                            .to_string(),
                    ));
                    return None;
                }
                if app.is_generating {
                    app.items.push(ChatItem::SystemNotice(
                        "Wait for generation to finish or cancel before opening external editor."
                            .to_string(),
                    ));
                    return None;
                }
                return Some(ExternalEditTarget::ChatInput);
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
            KeyAction::ScrollUp => app.scroll_up(10),
            KeyAction::ScrollDown => app.scroll_down(10),
            KeyAction::HistoryPrev => app.history_up(),
            KeyAction::HistoryNext => app.history_down(),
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
                        app.exit_transcript_focus();
                        app.selected_message_idx = None;
                        app.scroll_offset = 0;
                        app.auto_scroll = true;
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
                        app.items.push(ChatItem::SystemNotice(format!(
                            "Session title updated to '{clean}'."
                        )));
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
                            store,
                            logger,
                            sess_cfg,
                            initial_mode,
                        )
                        .await
                        {
                            app.items.push(ChatItem::SystemNotice(msg));
                        }
                    }
                    LocalCommandOutcome::Quit => {
                        app.should_quit = true;
                    }
                    LocalCommandOutcome::SetMode(mode_id) => {
                        if let Some(client) = runtime_mgr.ready_client()
                            && !app.session_id.is_empty()
                        {
                            switch_mode(app, &client, mode_id.clone(), &mode_id, logger).await;
                        } else {
                            app.items.push(ChatItem::SystemNotice(
                                "No active ACP session to switch mode.".to_string(),
                            ));
                        }
                    }
                    LocalCommandOutcome::SetModel(model_id) => {
                        if let Some(client) = runtime_mgr.ready_client()
                            && !app.session_id.is_empty()
                        {
                            apply_model_selection(app, &client, model_id, logger).await;
                        } else {
                            app.items.push(ChatItem::SystemNotice(
                                "No active ACP session to switch model.".to_string(),
                            ));
                        }
                    }
                    LocalCommandOutcome::SwitchAgent(target_name) => {
                        switch_agent_preset(
                            &target_name,
                            app,
                            runtime_mgr,
                            store,
                            logger,
                            sess_cfg,
                            initial_mode,
                        )
                        .await;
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
                                rebuild_acp_session_for_context(app, runtime_mgr, store, sess_cfg)
                                    .await
                        {
                            app.input = prompt_text;
                            app.cursor_chars = app.input.chars().count();
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Failed to rebuild agent context: {e}"
                            )));
                            return None;
                        }
                        let Some(client) = runtime_mgr.ready_client() else {
                            app.items.push(ChatItem::SystemNotice(format!(
                                "ACP agent is not ready (status: {}).",
                                app.agent_status
                            )));
                            return None;
                        };
                        let was_persisted = logger.as_ref().is_some_and(|l| l.is_persisted());
                        app.items.push(ChatItem::user(prompt_text.clone()));
                        flush_unlogged_items(app, logger);
                        if !was_persisted && logger.as_ref().is_some_and(|l| l.is_persisted()) {
                            let _ = app.index.refresh(store);
                        }
                        let wire_prompt = match app.pending_replay_context.take() {
                            Some(replay) => prepend_replay_context(&replay, &prompt_text),
                            None => prompt_text,
                        };
                        app.reset_stream_sanitizers();
                        app.auto_scroll = true;
                        app.is_generating = true;
                        client.prompt_async(app.session_id.clone(), wire_prompt);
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

#[allow(clippy::too_many_arguments)]
async fn handle_transcript_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) -> Option<ExternalEditTarget> {
    if app.pipe_prompt.is_some() {
        handle_pipe_prompt_key(app, runtime_mgr, key);
        return None;
    }

    if let Some(action) = app.keybindings.resolve(key) {
        match action {
            KeyAction::QuitOrCancel => return None,
            KeyAction::Help => {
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
        KeyCode::Up | KeyCode::Char('k') => app.select_prev_message(),
        KeyCode::Down | KeyCode::Char('j') => app.select_next_message(),
        KeyCode::Home | KeyCode::Char('g') => app.select_first_message(),
        KeyCode::End | KeyCode::Char('G') => app.select_last_message(),
        KeyCode::Char('y') => {
            if let Some(text) = app
                .selected_message_idx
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
                .selected_message_idx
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
            let idx = app.selected_message_idx?;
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
            let idx = app.selected_message_idx?;
            let selectable = app.selectable_message_indices();
            let old_pos = selectable.iter().position(|&i| i == idx).unwrap_or(0);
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
                if idx < app.flushed_item_count {
                    app.flushed_item_count -= 1;
                }
            }
            if affects_context {
                app.needs_acp_rebuild = true;
            }
            let _ = app.index.refresh(store);
            let remaining = app.selectable_message_indices();
            if remaining.is_empty() {
                app.selected_message_idx = None;
                app.exit_transcript_focus();
            } else {
                app.selected_message_idx = Some(remaining[old_pos.min(remaining.len() - 1)]);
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
            let idx = app.selected_message_idx?;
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
                store,
                logger,
                sess_cfg,
                initial_mode,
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

#[allow(clippy::too_many_arguments)]
async fn fork_session_and_attach(
    source_session_id: &str,
    up_to_seq: Option<i64>,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    initial_mode: Option<&str>,
) -> std::result::Result<(), String> {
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
    let new_id = generate_session_id().map_err(|e| format!("Failed to allocate session id: {e}"))?;
    let title = if source.title.is_empty() {
        String::new()
    } else {
        truncate_chars(&format!("Fork: {}", source.title), 200)
    };
    let forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: source.id,
            new_session_id: new_id,
            up_to_seq,
            title,
            agent: source.last_agent.unwrap_or_else(|| app.agent_label.clone()),
            model: source
                .last_model
                .unwrap_or_else(|| app.current_model.clone()),
            mode: source.last_mode.unwrap_or_else(|| app.current_mode.clone()),
            ts: unix_now(),
        })
        .map_err(|e| format!("Failed to fork session: {e}"))?;

    let _ = app.index.refresh(store);
    open_existing_session(
        &forked.id,
        app,
        runtime_mgr,
        store,
        logger,
        sess_cfg,
        initial_mode,
    )
    .await;
    Ok(())
}

async fn rebuild_acp_session_for_context(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    sess_cfg: &SessionsConfig,
) -> Result<()> {
    let RuntimeState::Ready(rt) = &mut runtime_mgr.state else {
        return Err(anyhow::anyhow!("ACP runtime is not ready"));
    };

    if !app.session_id.is_empty()
        && rt.init.supports_session_delete()
    {
        let _ = rt.client.session_delete(app.session_id.clone()).await;
    }

    let sess = rt
        .client
        .session_new(&rt.repo, rt.attached_servers.clone())
        .await?;

    let prev_mode = app.current_mode.clone();
    let prev_model = app.current_model.clone();
    app.session_id = sess.session_id.clone();
    app.usage_used = 0;
    app.usage_size = 0;

    if !prev_mode.is_empty()
        && apply_mode_selection(&rt.client, sess.session_id.clone(), prev_mode.clone())
            .await
            .is_ok()
    {
        app.current_mode = prev_mode;
    }
    if !prev_model.is_empty()
        && rt
            .client
            .set_config_option(sess.session_id.clone(), "model".to_string(), prev_model.clone())
            .await
            .is_ok()
    {
        app.current_model = prev_model;
    }

    if sess_cfg.enabled
        && let Some(ref sid) = app.devacp_session_id
    {
        let _ = store.attach_resume_meta(
            sid,
            &app.agent_label,
            &app.current_model,
            &app.current_mode,
            &sess.session_id,
            rt.repo.branch.as_deref().unwrap_or(""),
        );
    }

    app.pending_replay_context =
        build_replay_context(&app.active_replay_turns(), sess_cfg.max_replay_bytes);
    app.needs_acp_rebuild = false;
    app.items.push(ChatItem::SystemNotice(
        "Rebuilt agent context from active messages.".to_string(),
    ));
    app.flushed_item_count = app.items.len();
    Ok(())
}

fn handle_prompt_edit_key(key: KeyEvent, draft: &mut String) -> Option<bool> {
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

fn switch_to_index(
    app: &mut AppState,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    mode: IndexMode,
) {
    flush_unlogged_items(app, logger);
    let _ = app.index.refresh(store);
    app.index.mode = mode;
    app.view = AppView::Index;
}

#[allow(clippy::too_many_arguments)]
async fn handle_modal_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    mem_cfg: &MemoryConfig,
    initial_mode: Option<&str>,
) -> Option<ExternalEditTarget> {
    let mut modal = app.modal.take()?;
    let is_cancel = app.keybindings.cancel.matches(key) || key.code == KeyCode::Esc;

    match &mut modal {
        ActiveModal::Permission {
            req,
            reply,
            selected,
        } => {
            let tool_title = req
                .tool_call
                .title
                .clone()
                .unwrap_or_else(|| "tool".to_string());
            if is_cancel {
                if let Some(log) = logger.as_mut() {
                    let _ = log.append(&SessionRecord::PermissionDecision {
                        ts: unix_now(),
                        tool_title,
                        outcome: "cancelled".to_string(),
                    });
                }
                if let Some(tx) = reply.take() {
                    let _ = tx.send(PermissionOutcome::Cancelled);
                }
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
                    if let Some(opt) = req.options.get(idx) {
                        if let Some(log) = logger.as_mut() {
                            let _ = log.append(&SessionRecord::PermissionDecision {
                                ts: unix_now(),
                                tool_title,
                                outcome: opt.option_id.clone(),
                            });
                        }
                        if let Some(tx) = reply.take() {
                            let _ = tx.send(PermissionOutcome::Selected(opt.option_id.clone()));
                        }
                    } else {
                        app.modal = Some(modal);
                    }
                }
                KeyCode::Enter => {
                    let outcome = req
                        .options
                        .get(*selected)
                        .map(|o| PermissionOutcome::Selected(o.option_id.clone()))
                        .unwrap_or(PermissionOutcome::Cancelled);
                    if let Some(log) = logger.as_mut() {
                        let outcome_label = match &outcome {
                            PermissionOutcome::Selected(id) => id.clone(),
                            PermissionOutcome::Cancelled => "cancelled".to_string(),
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
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModePicker { selected } => {
            if is_cancel {
                return None;
            }
            let count = app.available_modes.len();
            if handle_list_nav(key.code, selected, count) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Enter => {
                    if let Some(mode) = app.available_modes.get(*selected).cloned()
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
        ActiveModal::ModelPicker { selected } => {
            if is_cancel {
                return None;
            }
            let count = app.available_models.len();
            if handle_list_nav(key.code, selected, count) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Enter => {
                    if let Some(model) = app.available_models.get(*selected).cloned()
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
        ActiveModal::AgentPicker { selected } => {
            if is_cancel {
                return None;
            }
            let count = app.available_agents.len();
            if handle_list_nav(key.code, selected, count) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Enter => {
                    if let Some(agent) = app.available_agents.get(*selected).cloned() {
                        switch_agent_preset(
                            &agent.name,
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
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::FolderPicker { selected } => {
            if is_cancel {
                return None;
            }
            let count = app.index.folder_count();
            if handle_list_nav(key.code, selected, count) {
                app.modal = Some(modal);
                return None;
            }
            match key.code {
                KeyCode::Enter => {
                    let chosen = *selected;
                    switch_folder_and_runtime(app, runtime_mgr, chosen, store, logger, sess_cfg)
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
                    if !mem_cfg.enabled {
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
            if app.keybindings.external_editor.matches(key) {
                app.modal = Some(modal);
                return Some(ExternalEditTarget::MemoryEditorContent);
            }
            if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                match save_memory_from_editor(ed, store, mem_cfg) {
                    Ok(saved) => {
                        let _ = app.index.refresh(store);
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
                KeyCode::Left => ed.active_buffer_mut().move_left(),
                KeyCode::Right => ed.active_buffer_mut().move_right(),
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
                KeyCode::Backspace => {
                    ed.active_buffer_mut().backspace();
                    ed.error = None;
                }
                KeyCode::Delete => {
                    ed.active_buffer_mut().delete_char();
                    ed.error = None;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    ed.active_buffer_mut().insert_char(c);
                    ed.error = None;
                }
                _ => {}
            }
            app.modal = Some(modal);
        }
        ActiveModal::Help => {
            if app.keybindings.help.matches(key)
                || is_cancel
                || matches!(key.code, KeyCode::Enter | KeyCode::Char('q'))
            {
                return None;
            }
            app.modal = Some(modal);
        }
    }
    None
}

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

async fn switch_mode(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    mode_id: String,
    display_name: &str,
    logger: &mut Option<SessionLogger>,
) {
    match apply_mode_selection(client, app.session_id.clone(), mode_id.clone()).await {
        Ok(()) => {
            app.current_mode = mode_id.clone();
            if let Some(log) = logger.as_mut() {
                let _ = log.append(&SessionRecord::ModeChange {
                    ts: unix_now(),
                    mode: mode_id,
                });
            }
            app.items.push(ChatItem::SystemNotice(format!(
                "Mode switched to '{display_name}'."
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to switch mode: {e}"
            )));
        }
    }
}

async fn apply_mode_selection(
    client: &Arc<AcpClient>,
    session_id: String,
    mode_id: String,
) -> Result<()> {
    if client.set_mode(session_id.clone(), mode_id.clone()).await.is_ok() {
        return Ok(());
    }
    client
        .set_config_option(session_id, "mode".to_string(), mode_id)
        .await
        .map(|_| ())
}

fn apply_agent_selection(
    label: &str,
    preset: AgentPreset,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
) {
    let msg_format = runtime_mgr.effective_message_format(&preset);
    runtime_mgr.set_active_agent(label.to_string(), preset);
    app.agent_label = label.to_string();
    app.agent_name = sanitize_single_line(label);
    app.agent_version.clear();
    app.current_mode.clear();
    app.available_modes.clear();
    app.current_model.clear();
    app.available_models.clear();
    app.config_options.clear();
    app.usage_used = 0;
    app.usage_size = 0;
    app.message_format = msg_format;
}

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
                .selected_message_idx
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
        KeyCode::Left => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.move_left();
            }
        }
        KeyCode::Right => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.move_right();
            }
        }
        KeyCode::Home => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.move_home();
            }
        }
        KeyCode::End => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.move_end();
            }
        }
        KeyCode::Backspace => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.backspace();
            }
            app.pipe_history_idx = None;
        }
        KeyCode::Delete => {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.delete_char();
            }
            app.pipe_history_idx = None;
        }
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            if let Some(buf) = app.pipe_prompt.as_mut() {
                buf.insert_char(c);
            }
            app.pipe_history_idx = None;
        }
        _ => {}
    }
}

fn report_agent_switch_msg(app: &mut AppState, msg: String) {
    if app.view == AppView::Index {
        app.index.status_flash = Some(msg);
    } else {
        app.items.push(ChatItem::SystemNotice(msg));
    }
}

async fn copy_text_and_notify(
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

#[allow(clippy::too_many_arguments)]
async fn switch_agent_preset(
    target_name: &str,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    sess_cfg: &SessionsConfig,
    _initial_mode: Option<&str>,
) {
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
        apply_agent_selection(target, new_preset, app, runtime_mgr);
        app.items.clear();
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
        apply_agent_selection(target, new_preset, app, runtime_mgr);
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
    apply_agent_selection(target, new_preset, app, runtime_mgr);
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

async fn apply_model_selection(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    model_id: String,
    logger: &mut Option<SessionLogger>,
) {
    // ACP agents like agy expose `model` via configOptions (or direct model id).
    let res = client
        .set_config_option(app.session_id.clone(), "model".to_string(), model_id.clone())
        .await;
    match res {
        Ok(_) => {
            app.current_model = model_id.clone();
            if let Some(log) = logger.as_mut() {
                let _ = log.append(&SessionRecord::ModelChange {
                    ts: unix_now(),
                    model: model_id.clone(),
                });
            }
            app.items.push(ChatItem::SystemNotice(format!(
                "Model switched to '{model_id}'."
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to switch model: {e}"
            )));
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_runner.rs"]
mod tests;
