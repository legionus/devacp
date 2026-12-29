// SPDX-License-Identifier: GPL-2.0-or-later

//! Unified key handling and command dispatch for the bottom minibuffer
//! (`:`, `/`, `Pipe to:`, `Limit:`, and `Tags:`).

use crate::keybindings::BindContext;
use crate::rc::commands::{CommandId, CommandLineAction, parse_command_line};
use crate::sanitize::sanitize_single_line;
use crate::tui::app::{AppState, ChatItem, MinibufferKind, TextEditOptions};
use crate::tui::editor::MAX_CHAT_EDITOR_BYTES;
use crate::tui::pipe;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::commands::{eval_runtime_rc_line, execute_command_seq};
use crate::tui::runner::keys_chat::handle_text_buffer_key_with_keymap;
use crate::tui::runner::runtime::{PipeDoneMsg, RuntimeManager};
use crate::tui::runner::terminal::TerminalExternalAction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Handle a key event while any minibuffer input is active.
pub(crate) async fn handle_minibuffer_key(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    key: KeyEvent,
    logger: &mut Option<crate::sessions::SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let kind = app.minibuffer.as_ref().map(|m| m.kind)?;
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    let is_prev = (plain && key.code == KeyCode::Up)
        || app
            .keymap
            .matches_command(BindContext::Chat, key, CommandId::HistoryPrev);
    let is_next = (plain && key.code == KeyCode::Down)
        || app
            .keymap
            .matches_command(BindContext::Chat, key, CommandId::HistoryNext);

    if kind == MinibufferKind::HistorySearch
        && app
            .keymap
            .matches_command(BindContext::Chat, key, CommandId::HistorySearch)
    {
        app.kill_buffer.break_chain();
        app.history_search_next();
        return None;
    }

    if is_prev {
        app.kill_buffer.break_chain();
        if kind == MinibufferKind::Command && app.command_popup.is_some() {
            app.command_popup_prev();
        } else if kind == MinibufferKind::HistorySearch {
            app.history_search_prev();
        } else if !app.minibuffer_move_up() {
            app.minibuffer_history_up();
        }
        return None;
    }
    if is_next {
        app.kill_buffer.break_chain();
        if kind == MinibufferKind::Command && app.command_popup.is_some() {
            app.command_popup_next();
        } else if kind == MinibufferKind::HistorySearch {
            app.history_search_next();
        } else if !app.minibuffer_move_down() {
            app.minibuffer_history_down();
        }
        return None;
    }

    match key.code {
        KeyCode::Esc => {
            app.kill_buffer.break_chain();
            app.close_minibuffer();
            return None;
        }
        KeyCode::Tab if plain && kind == MinibufferKind::Command => {
            app.kill_buffer.break_chain();
            if app.command_popup.is_some() {
                app.command_popup_substitute();
            } else {
                app.open_command_popup_all();
            }
            return None;
        }
        KeyCode::Tab if plain && kind == MinibufferKind::HistorySearch => {
            app.kill_buffer.break_chain();
            insert_selected_history_search(app);
            return None;
        }
        KeyCode::Enter if plain && kind == MinibufferKind::HistorySearch => {
            app.kill_buffer.break_chain();
            insert_selected_history_search(app);
            return None;
        }
        KeyCode::Enter if plain => {
            app.kill_buffer.break_chain();
            if kind == MinibufferKind::Command && app.command_popup.is_some() {
                let current = app
                    .minibuffer
                    .as_ref()
                    .map(|m| m.buf.text.as_str())
                    .unwrap_or("");
                let has_ws = current.chars().any(char::is_whitespace);
                let exact = app
                    .command_popup_selected()
                    .is_some_and(|c| c.name == current);
                if !has_ws && !exact {
                    app.command_popup_substitute();
                } else {
                    app.command_popup = None;
                }
            }
            let raw = app
                .minibuffer
                .as_ref()
                .map(|m| m.buf.text.clone())
                .unwrap_or_default();
            app.close_minibuffer();
            return submit_minibuffer(kind, raw, app, runtime_mgr, logger, env).await;
        }
        _ => {
            let changed = if let Some(mb) = app.minibuffer.as_mut() {
                let c = handle_text_buffer_key_with_keymap(
                    &mut mb.buf,
                    key,
                    &app.keymap,
                    &mut app.kill_buffer,
                    TextEditOptions {
                        multiline: false,
                        max_bytes: Some(MAX_CHAT_EDITOR_BYTES),
                    },
                );
                mb.viewport.follow_cursor = true;
                c
            } else {
                false
            };
            if changed {
                if let Some(mb) = app.minibuffer.as_mut() {
                    mb.history_idx = None;
                }
                if kind == MinibufferKind::Command {
                    app.refresh_command_popup();
                } else if kind == MinibufferKind::TranscriptSearch {
                    let query = app
                        .minibuffer
                        .as_ref()
                        .map(|m| m.buf.text.clone())
                        .unwrap_or_default();
                    app.update_transcript_search(query);
                } else if kind == MinibufferKind::HistorySearch {
                    let query = app
                        .minibuffer
                        .as_ref()
                        .map(|m| m.buf.text.clone())
                        .unwrap_or_default();
                    app.update_history_search(&query);
                }
            } else if kind == MinibufferKind::Command {
                app.refresh_command_popup();
            }
        }
    }
    None
}

async fn submit_minibuffer(
    kind: MinibufferKind,
    raw: String,
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<crate::sessions::SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    match kind {
        MinibufferKind::Command => {
            app.record_command_history(&raw);
            execute_command_line(app, runtime_mgr, &raw, logger, env).await
        }
        MinibufferKind::TranscriptSearch => {
            app.update_transcript_search(raw.clone());
            if !raw.trim().is_empty() && app.transcript_search_matches.is_empty() {
                app.push_notice(format!("No matches for '{}'.", raw.trim()));
            }
            None
        }
        MinibufferKind::HistorySearch => None,
        MinibufferKind::Pipe => {
            submit_pipe_command(app, runtime_mgr, raw);
            None
        }
        MinibufferKind::IndexLimit => {
            app.index.limit_query = raw;
            app.index.selected_row = 0;
            app.index.scroll_offset = 0;
            app.index.selected_memory_row = 0;
            app.index.memory_scroll_offset = 0;
            if let Err(e) = app.index.refresh(env.store) {
                app.index.status_flash = Some(format!("Filter failed: {e}"));
            }
            None
        }
        MinibufferKind::IndexTag => {
            if let Err(e) = app.index.apply_tag_edit(env.store, &raw) {
                app.index.status_flash = Some(format!("Tag update failed: {e}"));
            }
            None
        }
    }
}

fn insert_selected_history_search(app: &mut AppState) {
    let picked = app.history_search_selected().map(str::to_string);
    app.close_minibuffer();
    if let Some(text) = picked {
        app.input = text;
        app.prune_unused_pasted_chunks();
        app.cursor_chars = app.input.chars().count();
        app.input_viewport.scroll = 0;
        app.input_viewport.follow_cursor = true;
        app.history_idx = None;
        app.refresh_slash_popup();
    }
}

fn submit_pipe_command(app: &mut AppState, runtime_mgr: &RuntimeManager, raw_cmd: String) {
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
        .selected_message_index()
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
        let outcome = pipe::pipe_text_to_shell(&trimmed, &text, &cwd, pipe::PIPE_TIMEOUT).await;
        let summary = pipe::format_pipe_summary(&outcome);
        let _ = tx
            .send(PipeDoneMsg {
                session_id,
                summary,
            })
            .await;
    });
}

/// Parse and execute a `:` command-line string against `app.commands`, internal
/// `%`-commands, and direct `devacprc` directives.
pub(crate) async fn execute_command_line(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    raw: &str,
    logger: &mut Option<crate::sessions::SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    match parse_command_line(raw, &app.commands) {
        Ok(CommandLineAction::Empty) => None,
        Ok(CommandLineAction::EvalRc(line)) => {
            eval_runtime_rc_line(app, runtime_mgr, &line, None);
            None
        }
        Ok(CommandLineAction::RunCommands(seq)) => {
            Box::pin(execute_command_seq(app, runtime_mgr, &seq, logger, env)).await
        }
        Err(e) => {
            app.push_notice(sanitize_single_line(&e.to_string()));
            None
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_keys_minibuffer.rs"]
mod tests;
