// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
use crate::acp::protocol::PermissionOutcome;
use crate::config::{AgentPreset, McpTransportMode, SessionsConfig};
use crate::keybindings::{KeyAction, KeyBindings};
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::sessions::{
    SessionLogger, SessionRecord, SessionStore, build_replay_context, generate_session_id,
    prepend_replay_context, unix_now,
};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tui::app::{ActiveModal, AppState, ChatItem, LocalCommandOutcome};
use crate::tui::ui;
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
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    pub keybindings: KeyBindings,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
}

#[derive(Debug, Clone)]
pub enum ResumeTarget {
    None,
    Latest,
    Id(String),
}

pub struct TuiSessionOptions {
    pub config: SessionsConfig,
    pub resume: ResumeTarget,
    pub initial_mode: Option<String>,
}

pub async fn run_tui(
    repo: RepoContext,
    agent_label: String,
    preset: AgentPreset,
    mcp_opts: TuiMcpOptions,
    ui_cfg: TuiUiConfig,
    sess_opts: TuiSessionOptions,
) -> Result<()> {
    let store = SessionStore::from_config(&sess_opts.config);
    let loaded_session = match &sess_opts.resume {
        ResumeTarget::None => None,
        ResumeTarget::Latest => {
            let id = store.resolve_for_repo(&repo.root, None)?;
            Some(store.load_session(&id)?)
        }
        ResumeTarget::Id(q) => {
            let id = store.resolve_for_repo(&repo.root, Some(q))?;
            Some(store.load_session(&id)?)
        }
    };

    let (client, mut event_rx) = AcpClient::spawn(&preset, &repo.root)?;
    let init = client.initialize().await?;
    let attached = attach_embedded_mcp(
        &repo,
        &init,
        mcp_opts.enabled,
        mcp_opts.transport,
        &mcp_opts.bind,
        mcp_opts.advertise_url.as_deref(),
    )
    .await?;

    let mut resumed_natively = false;
    let sess = if let Some(ref loaded) = loaded_session {
        let can_native_load = !sess_opts.config.delete_agent_session_on_exit
            && init.supports_load_session()
            && loaded.last_agent.as_deref() == Some(agent_label.as_str());
        if can_native_load && let Some(ref acp_sid) = loaded.last_acp_session_id {
            match client
                .session_load(acp_sid.clone(), &repo, attached.servers.clone())
                .await
            {
                Ok(loaded_sess) => {
                    // Drain historical replay updates already loaded from devacp's JSONL log.
                    while event_rx.try_recv().is_ok() {}
                    resumed_natively = true;
                    loaded_sess
                }
                Err(_) => client.session_new(&repo, attached.servers).await?,
            }
        } else {
            client.session_new(&repo, attached.servers).await?
        }
    } else {
        client.session_new(&repo, attached.servers).await?
    };

    let mut app = AppState::new(
        repo.clone(),
        agent_label.clone(),
        &init,
        &sess,
        attached.label,
        ui_cfg.keybindings,
        ui_cfg.theme,
    );
    app.status_bar = ui_cfg.status_bar;
    app.mcp_call_count = attached.call_count;
    let http_server = attached.http_server;

    if let Some(mode_id) = sess_opts.initial_mode
        && apply_mode_selection(&client, sess.session_id.clone(), mode_id.clone())
            .await
            .is_ok()
    {
        app.current_mode = sanitize_single_line(&mode_id);
    }

    let mut logger = if let Some(loaded) = loaded_session {
        let mut combined_items = loaded.items;
        let how = if resumed_natively {
            "native agent session/load"
        } else {
            app.pending_replay_context =
                build_replay_context(&loaded.replay_turns, sess_opts.config.max_replay_bytes);
            if app.pending_replay_context.is_some() {
                "context replay on next prompt"
            } else {
                "fresh agent context"
            }
        };
        combined_items.extend(app.items);
        combined_items.push(ChatItem::SystemNotice(format!(
            "Resumed session {} ({}).",
            loaded.id, how
        )));
        app.items = combined_items;
        app.flushed_item_count = app.items.len();
        app.devacp_session_id = Some(loaded.id.clone());

        if sess_opts.config.enabled {
            let mut l = SessionLogger::open_append(&store, &loaded.id)?;
            l.append(&SessionRecord::Meta {
                ts: unix_now(),
                devacp_session_id: loaded.id,
                repo_root: repo.root.to_string_lossy().into_owned(),
                repo_name: repo.repo_name(),
                agent: agent_label,
                model: app.current_model.clone(),
                mode: app.current_mode.clone(),
                acp_session_id: sess.session_id.clone(),
            })?;
            Some(l)
        } else {
            None
        }
    } else if sess_opts.config.enabled {
        let devacp_sid = generate_session_id()?;
        let meta = SessionRecord::Meta {
            ts: unix_now(),
            devacp_session_id: devacp_sid.clone(),
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: repo.repo_name(),
            agent: agent_label,
            model: app.current_model.clone(),
            mode: app.current_mode.clone(),
            acp_session_id: sess.session_id.clone(),
        };
        let l = SessionLogger::create_new(&store, devacp_sid.clone(), meta)?;
        app.items.push(ChatItem::SystemNotice(format!(
            "Session ID: {} (resume with --resume {})",
            l.session_id(),
            l.session_id()
        )));
        app.flushed_item_count = app.items.len();
        app.devacp_session_id = Some(devacp_sid);
        Some(l)
    } else {
        None
    };

    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_terminal();
        orig_hook(info);
    }));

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
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let res = event_loop(
        &mut terminal,
        &mut app,
        &client,
        &mut event_rx,
        &store,
        &mut logger,
    )
    .await;

    let _ = restore_terminal();
    flush_unlogged_items(&mut app, &mut logger);
    let agent_deleted = if sess_opts.config.delete_agent_session_on_exit
        && init.supports_session_delete()
    {
        client.session_delete(app.session_id.clone()).await.is_ok()
    } else {
        false
    };
    if let Some(ref mut l) = logger {
        let _ = l.append(&SessionRecord::SessionEnd {
            ts: unix_now(),
            agent_session_deleted: agent_deleted,
        });
    }
    client.shutdown().await;
    if let Some(srv) = http_server {
        srv.shutdown().await;
    }
    res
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

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    client: &Arc<AcpClient>,
    event_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
) -> Result<()> {
    let mut term_events = EventStream::new();
    let mut tick_interval = tokio::time::interval(Duration::from_millis(100));

    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = tick_interval.tick() => {
                if app.is_generating {
                    app.tick = app.tick.wrapping_add(1);
                }
            }
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => handle_acp_event(app, ev, logger),
                    None => {
                        app.items.push(ChatItem::SystemNotice("ACP agent channel closed.".to_string()));
                        app.is_generating = false;
                        flush_unlogged_items(app, logger);
                    }
                }
            }
            maybe_term = term_events.next() => {
                match maybe_term {
                    Some(Ok(Event::Key(key))) => {
                        if key.kind != KeyEventKind::Release {
                            handle_key_event(app, client, key, store, logger).await;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => app.scroll_up(3),
                            MouseEventKind::ScrollDown => app.scroll_down(3),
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
    }

    Ok(())
}

fn flush_unlogged_items(app: &mut AppState, logger: &mut Option<SessionLogger>) {
    let Some(log) = logger.as_mut() else {
        app.flushed_item_count = app.items.len();
        return;
    };
    let start = app.flushed_item_count.min(app.items.len());
    let ts = unix_now();
    for item in &app.items[start..] {
        let rec = match item {
            ChatItem::UserMessage(text) => Some(SessionRecord::UserMessage {
                ts,
                text: text.clone(),
            }),
            ChatItem::AssistantMessage(text) => Some(SessionRecord::AssistantMessage {
                ts,
                text: text.clone(),
            }),
            ChatItem::ThoughtBlock(text) => Some(SessionRecord::Thought {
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
        if let Some(r) = rec {
            let _ = log.append(&r);
        }
    }
    app.flushed_item_count = app.items.len();
}

fn handle_acp_event(app: &mut AppState, ev: AcpEvent, logger: &mut Option<SessionLogger>) {
    match ev {
        AcpEvent::SessionUpdate(upd) => app.apply_session_update(upd),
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

async fn handle_key_event(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    key: KeyEvent,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
) {
    if app.keybindings.quit_or_cancel.matches(key) {
        if app.is_generating {
            let _ = client.cancel(app.session_id.clone());
            app.is_generating = false;
            app.reset_stream_sanitizers();
            flush_unlogged_items(app, logger);
            app.items
                .push(ChatItem::SystemNotice("Generation cancelled.".to_string()));
        } else {
            app.should_quit = true;
        }
        return;
    }

    if app.modal.is_some() {
        handle_modal_key(app, client, key, logger).await;
        return;
    }

    if let Some(action) = app.keybindings.resolve(key) {
        match action {
            KeyAction::QuitOrCancel => {}
            KeyAction::Help => {
                app.modal = Some(ActiveModal::Help);
            }
            KeyAction::Cancel => {
                if app.is_generating {
                    let _ = client.cancel(app.session_id.clone());
                    app.items
                        .push(ChatItem::SystemNotice("Cancel requested...".to_string()));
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
                    return;
                }
                match app.handle_slash_or_prompt(&raw) {
                    LocalCommandOutcome::Handled => {}
                    LocalCommandOutcome::Clear => {
                        flush_unlogged_items(app, logger);
                        app.items.clear();
                        app.scroll_offset = 0;
                        app.auto_scroll = true;
                        app.items
                            .push(ChatItem::SystemNotice("Transcript cleared.".to_string()));
                        app.flushed_item_count = app.items.len();
                    }
                    LocalCommandOutcome::ListSessions => {
                        match store.list_for_repo(&app.repo.root) {
                            Ok(list) if list.is_empty() => {
                                app.items.push(ChatItem::SystemNotice(
                                    "No saved sessions for this repository.".to_string(),
                                ));
                            }
                            Ok(list) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Saved sessions ({}) — resume with `devacp --resume <ID>`:",
                                    list.len()
                                )));
                                for s in list.iter().take(10) {
                                    let current_mark =
                                        if app.devacp_session_id.as_deref() == Some(s.id.as_str()) {
                                            " (current)"
                                        } else {
                                            ""
                                        };
                                    let model = if s.model.is_empty() { "-" } else { &s.model };
                                    app.items.push(ChatItem::SystemNotice(format!(
                                        "  {}{}: {} / {} ({} msgs) \"{}\"",
                                        s.id, current_mark, s.agent, model, s.message_count, s.preview
                                    )));
                                }
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Failed to list sessions: {e}"
                                )));
                            }
                        }
                    }
                    LocalCommandOutcome::Quit => {
                        app.should_quit = true;
                    }
                    LocalCommandOutcome::SetMode(mode_id) => {
                        match apply_mode_selection(client, app.session_id.clone(), mode_id.clone())
                            .await
                        {
                            Ok(()) => {
                                app.current_mode = mode_id.clone();
                                if let Some(log) = logger.as_mut() {
                                    let _ = log.append(&SessionRecord::ModeChange {
                                        ts: unix_now(),
                                        mode: mode_id.clone(),
                                    });
                                }
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Mode switched to '{mode_id}'."
                                )));
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Failed to switch mode: {e}"
                                )));
                            }
                        }
                    }
                    LocalCommandOutcome::SetModel(model_id) => {
                        apply_model_selection(app, client, model_id, logger).await;
                    }
                    LocalCommandOutcome::ForwardToAgent(prompt_text) => {
                        if app.is_generating {
                            let cancel_label = app
                                .keybindings
                                .cancel
                                .primary_label()
                                .unwrap_or_else(|| "/quit".to_string());
                            app.items.push(ChatItem::SystemNotice(format!(
                                "Agent is still generating; press {cancel_label} to cancel first."
                            )));
                            return;
                        }
                        app.items.push(ChatItem::UserMessage(prompt_text.clone()));
                        flush_unlogged_items(app, logger);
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
        return;
    }

    match key.code {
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
}

async fn handle_modal_key(
    app: &mut AppState,
    client: &Arc<AcpClient>,
    key: KeyEvent,
    logger: &mut Option<SessionLogger>,
) {
    let modal = app.modal.take();
    let Some(mut modal) = modal else {
        return;
    };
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
                return;
            }
            let count = req.options.len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    app.modal = Some(modal);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if count > 0 {
                        *selected = (*selected + 1).min(count - 1);
                    }
                    app.modal = Some(modal);
                }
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
                return;
            }
            let count = app.available_modes.len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    app.modal = Some(modal);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if count > 0 {
                        *selected = (*selected + 1).min(count - 1);
                    }
                    app.modal = Some(modal);
                }
                KeyCode::Enter => {
                    if let Some(mode) = app.available_modes.get(*selected).cloned() {
                        match apply_mode_selection(client, app.session_id.clone(), mode.id.clone())
                            .await
                        {
                            Ok(()) => {
                                app.current_mode = mode.id.clone();
                                if let Some(log) = logger.as_mut() {
                                    let _ = log.append(&SessionRecord::ModeChange {
                                        ts: unix_now(),
                                        mode: mode.id.clone(),
                                    });
                                }
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Mode switched to '{}'.",
                                    mode.name
                                )));
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Failed to switch mode: {e}"
                                )));
                            }
                        }
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModelPicker { selected } => {
            if is_cancel {
                return;
            }
            let count = app.available_models.len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected = selected.saturating_sub(1);
                    app.modal = Some(modal);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if count > 0 {
                        *selected = (*selected + 1).min(count - 1);
                    }
                    app.modal = Some(modal);
                }
                KeyCode::Enter => {
                    if let Some(model) = app.available_models.get(*selected).cloned() {
                        apply_model_selection(app, client, model.model_id, logger).await;
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::Help => {
            if app.keybindings.help.matches(key)
                || is_cancel
                || matches!(key.code, KeyCode::Enter | KeyCode::Char('q'))
            {
                return;
            }
            app.modal = Some(modal);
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
