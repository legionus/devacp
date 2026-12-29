// SPDX-License-Identifier: GPL-2.0-or-later

use crate::checkpoint::RollbackError;
use crate::config::ClipboardCommand;
use crate::keybindings::{BindContext, KeyMap};
use crate::mcp::gate::{McpPermissionPolicy, format_argv_inline};
use crate::rc::commands::CommandId;
use crate::sessions::{SessionLogger, SessionStore, combine_prompt_prefixes, compose_wire_prompt};
use crate::tui::app::{
    AppState, ChatItem, KillBuffer, PermissionsCommand, TextBuffer, TextEditOptions,
};
use crate::tui::clipboard;
use crate::tui::index::IndexMode;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{
    build_prompt_blocks_for_submit, rebuild_acp_session_for_context,
};
use crate::tui::runner::events::flush_unlogged_items;
use crate::tui::runner::runtime::{RuntimeManager, RuntimeState};
use crate::tui::runner::terminal::TerminalExternalAction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::{Arc, RwLock};

pub(crate) async fn perform_rollback_checkpoint(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    force: bool,
) {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before rolling back checkpoints.".to_string(),
        ));
        return;
    }
    match runtime_mgr.rollback_latest_checkpoint(force).await {
        Ok(report) => {
            runtime_mgr.sync_cockpit_status(app).await;
            app.items.push(ChatItem::SystemNotice(format!(
                "Rolled back checkpoint #{}: {} restored, {} removed.",
                report.checkpoint_id,
                report.restored_files.len(),
                report.removed_files.len()
            )));
        }
        Err(RollbackError::Empty) => {
            app.items.push(ChatItem::SystemNotice(
                "No agent checkpoints available to roll back.".to_string(),
            ));
        }
        Err(RollbackError::ExternalEditsDetected(paths)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "External edits detected after last agent turn ({}). Run `/rollback force` to overwrite.",
                paths.join(", ")
            )));
        }
        Err(RollbackError::Other(e)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Checkpoint rollback failed: {e}"
            )));
        }
    }
}

pub(crate) fn guard_external_action(
    app: &mut AppState,
    action: TerminalExternalAction,
) -> Option<TerminalExternalAction> {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return None;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before running external tool.".to_string(),
        ));
        return None;
    }
    Some(action)
}

pub(crate) fn snapshot_permission_rules(
    fallback_configured: &[Vec<String>],
    policy_opt: Option<&Arc<RwLock<McpPermissionPolicy>>>,
) -> Vec<crate::tui::app::PermissionRuleEntry> {
    let configured: Vec<Vec<String>> = policy_opt
        .and_then(|p| p.read().ok().map(|g| g.configured_prefixes().to_vec()))
        .unwrap_or_else(|| fallback_configured.to_vec());
    let mut entries = Vec::with_capacity(configured.len());
    for prefix in &configured {
        entries.push(crate::tui::app::PermissionRuleEntry::Configured {
            label: format!(
                "{} *",
                crate::sanitize::sanitize_single_line(&format_argv_inline(prefix))
            ),
        });
    }
    if let Some(policy) = policy_opt
        && let Ok(guard) = policy.read()
    {
        for (idx, rule) in guard.session_rules().iter().enumerate() {
            entries.push(crate::tui::app::PermissionRuleEntry::Session {
                one_based_index: idx + 1,
                label: crate::sanitize::sanitize_single_line(&rule.describe()),
            });
        }
    }
    entries
}

pub(crate) fn apply_permissions_command(
    app: &mut AppState,
    fallback_configured: &[Vec<String>],
    policy_opt: Option<&Arc<RwLock<McpPermissionPolicy>>>,
    cmd: PermissionsCommand,
) {
    match cmd {
        PermissionsCommand::List => {
            let configured: Vec<Vec<String>> = policy_opt
                .and_then(|p| p.read().ok().map(|g| g.configured_prefixes().to_vec()))
                .unwrap_or_else(|| fallback_configured.to_vec());
            let session_lines: Vec<String> = policy_opt
                .and_then(|p| {
                    p.read().ok().map(|g| {
                        g.session_rules()
                            .iter()
                            .enumerate()
                            .map(|(idx, r)| format!("  [{}] {}", idx + 1, r.describe()))
                            .collect()
                    })
                })
                .unwrap_or_default();

            if configured.is_empty() && session_lines.is_empty() {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP permission rules (all mutating tools and sandbox commands require approval)."
                        .to_string(),
                ));
                return;
            }
            let mut lines = Vec::new();
            if !configured.is_empty() {
                lines.push("Configured sandbox_allow_commands:".to_string());
                for prefix in &configured {
                    lines.push(format!("  [cfg] {} *", format_argv_inline(prefix)));
                }
            }
            if !session_lines.is_empty() {
                lines.push(
                    "Session MCP rules (/permissions remove <N> or /permissions reset):"
                        .to_string(),
                );
                lines.extend(session_lines);
            }
            app.items.push(ChatItem::SystemNotice(lines.join("\n")));
        }
        PermissionsCommand::Reset => {
            let Some(policy) = policy_opt else {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP server in this session.".to_string(),
                ));
                return;
            };
            let removed = policy
                .write()
                .map(|mut g| g.clear_session_rules())
                .unwrap_or(0);
            let note = if removed == 0 {
                "No session MCP permission rules to clear.".to_string()
            } else {
                format!("Cleared {removed} session MCP permission rule(s).")
            };
            let extra = if policy
                .read()
                .ok()
                .is_some_and(|g| !g.configured_prefixes().is_empty())
            {
                " (Configured sandbox_allow_commands remain active.)"
            } else {
                ""
            };
            app.items
                .push(ChatItem::SystemNotice(format!("{note}{extra}")));
        }
        PermissionsCommand::Remove(n) => {
            let Some(policy) = policy_opt else {
                app.items.push(ChatItem::SystemNotice(
                    "No active MCP server in this session.".to_string(),
                ));
                return;
            };
            let removed = policy
                .write()
                .ok()
                .and_then(|mut g| g.remove_session_rule(n));
            match removed {
                Some(rule) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Removed session MCP rule [{n}]: {}",
                        rule.describe()
                    )));
                }
                None => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "No session MCP rule #{n}. Run `/permissions` to list active rules."
                    )));
                }
            }
        }
    }
}

pub(crate) fn format_inline_sandbox_notice(
    argv: &[String],
    sandbox_name: &str,
    out: &crate::sandbox::ExecOutput,
) -> String {
    let status = if out.timed_out {
        "timed out".to_string()
    } else if let Some(code) = out.exit_code {
        format!("exit {code}")
    } else {
        "terminated".to_string()
    };
    let mut lines = vec![format!(
        "$ {} [sandbox:{sandbox_name}] ({status})",
        crate::sanitize::sanitize_single_line(&format_argv_inline(argv))
    )];
    let stdout = crate::sanitize::sanitize_terminal_text(&out.stdout);
    if !stdout.is_empty() {
        lines.push(stdout.trim_end_matches('\n').to_string());
    }
    let stderr = crate::sanitize::sanitize_terminal_text(&out.stderr);
    if !stderr.is_empty() {
        lines.push(format!("[stderr]\n{}", stderr.trim_end_matches('\n')));
    }
    if out.truncated {
        lines.push("(output truncated)".to_string());
    }
    lines.join("\n")
}

async fn handle_inline_sandbox_command(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    raw_cmd: &str,
) {
    let trimmed = raw_cmd.trim();
    if trimmed.is_empty() {
        app.items.push(ChatItem::SystemNotice(
            "Usage: !<command> [args...] (runs directly in the active sandbox)".to_string(),
        ));
        return;
    }
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before running !<cmd>.".to_string(),
        ));
        return;
    }
    if runtime_mgr.has_running_inline_cmd() {
        app.items.push(ChatItem::SystemNotice(
            "An inline !<cmd> is already running; press Ctrl+c to cancel.".to_string(),
        ));
        return;
    }
    let argv = match crate::config::split_shell_words(trimmed) {
        Ok(words) if !words.is_empty() => words,
        Ok(_) => {
            app.items.push(ChatItem::SystemNotice(
                "Usage: !<command> [args...] (runs directly in the active sandbox)".to_string(),
            ));
            return;
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Invalid !<cmd> syntax: {}",
                crate::sanitize::sanitize_single_line(&e.to_string())
            )));
            return;
        }
    };
    let active = match &runtime_mgr.state {
        RuntimeState::Ready(rt) => rt
            .sandbox
            .read()
            .await
            .as_ref()
            .map(|s| (s.name.clone(), Arc::clone(&s.session))),
        _ => None,
    };
    let Some((sandbox_name, session)) = active else {
        app.items.push(ChatItem::SystemNotice(
            "No active sandbox configured for !<cmd>. Select a sandbox with Ctrl+o s or :sandbox-popup."
                .to_string(),
        ));
        return;
    };
    app.items.push(ChatItem::SystemNotice(format!(
        "Running !{} in sandbox '{sandbox_name}'...",
        crate::sanitize::sanitize_single_line(&format_argv_inline(&argv))
    )));
    flush_unlogged_items(app, logger);

    let pipe_tx = runtime_mgr.pipe_tx.clone();
    let session_id = app.devacp_session_id.clone();
    let handle = tokio::spawn(async move {
        let req = crate::sandbox::ExecRequest {
            argv: &argv,
            rel_cwd: None,
            run_as: crate::sandbox::SandboxExecUser::User,
            timeout: std::time::Duration::from_secs(30),
            max_output_bytes: 32 * 1024,
        };
        let summary = match session.lock().await.exec(req).await {
            Ok(out) => format_inline_sandbox_notice(&argv, &sandbox_name, &out),
            Err(e) => format!(
                "$ {} [sandbox:{sandbox_name}] failed: {}",
                crate::sanitize::sanitize_single_line(&format_argv_inline(&argv)),
                crate::sanitize::sanitize_single_line(&e.to_string())
            ),
        };
        let _ = pipe_tx
            .send(crate::tui::runner::runtime::PipeDoneMsg {
                session_id,
                summary,
            })
            .await;
    });
    runtime_mgr.set_inline_cmd_task(handle);
}

/// Submit the current chat input buffer directly to the active ACP agent.
pub(crate) async fn submit_chat_input(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    let raw = app.take_input();
    if raw.trim().is_empty() {
        return None;
    }
    if let Some(cmd_rest) = raw.trim_start().strip_prefix('!') {
        handle_inline_sandbox_command(app, runtime_mgr, logger, cmd_rest).await;
        let _ = app.restore_stashed_prompt_if_empty();
        return None;
    }
    forward_prompt_to_agent(app, runtime_mgr, logger, env, raw).await;
    let _ = app.restore_stashed_prompt_if_empty();
    None
}

fn restore_input_if_empty(app: &mut AppState, prompt: String) {
    if app.input.is_empty() {
        app.input = prompt;
        app.prune_unused_pasted_chunks();
        app.cursor_chars = app.input.chars().count();
        app.input_viewport.follow_cursor = true;
    }
}

/// Forward a user prompt directly to the active ACP agent session.
pub(crate) async fn forward_prompt_to_agent(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
    prompt_text: String,
) {
    let store = env.store;
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if matches!(runtime_mgr.state, RuntimeState::Connecting { .. }) {
        restore_input_if_empty(app, prompt_text);
        app.items.push(ChatItem::SystemNotice(
            "ACP agent is connecting; please wait.".to_string(),
        ));
        return;
    }
    if runtime_mgr.ready_client().is_none() {
        if runtime_mgr.active_preset().is_some() {
            crate::tui::runner::events::reconnect_active_agent(
                app,
                runtime_mgr,
                logger,
                env,
                Some(prompt_text),
            )
            .await;
            return;
        }
        restore_input_if_empty(app, prompt_text);
        app.items.push(ChatItem::SystemNotice(format!(
            "ACP agent is not ready (status: {}).",
            app.agent_status
        )));
        return;
    }
    if app.session_id.is_empty() {
        restore_input_if_empty(app, prompt_text);
        app.items.push(ChatItem::SystemNotice(
            "ACP session is still initializing; please wait.".to_string(),
        ));
        return;
    }
    if app.is_generating {
        let cancel_label = app
            .keymap
            .primary_key_for(BindContext::Chat, CommandId::Cancel)
            .unwrap_or_else(|| "/quit".to_string());
        if !app.enqueue_prompt(prompt_text.clone()) {
            restore_input_if_empty(app, prompt_text);
            app.items.push(ChatItem::SystemNotice(format!(
                "Prompt queue is full (max {}); press {cancel_label} to cancel or Up to edit queued prompt.",
                crate::tui::app::MAX_QUEUED_PROMPTS
            )));
        }
        return;
    }
    if app.needs_acp_rebuild
        && let Err(e) = rebuild_acp_session_for_context(app, runtime_mgr, store, env.sess_cfg).await
    {
        app.input = prompt_text;
        app.prune_unused_pasted_chunks();
        app.cursor_chars = app.input.chars().count();
        app.items.push(ChatItem::SystemNotice(format!(
            "Failed to rebuild agent context: {e}"
        )));
        return;
    }
    let RuntimeState::Ready(rt) = &runtime_mgr.state else {
        app.items.push(ChatItem::SystemNotice(format!(
            "ACP agent is not ready (status: {}).",
            app.agent_status
        )));
        return;
    };
    let client = Arc::clone(&rt.client);
    let prompt_caps = rt.init.agent_capabilities.prompt.clone();

    let sandbox_driver = runtime_mgr.sandbox_cfg.as_ref().map(|(_, c)| c.driver);
    let expanded_skill_prompt = match runtime_mgr
        .skills
        .expand_slash_prompt(&prompt_text, sandbox_driver)
    {
        Some(Ok(expanded)) => Some(expanded),
        Some(Err(err)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Failed to load skill: {}",
                crate::sanitize::sanitize_single_line(&err.to_string())
            )));
            return;
        }
        None => None,
    };

    let was_persisted = logger.as_ref().is_some_and(|l| l.is_persisted());
    app.items.push(ChatItem::user_with_ts(
        prompt_text.clone(),
        crate::sessions::unix_now(),
    ));
    flush_unlogged_items(app, logger);
    if !was_persisted && logger.as_ref().is_some_and(|l| l.is_persisted()) {
        let _ = app.index.refresh(store);
    }
    let prefix = combine_prompt_prefixes(
        app.pending_workspace_hint.take(),
        app.pending_sandbox_notice.take(),
    );
    let wire_prompt = compose_wire_prompt(
        prefix,
        app.pending_replay_context.take(),
        expanded_skill_prompt.unwrap_or_else(|| prompt_text.clone()),
    );
    let (prompt_blocks, dropped) =
        build_prompt_blocks_for_submit(app, &prompt_text, wire_prompt, &prompt_caps);
    for reason in dropped {
        app.items.push(ChatItem::SystemNotice(reason));
    }
    app.reset_stream_sanitizers();
    app.start_turn();
    client.prompt_async(app.session_id.clone(), prompt_blocks);
}

/// Handle keys consumed by active slash/file autocomplete popups in chat input.
pub(crate) fn handle_chat_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    if app.slash_popup.is_some() && handle_slash_popup_key(app, key) {
        return true;
    }
    if app.file_popup.is_some() && handle_file_popup_key(app, key) {
        return true;
    }
    false
}

/// Handle plain text editing keys for the chat input box (unbound keys only).
pub(crate) fn handle_chat_text_input(app: &mut AppState, key: KeyEvent) {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    if !plain {
        return;
    }
    match key.code {
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete_char(),
        KeyCode::Left => app.move_left(),
        KeyCode::Right => app.move_right(),
        KeyCode::Home => app.move_line_start(),
        KeyCode::End => app.move_line_end(),
        KeyCode::Char(c) => app.insert_char(c),
        _ => {}
    }
}

/// Handle a key press while the slash-command popup is visible.
fn handle_slash_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Up if plain => {
            app.slash_popup_prev();
            true
        }
        KeyCode::Down if plain => {
            app.slash_popup_next();
            true
        }
        KeyCode::Tab if plain => {
            app.slash_popup_substitute();
            true
        }
        KeyCode::Enter if plain => {
            let exact = app
                .slash_popup_selected()
                .is_some_and(|cmd| cmd.name == app.input);
            if !exact {
                app.slash_popup_substitute();
            } else {
                app.slash_popup = None;
            }
            false
        }
        KeyCode::Esc => {
            app.slash_popup = None;
            true
        }
        _ => false,
    }
}

/// Handle a key press while the `@path` file autocomplete popup is visible.
fn handle_file_popup_key(app: &mut AppState, key: KeyEvent) -> bool {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Up if plain => {
            app.file_popup_prev();
            true
        }
        KeyCode::Down if plain => {
            app.file_popup_next();
            true
        }
        KeyCode::Tab | KeyCode::Enter if plain => {
            app.file_popup_substitute();
            true
        }
        KeyCode::Esc => {
            app.file_popup = None;
            true
        }
        _ => false,
    }
}

/// Apply cursor navigation and plain text edits to a `TextBuffer` (unmodified keys only).
/// Returns `(handled, changed)`.
fn handle_text_buffer_plain_key(
    buf: &mut TextBuffer,
    key: KeyEvent,
    max_bytes: Option<usize>,
) -> (bool, bool) {
    let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT);
    if !plain {
        return (false, false);
    }
    match key.code {
        KeyCode::Left => {
            buf.move_left();
            (true, false)
        }
        KeyCode::Right => {
            buf.move_right();
            (true, false)
        }
        KeyCode::Home => {
            buf.move_line_home();
            (true, false)
        }
        KeyCode::End => {
            buf.move_line_end();
            (true, false)
        }
        KeyCode::Backspace => {
            let changed = buf.cursor_chars > 0;
            buf.backspace();
            (true, changed)
        }
        KeyCode::Delete => {
            let changed = buf.cursor_chars < buf.text.chars().count();
            buf.delete_char();
            (true, changed)
        }
        KeyCode::Char(c) => {
            if max_bytes.is_some_and(|max| buf.text.len() + c.len_utf8() > max) {
                return (true, false);
            }
            buf.insert_char(c);
            (true, true)
        }
        _ => (false, false),
    }
}

/// Apply cursor navigation / single-line text edits to a `TextBuffer`.
/// Returns `true` when the text content itself changed.
#[cfg(test)]
pub(crate) fn handle_text_buffer_edit_key(buf: &mut TextBuffer, key: KeyEvent) -> bool {
    handle_text_buffer_plain_key(buf, key, None).1
}

/// Apply `Chat` keymap text-editing bindings or plain text edits to a `TextBuffer`.
/// Returns `true` when the text content itself changed.
pub(crate) fn handle_text_buffer_key_with_keymap(
    buf: &mut TextBuffer,
    key: KeyEvent,
    keymap: &KeyMap,
    kill_buf: &mut KillBuffer,
    opts: TextEditOptions,
) -> bool {
    if let Some(seq) = keymap.resolve_solo(BindContext::Chat, key)
        && !seq.0.is_empty()
        && seq.0.iter().all(|c| c.id.is_text_edit())
    {
        let mut changed = false;
        for call in &seq.0 {
            if buf.apply_edit(kill_buf, call.id, opts).changed {
                changed = true;
            }
        }
        return changed;
    }
    let (handled, changed) = handle_text_buffer_plain_key(buf, key, opts.max_bytes);
    if handled {
        kill_buf.break_chain();
    }
    changed
}

/// Switch back to the Sessions Index view.
pub(crate) fn switch_to_index(
    app: &mut AppState,
    store: &SessionStore,
    logger: &mut Option<SessionLogger>,
    mode: IndexMode,
) {
    crate::tui::runner::events::flush_unlogged_items(app, logger);
    let _ = app.index.refresh(store);
    app.close_minibuffer();
    app.slash_popup = None;
    app.file_popup = None;
    app.index.mode = mode;
    app.view = crate::tui::index::AppView::Index;
}

/// Copy text to the clipboard and report the outcome in the transcript.
pub(crate) async fn copy_text_and_notify(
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

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_keys_chat.rs"]
mod tests;
