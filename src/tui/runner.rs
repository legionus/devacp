// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
use crate::acp::protocol::PermissionOutcome;
use crate::config::{AgentPreset, McpTransportMode};
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::tui::app::{ActiveModal, AppState, ChatItem, LocalCommandOutcome};
use crate::tui::ui;
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyModifiers,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub struct TuiMcpOptions {
    pub enabled: bool,
    pub transport: McpTransportMode,
    pub bind: String,
    pub advertise_url: Option<String>,
}

pub async fn run_tui(
    repo: RepoContext,
    agent_label: String,
    preset: AgentPreset,
    mcp_opts: TuiMcpOptions,
    initial_mode: Option<String>,
) -> Result<()> {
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
    let sess = client.session_new(&repo, attached.servers).await?;

    let mut app = AppState::new(repo, agent_label, &init, &sess, attached.label);
    app.mcp_call_count = attached.call_count;
    let http_server = attached.http_server;

    if let Some(mode_id) = initial_mode
        && apply_mode_selection(&client, sess.session_id.clone(), mode_id.clone())
            .await
            .is_ok()
    {
        app.current_mode = sanitize_single_line(&mode_id);
    }

    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_terminal();
        orig_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let res = event_loop(&mut terminal, &mut app, &client, &mut event_rx).await;

    let _ = restore_terminal();
    client.shutdown().await;
    if let Some(srv) = http_server {
        srv.shutdown().await;
    }
    res
}

fn restore_terminal() -> Result<()> {
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)?;
    Ok(())
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    client: &Arc<AcpClient>,
    event_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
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
                    Some(ev) => handle_acp_event(app, ev),
                    None => {
                        app.items.push(ChatItem::SystemNotice("ACP agent channel closed.".to_string()));
                        app.is_generating = false;
                    }
                }
            }
            maybe_term = term_events.next() => {
                match maybe_term {
                    Some(Ok(Event::Key(key))) => {
                        handle_key_event(app, client, key).await;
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

fn handle_acp_event(app: &mut AppState, ev: AcpEvent) {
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
        AcpEvent::PromptFinished(res) => app.apply_prompt_finished(res),
        AcpEvent::StderrLine(line) => {
            let clean = sanitize_single_line(&line);
            if clean.to_lowercase().contains("error") || clean.to_lowercase().contains("fatal") {
                app.items
                    .push(ChatItem::SystemNotice(format!("[agent stderr] {clean}")));
            }
        }
        AcpEvent::AgentExited => {
            app.is_generating = false;
            app.items
                .push(ChatItem::SystemNotice("ACP agent process exited.".to_string()));
        }
    }
}

async fn handle_key_event(app: &mut AppState, client: &Arc<AcpClient>, key: KeyEvent) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        if app.is_generating {
            let _ = client.cancel(app.session_id.clone());
            app.is_generating = false;
            app.reset_stream_sanitizers();
            app.items
                .push(ChatItem::SystemNotice("Generation cancelled.".to_string()));
        } else {
            app.should_quit = true;
        }
        return;
    }

    if app.modal.is_some() {
        handle_modal_key(app, client, key).await;
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('t') => {
                app.show_thoughts = !app.show_thoughts;
                return;
            }
            KeyCode::Char('m') => {
                app.open_mode_picker();
                return;
            }
            KeyCode::Char('o') => {
                app.open_model_picker();
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::F(1) => {
            app.modal = Some(ActiveModal::Help);
        }
        KeyCode::Esc => {
            if app.is_generating {
                let _ = client.cancel(app.session_id.clone());
                app.items
                    .push(ChatItem::SystemNotice("Cancel requested...".to_string()));
            }
        }
        KeyCode::PageUp => app.scroll_up(10),
        KeyCode::PageDown => app.scroll_down(10),
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::SHIFT)
            {
                app.insert_char('\n');
                return;
            }
            let raw = app.take_input();
            if raw.trim().is_empty() {
                return;
            }
            match app.handle_slash_or_prompt(&raw) {
                LocalCommandOutcome::Handled => {}
                LocalCommandOutcome::Quit => {
                    app.should_quit = true;
                }
                LocalCommandOutcome::SetMode(mode_id) => {
                    match apply_mode_selection(client, app.session_id.clone(), mode_id.clone()).await
                    {
                        Ok(()) => {
                            app.current_mode = mode_id.clone();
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
                    apply_model_selection(app, client, model_id).await;
                }
                LocalCommandOutcome::ForwardToAgent(prompt_text) => {
                    if app.is_generating {
                        app.items.push(ChatItem::SystemNotice(
                            "Agent is still generating; press Esc to cancel first.".to_string(),
                        ));
                        return;
                    }
                    app.items.push(ChatItem::UserMessage(prompt_text.clone()));
                    app.reset_stream_sanitizers();
                    app.auto_scroll = true;
                    app.is_generating = true;
                    client.prompt_async(app.session_id.clone(), prompt_text);
                }
            }
        }
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete_char(),
        KeyCode::Left => app.move_left(),
        KeyCode::Right => app.move_right(),
        KeyCode::Home => app.move_home(),
        KeyCode::End => app.move_end(),
        KeyCode::Up => app.history_up(),
        KeyCode::Down => app.history_down(),
        KeyCode::Char(c) => app.insert_char(c),
        _ => {}
    }
}

async fn handle_modal_key(app: &mut AppState, client: &Arc<AcpClient>, key: KeyEvent) {
    let modal = app.modal.take();
    let Some(mut modal) = modal else {
        return;
    };

    match &mut modal {
        ActiveModal::Permission {
            req,
            reply,
            selected,
        } => {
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
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(outcome);
                    }
                }
                KeyCode::Esc => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(PermissionOutcome::Cancelled);
                    }
                }
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModePicker { selected } => {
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
                KeyCode::Esc => {}
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::ModelPicker { selected } => {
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
                        apply_model_selection(app, client, model.model_id).await;
                    }
                }
                KeyCode::Esc => {}
                _ => {
                    app.modal = Some(modal);
                }
            }
        }
        ActiveModal::Help => match key.code {
            KeyCode::F(1) | KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {}
            _ => app.modal = Some(modal),
        },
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

async fn apply_model_selection(app: &mut AppState, client: &Arc<AcpClient>, model_id: String) {
    // ACP agents like agy expose `model` via configOptions (or direct model id).
    let res = client
        .set_config_option(app.session_id.clone(), "model".to_string(), model_id.clone())
        .await;
    match res {
        Ok(_) => {
            app.current_model = model_id.clone();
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
