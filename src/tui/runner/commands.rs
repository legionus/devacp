// SPDX-License-Identifier: GPL-2.0-or-later

//! Unified executor for compiled internal `%`-command sequences in the TUI.

use crate::config::MessageFormat;
use crate::rc::commands::{CommandCall, CommandId, CommandSeq, quote_rc_arg};
use crate::sanitize::sanitize_single_line;
use crate::sessions::{SessionLogger, parse_tag_list};
use crate::tui::app::{
    ActiveModal, AppState, ChatFocus, ChatItem, MemoryEditorState, parse_permissions_command,
};
use crate::tui::index::{AppView, IndexMode};
use crate::tui::markdown::extract_last_code_block;
use crate::tui::runner::PendingChatAction;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::actions::{
    MAX_PENDING_ATTACHMENTS, build_attachment_from_path_async, fork_session_and_attach,
    open_existing_session, start_new_chat_session,
};
use crate::tui::runner::events::{
    flush_unlogged_items, load_older_window, resolve_target_repo_for_new,
};
use crate::tui::runner::keys_chat::{
    apply_permissions_command, copy_text_and_notify, forward_prompt_to_agent,
    guard_external_action, perform_rollback_checkpoint, submit_chat_input, switch_to_index,
};
use crate::tui::runner::runtime::{RuntimeManager, RuntimeState};
use crate::tui::runner::terminal::TerminalExternalAction;
use crate::util::truncate_chars;

/// Execute a sequence of compiled `%`-commands in order.
/// Stops early if the application quits or an external terminal action is requested.
pub(crate) async fn execute_command_seq(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    seq: &CommandSeq,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    for call in &seq.0 {
        let ext = execute_command_call(app, runtime_mgr, call, logger, env).await;
        if ext.is_some() || app.should_quit {
            return ext;
        }
    }
    None
}

fn is_transcript_command(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::SelectPrev
            | CommandId::SelectNext
            | CommandId::SelectFirst
            | CommandId::SelectLast
            | CommandId::OpenItem
            | CommandId::SearchTranscript
            | CommandId::SearchNext
            | CommandId::SearchPrev
            | CommandId::CopySelected
            | CommandId::CopyCodeSelected
            | CommandId::PipeSelected
            | CommandId::ForkSelected
            | CommandId::ToggleExcludeSelected
            | CommandId::DeleteSelected
    )
}

fn is_index_command(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::IndexUp
            | CommandId::IndexDown
            | CommandId::IndexPageUp
            | CommandId::IndexPageDown
            | CommandId::IndexTop
            | CommandId::IndexBottom
            | CommandId::IndexOpen
            | CommandId::IndexNew
            | CommandId::IndexEdit
            | CommandId::IndexFork
            | CommandId::IndexTag
            | CommandId::IndexLimit
            | CommandId::IndexSort
            | CommandId::MarkDelete
            | CommandId::UnmarkDelete
            | CommandId::Expunge
    )
}

async fn execute_command_call(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    call: &CommandCall,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) -> Option<TerminalExternalAction> {
    if call.id.is_text_edit() {
        if app.view == AppView::Chat && app.chat_focus == ChatFocus::Input {
            let _ = app.apply_input_edit(call.id);
        } else {
            app.push_notice("Available only in Chat input.".to_string());
        }
        return None;
    }
    app.kill_buffer.break_chain();
    if is_transcript_command(call.id)
        && (app.view != AppView::Chat || app.chat_focus != ChatFocus::Transcript)
    {
        app.push_notice("Available only in Transcript selection mode.".to_string());
        return None;
    }
    if is_index_command(call.id) && app.view != AppView::Index {
        app.push_notice("Available only in Sessions / Memories Index.".to_string());
        return None;
    }
    let (store, sess_cfg, mem_cfg) = (env.store, env.sess_cfg, env.mem_cfg);
    match call.id {
        CommandId::MoveLeft
        | CommandId::MoveRight
        | CommandId::MoveWordLeft
        | CommandId::MoveWordRight
        | CommandId::MoveLineStart
        | CommandId::MoveLineEnd
        | CommandId::MoveInputStart
        | CommandId::MoveInputEnd
        | CommandId::Backspace
        | CommandId::DeleteChar
        | CommandId::DeleteWordBackward
        | CommandId::DeleteSubwordBackward
        | CommandId::DeleteWordForward
        | CommandId::KillLineEnd
        | CommandId::KillLineStart
        | CommandId::ClearInput
        | CommandId::TransposeChars
        | CommandId::Yank => {}
        // Global / pickers
        CommandId::Quit => {
            app.should_quit = true;
        }
        CommandId::QuitOrCancel => {
            if app.view == AppView::Chat && app.is_generating {
                crate::tui::runner::cancel_active_turn(
                    app,
                    runtime_mgr,
                    logger,
                    "Generation cancelled.".to_string(),
                );
            } else {
                app.should_quit = true;
            }
        }
        CommandId::Cancel => {
            if app.view == AppView::Chat && app.chat_focus == ChatFocus::Transcript {
                app.exit_transcript_focus();
            } else if app.view == AppView::Chat
                && app.is_generating
                && let Some(client) = runtime_mgr.ready_client()
                && !app.session_id.is_empty()
            {
                let _ = client.cancel(app.session_id.clone());
                app.items
                    .push(ChatItem::SystemNotice("Cancel requested...".to_string()));
            } else if app.view == AppView::Chat
                && !app.is_generating
                && !app.queued_prompts.is_empty()
            {
                let cleared = app.clear_queued_prompts();
                app.items.push(ChatItem::SystemNotice(format!(
                    "Cleared {cleared} queued prompt(s)."
                )));
            }
        }
        CommandId::Help => {
            app.help_scroll.offset = 0;
            app.help_search.reset();
            app.modal = Some(ActiveModal::Help);
        }
        CommandId::CommandLine => {
            app.open_command_minibuffer();
        }
        CommandId::Sessions => {
            toggle_or_switch_index(app, store, logger, IndexMode::Sessions);
        }
        CommandId::Memories => {
            toggle_or_switch_index(app, store, logger, IndexMode::Memories);
        }
        CommandId::ToggleIndexMode => {
            if app.view == AppView::Index {
                app.index.toggle_mode();
            }
        }
        CommandId::ReturnToChat => {
            return_to_chat_if_available(app);
        }
        CommandId::AgentPopup => app.open_agent_picker(),
        CommandId::ModelPopup => app.open_model_picker(),
        CommandId::ModePopup => app.open_mode_picker(),
        CommandId::CycleMode => {
            if app.read_only {
                app.items.push(ChatItem::SystemNotice(
                    "Session is read-only (repository directory missing on disk).".to_string(),
                ));
            } else if app.available_modes.is_empty() {
                app.items.push(ChatItem::SystemNotice(
                    "No ACP modes advertised by this agent.".to_string(),
                ));
            } else if app.available_modes.len() == 1 {
                app.items.push(ChatItem::SystemNotice(
                    "Only one ACP mode is available.".to_string(),
                ));
            } else if let Some((mode_id, mode_name)) = app.next_mode_candidate() {
                if let Some(client) = runtime_mgr.ready_client()
                    && !app.session_id.is_empty()
                {
                    crate::tui::runner::actions::switch_mode(
                        app, &client, mode_id, &mode_name, logger,
                    )
                    .await;
                } else {
                    app.items.push(ChatItem::SystemNotice(
                        "ACP agent is not ready; cannot switch mode.".to_string(),
                    ));
                }
            }
        }
        CommandId::StashPrompt => {
            if app.view == AppView::Chat && app.chat_focus == ChatFocus::Input {
                let _ = app.stash_or_restore_prompt();
            } else {
                app.push_notice("Available only in Chat input.".to_string());
            }
        }
        CommandId::SandboxPopup => app.open_sandbox_picker(),
        CommandId::RefsPopup => app.open_refs_picker(),
        CommandId::ConfigPopup => app.open_config_picker(),
        CommandId::FolderPopup => app.open_folder_picker(),
        CommandId::Login => open_auth_dialog(app, runtime_mgr),
        CommandId::Logout => handle_logout(app, runtime_mgr).await,
        CommandId::Reconnect => {
            crate::tui::runner::events::handle_reconnect_command(
                &call.args,
                app,
                runtime_mgr,
                logger,
                env,
            )
            .await;
        }
        CommandId::Set
        | CommandId::Unset
        | CommandId::Reset
        | CommandId::Toggle
        | CommandId::Bind
        | CommandId::Unbind
        | CommandId::Command
        | CommandId::Uncommand
        | CommandId::Color
        | CommandId::Source => {
            execute_runtime_rc_command(app, runtime_mgr, call);
        }

        // Chat / session
        CommandId::Submit => {
            return submit_chat_input(app, runtime_mgr, logger, env).await;
        }
        CommandId::Newline => {
            app.insert_char('\n');
        }
        CommandId::ExternalEditor => {
            return guard_external_action(app, TerminalExternalAction::EditChatInput);
        }
        CommandId::FocusTranscript => {
            if !app.enter_transcript_focus() {
                app.items.push(ChatItem::SystemNotice(
                    "No messages in transcript to select.".to_string(),
                ));
            }
        }
        CommandId::ScrollUp => {
            let step = parse_step_arg(&call.args, 10);
            app.scroll_up(step);
            if app.scroll_offset == 0 && app.chat_focus == ChatFocus::Input {
                load_older_window(app, store);
            }
        }
        CommandId::ScrollDown => {
            let step = parse_step_arg(&call.args, 10);
            app.scroll_down(step);
        }
        CommandId::HistoryPrev => {
            if app.input.is_empty() && app.pop_queued_prompt_back_into_input() {
                // Pulled the latest queued prompt back into the editor.
            } else if !app.move_input_up() {
                app.history_up();
            }
        }
        CommandId::HistoryNext => {
            if !app.move_input_down() {
                app.history_down();
            }
        }
        CommandId::HistorySearch => {
            if app.view == AppView::Chat && app.chat_focus == ChatFocus::Input {
                let repo_prompts = store
                    .recent_repo_prompts(&app.repo.root, 200)
                    .unwrap_or_default();
                app.open_history_search(repo_prompts);
            } else {
                app.push_notice("Available only in Chat input.".to_string());
            }
        }
        CommandId::Clear => {
            flush_unlogged_items(app, logger);
            app.items.clear();
            app.transcript_cache.invalidate_all();
            app.exit_transcript_focus();
            app.selected_message_key = None;
            app.selection_pinned = true;
            app.scroll_offset = 0;
            app.auto_scroll = true;
            app.window_start_seq = None;
            app.pending_attachments.clear();
            app.clear_queued_prompts();
            app.pasted_chunks.clear();
            app.next_paste_id = 1;
            app.stashed_prompt = None;
            app.items
                .push(ChatItem::SystemNotice("Transcript cleared.".to_string()));
            app.flushed_item_count = app.items.len();
        }
        CommandId::Copy => {
            handle_copy_command(app, runtime_mgr, &call.args).await;
        }
        CommandId::Fork => {
            handle_fork_current(app, runtime_mgr, logger, env).await;
        }
        CommandId::Title => {
            handle_title_command(app, runtime_mgr, logger, store, &call.args).await;
        }
        CommandId::Tag => {
            handle_tag_command(app, logger, store, &call.args);
        }
        CommandId::Repo => {
            handle_repo_command(app).await;
        }
        CommandId::Diff => {
            if matches!(call.args.as_slice(), [arg] if arg.eq_ignore_ascii_case("pager")) {
                return guard_external_action(app, TerminalExternalAction::ViewGitDiff);
            }
            if app.read_only {
                app.items.push(ChatItem::SystemNotice(
                    "Session is read-only (repository directory missing on disk).".to_string(),
                ));
            } else {
                let repo = app.repo.clone();
                let res = tokio::task::spawn_blocking(move || {
                    crate::tui::editor::collect_git_diff_files(&repo)
                })
                .await;
                let state = match res {
                    Ok(Ok((files, truncated))) => crate::tui::app::DiffViewerState {
                        files,
                        selected_file: 0,
                        scroll: 0,
                        truncated,
                        error: None,
                    },
                    Ok(Err(e)) => crate::tui::app::DiffViewerState {
                        files: Vec::new(),
                        selected_file: 0,
                        scroll: 0,
                        truncated: false,
                        error: Some(sanitize_single_line(&e.to_string())),
                    },
                    Err(e) => crate::tui::app::DiffViewerState {
                        files: Vec::new(),
                        selected_file: 0,
                        scroll: 0,
                        truncated: false,
                        error: Some(sanitize_single_line(&format!("Diff task failed: {e}"))),
                    },
                };
                app.modal = Some(ActiveModal::DiffViewer(state));
            }
        }
        CommandId::Shell => {
            return handle_shell_command(app, &call.args);
        }
        CommandId::Brief => {
            return guard_external_action(app, TerminalExternalAction::EditTaskBrief);
        }
        CommandId::Rollback => {
            let force = match call.args.as_slice() {
                [] => false,
                [flag] if flag.eq_ignore_ascii_case("force") || flag == "--force" => true,
                _ => {
                    app.items.push(ChatItem::SystemNotice(
                        "Usage: /rollback [force]".to_string(),
                    ));
                    return None;
                }
            };
            perform_rollback_checkpoint(app, runtime_mgr, force).await;
        }
        CommandId::RewindPopup => {
            if app.read_only {
                app.items.push(ChatItem::SystemNotice(
                    "Session is read-only (repository directory missing on disk).".to_string(),
                ));
            } else if app.is_generating {
                app.items.push(ChatItem::SystemNotice(
                    "Wait for generation to finish or cancel before rewinding checkpoints."
                        .to_string(),
                ));
            } else {
                let options = runtime_mgr
                    .inspect_checkpoints()
                    .await
                    .into_iter()
                    .map(|s| crate::tui::app::RewindOption {
                        checkpoint_id: s.id,
                        created_ts: s.created_ts,
                        label: sanitize_single_line(&s.label),
                        modified_files: s
                            .modified_files
                            .into_iter()
                            .map(|p| sanitize_single_line(&p))
                            .collect(),
                        added_files: s
                            .added_files
                            .into_iter()
                            .map(|p| sanitize_single_line(&p))
                            .collect(),
                    })
                    .collect();
                app.modal = Some(ActiveModal::RewindPicker(
                    crate::tui::app::RewindModalState {
                        options,
                        selected: 0,
                        action: crate::tui::app::RewindAction::FilesOnly,
                        force: false,
                        error: None,
                    },
                ));
            }
        }
        CommandId::Permissions => match parse_permissions_command(&call.args) {
            Ok(cmd) => {
                let policy_opt = runtime_mgr.active_mcp_policy();
                apply_permissions_command(
                    app,
                    &runtime_mgr.sandbox_allow_commands,
                    policy_opt.as_ref(),
                    cmd,
                );
            }
            Err(usage) => {
                app.items.push(ChatItem::SystemNotice(usage.to_string()));
            }
        },
        CommandId::PermissionsPopup => {
            let policy_opt = runtime_mgr.active_mcp_policy();
            let rules = crate::tui::runner::keys_chat::snapshot_permission_rules(
                &runtime_mgr.sandbox_allow_commands,
                policy_opt.as_ref(),
            );
            app.modal = Some(ActiveModal::PermissionsPicker {
                rules,
                selected: 0,
                notice: None,
            });
        }
        CommandId::Attach => {
            handle_attach_command(app, runtime_mgr, &call.args).await;
        }
        CommandId::PasteAttachment => {
            handle_paste_attachment_command(app, runtime_mgr).await;
        }
        CommandId::Thoughts => {
            app.show_thoughts = !app.show_thoughts;
            if app.chat_focus == ChatFocus::Transcript {
                app.sync_selection_after_visibility_change();
            } else {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Reasoning/thoughts visibility: {}",
                    if app.show_thoughts { "shown" } else { "hidden" }
                )));
            }
        }
        CommandId::PlanPopup => app.open_plan_viewer(),
        CommandId::ContextPopup => {
            app.modal = Some(ActiveModal::ContextViewer { scroll: 0 });
            crate::tui::runner::actions::trigger_quota_refresh_if_supported(app, runtime_mgr);
        }
        CommandId::PlanToggle => {
            app.plan_banner_mode = app.plan_banner_mode.cycle();
            if app.active_plan_count() == 0 {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Plan banner mode: {} (no active plan)",
                    app.plan_banner_mode.as_str()
                )));
            }
        }
        CommandId::MessageFormat => {
            if call.args.is_empty() {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Message format: {} (usage: `/message_format markdown` or `/message_format raw`)",
                    app.message_format.as_str()
                )));
            } else {
                match MessageFormat::parse(&call.args.join(" ")) {
                    Ok(fmt) => {
                        app.message_format = fmt;
                        app.items.push(ChatItem::SystemNotice(format!(
                            "Message format set to '{}'.",
                            fmt.as_str()
                        )));
                    }
                    Err(e) => {
                        app.items.push(ChatItem::SystemNotice(e.to_string()));
                    }
                }
            }
        }
        CommandId::Send => {
            if call.args.is_empty() {
                app.items.push(ChatItem::SystemNotice(
                    "Usage: %send <prompt text>".to_string(),
                ));
            } else {
                let text = call.args.join(" ");
                forward_prompt_to_agent(app, runtime_mgr, logger, env, text).await;
            }
        }
        CommandId::NewChat => {
            handle_new_chat(app, runtime_mgr, logger, env).await;
        }

        // Transcript selection mode
        CommandId::ExitTranscript => app.exit_transcript_focus(),
        CommandId::SelectPrev => app.select_prev_message(),
        CommandId::SelectNext => app.select_next_message(),
        CommandId::SelectFirst => app.select_first_message(),
        CommandId::SelectLast => app.select_last_message(),
        CommandId::OpenItem => {
            let _ = app.open_selected_item_viewer();
        }
        CommandId::SearchTranscript => app.open_transcript_search(),
        CommandId::SearchNext => jump_search(app, true),
        CommandId::SearchPrev => jump_search(app, false),
        CommandId::CopySelected => {
            if let Some(text) = app
                .selected_message_index()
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
        CommandId::CopyCodeSelected => {
            if let Some(text) = app
                .selected_message_index()
                .and_then(|i| app.items.get(i))
                .and_then(ChatItem::copyable_text)
            {
                match extract_last_code_block(&text) {
                    Some(code) => {
                        copy_text_and_notify(
                            app,
                            code,
                            "selected code block",
                            runtime_mgr.clipboard_command.clone(),
                        )
                        .await;
                    }
                    None => {
                        app.items.push(ChatItem::SystemNotice(
                            "No code block found in the selected message.".to_string(),
                        ));
                    }
                }
            } else {
                app.items.push(ChatItem::SystemNotice(
                    "Nothing selected to copy.".to_string(),
                ));
            }
        }
        CommandId::PipeSelected => {
            let has_text = app
                .selected_message_index()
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
        CommandId::ForkSelected => {
            handle_fork_selected(app, runtime_mgr, logger, env).await;
        }
        CommandId::ToggleExcludeSelected => {
            handle_toggle_exclude_selected(app, logger, store);
        }
        CommandId::DeleteSelected => {
            handle_delete_selected(app, logger, store);
        }

        // Index & Memories
        CommandId::IndexUp => app.index.move_up(),
        CommandId::IndexDown => app.index.move_down(),
        CommandId::IndexPageUp => app.index.page_up(parse_step_arg(&call.args, 15)),
        CommandId::IndexPageDown => app.index.page_down(parse_step_arg(&call.args, 15)),
        CommandId::IndexTop => app.index.jump_top(),
        CommandId::IndexBottom => app.index.jump_bottom(),
        CommandId::IndexOpen => {
            handle_index_open(app, runtime_mgr, logger, env).await;
        }
        CommandId::IndexNew => {
            handle_index_new(app, runtime_mgr, logger, env, mem_cfg).await;
        }
        CommandId::IndexEdit => {
            handle_index_edit(app, store, mem_cfg);
        }
        CommandId::IndexFork => {
            handle_index_fork(app, runtime_mgr, logger, env).await;
        }
        CommandId::IndexTag => {
            let _ = app.open_index_tag();
        }
        CommandId::IndexLimit => {
            app.open_index_limit();
        }
        CommandId::IndexSort => {
            if let Err(e) = app.index.cycle_sort(store) {
                app.index.status_flash = Some(format!("Sort failed: {e}"));
            }
        }
        CommandId::MarkDelete => app.index.toggle_mark_delete(),
        CommandId::UnmarkDelete => app.index.unmark_delete(),
        CommandId::Expunge => {
            handle_expunge(app, runtime_mgr, logger, store, sess_cfg).await;
        }
    }
    None
}

fn return_to_chat_if_available(app: &mut AppState) {
    if app.view == AppView::Index && (!app.session_id.is_empty() || !app.items.is_empty()) {
        app.close_minibuffer();
        app.view = AppView::Chat;
    }
}

fn toggle_or_switch_index(
    app: &mut AppState,
    store: &crate::sessions::SessionStore,
    logger: &mut Option<SessionLogger>,
    mode: IndexMode,
) {
    if app.view == AppView::Index && app.index.mode == mode {
        return_to_chat_if_available(app);
    } else if app.view == AppView::Index {
        app.index.set_mode(mode);
    } else {
        switch_to_index(app, store, logger, mode);
    }
}

fn parse_step_arg(args: &[String], default: usize) -> usize {
    args.first()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

fn jump_search(app: &mut AppState, forward: bool) {
    if !app.transcript_search_query.is_empty() && !app.jump_transcript_search(forward) {
        app.items.push(ChatItem::SystemNotice(format!(
            "No matches for '{}'.",
            app.transcript_search_query
        )));
    }
}

async fn handle_logout(app: &mut AppState, runtime_mgr: &RuntimeManager) {
    let RuntimeState::Ready(rt) = &runtime_mgr.state else {
        app.push_notice("No active ACP agent connected.".to_string());
        return;
    };
    if rt.client.version() != crate::acp::AcpVersion::V2 {
        app.push_notice("ACP logout requires an ACP v2 agent.".to_string());
        return;
    }
    if rt.init.auth_methods.is_empty() {
        app.push_notice("Active agent does not advertise authentication methods.".to_string());
        return;
    }
    match rt.client.logout().await {
        Ok(()) => app.push_notice("Logged out from ACP agent.".to_string()),
        Err(err) => app.push_notice(format!(
            "ACP logout failed: {}",
            sanitize_single_line(&format!("{err:#}"))
        )),
    }
}

fn open_auth_dialog(app: &mut AppState, runtime_mgr: &mut RuntimeManager) {
    runtime_mgr.cancel_active_auth_attempt();
    let has_terminal_login = runtime_mgr.has_terminal_login();
    if let RuntimeState::Ready(rt) = &runtime_mgr.state {
        if !rt.init.auth_methods.is_empty() || has_terminal_login {
            let methods = rt.init.auth_methods.clone();
            if app.session_id.is_empty() && runtime_mgr.pending_action.is_none() {
                runtime_mgr.pending_action = Some(PendingChatAction::NewSession {
                    parent_session_id: None,
                    replay_context: None,
                    title: String::new(),
                });
            }
            app.open_auth_dialog(&methods, has_terminal_login, None);
        } else {
            app.open_empty_auth_dialog(
                "Active ACP agent does not advertise any authentication methods.",
            );
        }
    } else {
        app.open_empty_auth_dialog("ACP agent is not connected.");
    }
}

async fn handle_copy_command(app: &mut AppState, runtime_mgr: &RuntimeManager, args: &[String]) {
    let code_only = match args {
        [] => false,
        [arg] if arg.eq_ignore_ascii_case("code") => true,
        _ => {
            app.items.push(ChatItem::SystemNotice(
                "Usage: /copy or /copy code".to_string(),
            ));
            return;
        }
    };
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
                    "No code block found in the last assistant message.".to_string(),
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

async fn handle_fork_current(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    flush_unlogged_items(app, logger);
    if !logger.as_ref().is_some_and(|l| l.is_persisted()) {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork: send at least one message first.".to_string(),
        ));
        return;
    }
    let Some(cur_id) = app.devacp_session_id.clone() else {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork: no active saved session.".to_string(),
        ));
        return;
    };
    if let Err(msg) = fork_session_and_attach(&cur_id, None, app, runtime_mgr, logger, env).await {
        app.items.push(ChatItem::SystemNotice(msg));
    }
}

async fn handle_title_command(
    app: &mut AppState,
    runtime_mgr: &RuntimeManager,
    logger: &mut Option<SessionLogger>,
    store: &crate::sessions::SessionStore,
    args: &[String],
) {
    if args.is_empty() {
        let msg = match &app.session_title {
            Some(t) if !t.is_empty() => format!("Session title: {t}"),
            _ => "Usage: /title <new session title>".to_string(),
        };
        app.items.push(ChatItem::SystemNotice(msg));
        return;
    }
    let title = args.join(" ");
    let clean = truncate_chars(&sanitize_single_line(&title), 200);
    app.session_title = Some(clean.clone());
    if let Some(log) = logger.as_mut() {
        let _ = log.update_title(&clean);
        if log.is_persisted() {
            let _ = app.index.refresh(store);
        }
    }
    if !app.session_id.is_empty()
        && let RuntimeState::Ready(rt) = &runtime_mgr.state
        && rt.init.supports_session_title()
    {
        match rt
            .client
            .session_set_title(app.session_id.clone(), clean.clone())
            .await
        {
            Ok(()) => {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Session title updated to '{clean}'."
                )));
            }
            Err(e) => {
                tracing::warn!(
                    "ACP session/set_title failed for '{}': {}",
                    app.session_id,
                    e
                );
                app.items.push(ChatItem::SystemNotice(format!(
                    "Session title updated locally to '{clean}' (agent sync failed: {}).",
                    sanitize_single_line(&e.to_string())
                )));
            }
        }
    } else {
        app.items.push(ChatItem::SystemNotice(format!(
            "Session title updated to '{clean}'."
        )));
    }
    app.flushed_item_count = app.items.len();
}

fn handle_tag_command(
    app: &mut AppState,
    logger: &mut Option<SessionLogger>,
    store: &crate::sessions::SessionStore,
    args: &[String],
) {
    let Some(log) = logger.as_mut() else {
        app.items.push(ChatItem::SystemNotice(
            "Cannot manage tags: session logging is disabled.".to_string(),
        ));
        return;
    };
    let joined = args.join(" ");
    let trimmed = joined.trim();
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
                app.items
                    .push(ChatItem::SystemNotice(format!("Failed to read tags: {e}")));
            }
        }
        app.flushed_item_count = app.items.len();
        return;
    }

    let res = if trimmed
        .split_whitespace()
        .any(|t| t.starts_with('+') || t.starts_with('-'))
    {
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
        parse_tag_list(trimmed).and_then(|tags| log.modify_tags(&tags, &[]))
    };
    match res {
        Ok(updated) => {
            if log.is_persisted() {
                let _ = app.index.refresh(store);
            }
            app.items
                .push(ChatItem::SystemNotice(if updated.is_empty() {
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

async fn handle_repo_command(app: &mut AppState) {
    let mut repo_clone = app.repo.clone();
    let (updated_repo, dirty_count) = tokio::task::spawn_blocking(move || {
        repo_clone.refresh_git_meta();
        let count = if repo_clone.is_git {
            repo_clone
                .run_git(&["status", "--short"])
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.is_empty())
                .count()
        } else {
            0
        };
        (repo_clone, count)
    })
    .await
    .unwrap_or_else(|_| (app.repo.clone(), 0));
    app.repo.is_git = updated_repo.is_git;
    app.repo.branch = updated_repo.branch;
    app.repo.head_short = updated_repo.head_short;
    let info = if app.repo.is_git {
        format!(
            "Repo: {} | branch: {} | HEAD: {} | dirty files: {}",
            app.repo.root.display(),
            app.repo.branch.as_deref().unwrap_or("?"),
            app.repo.head_short.as_deref().unwrap_or("?"),
            dirty_count
        )
    } else {
        format!("Directory: {} (not a git repo)", app.repo.root.display())
    };
    app.items.push(ChatItem::SystemNotice(info));
}

fn handle_shell_command(app: &mut AppState, args: &[String]) -> Option<TerminalExternalAction> {
    let run_as = match args {
        [] => crate::sandbox::SandboxExecUser::User,
        [flag] if flag == "--root" || flag.eq_ignore_ascii_case("root") => {
            crate::sandbox::SandboxExecUser::Root
        }
        _ => {
            app.items
                .push(ChatItem::SystemNotice("Usage: /shell [--root]".to_string()));
            return None;
        }
    };
    match app.sandbox_name.as_deref() {
        None => {
            app.items.push(ChatItem::SystemNotice(
                "No sandbox is configured for this session (select one via :sandbox-popup)."
                    .to_string(),
            ));
            None
        }
        Some(name) => match crate::sandbox::inspect::load_live_runtime_info(name) {
            Ok(Some(info)) => guard_external_action(
                app,
                TerminalExternalAction::OpenSandboxShell(info.endpoint, run_as),
            ),
            Ok(None) => {
                let dir_hint = crate::sandbox::inspect::sandbox_state_dir(name)
                    .ok()
                    .filter(|d| d.is_dir())
                    .map(|d| format!(" Logs: {}", d.display()))
                    .unwrap_or_default();
                app.items.push(ChatItem::SystemNotice(format!(
                    "Sandbox '{name}' has no live VM/container runtime right now.{dir_hint}"
                )));
                None
            }
            Err(e) => {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Cannot inspect sandbox '{name}': {e}"
                )));
                None
            }
        },
    }
}

async fn handle_attach_command(app: &mut AppState, runtime_mgr: &RuntimeManager, args: &[String]) {
    if args.is_empty() {
        if app.pending_attachments.is_empty() {
            app.items.push(ChatItem::SystemNotice(
                "No staged attachments. Usage: /attach <path> or /attach clear".to_string(),
            ));
        } else {
            let list = app
                .pending_attachments
                .iter()
                .enumerate()
                .map(|(i, a)| format!("  [{}] {}", i + 1, a.label))
                .collect::<Vec<_>>()
                .join("\n");
            app.items.push(ChatItem::SystemNotice(format!(
                "Staged attachments for next prompt:\n{list}"
            )));
        }
        return;
    }
    let path = args.join(" ");
    if path.eq_ignore_ascii_case("clear") {
        let count = app.pending_attachments.len();
        app.pending_attachments.clear();
        app.items.push(ChatItem::SystemNotice(format!(
            "Cleared {count} staged attachment(s)."
        )));
        return;
    }
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.pending_attachments.len() >= MAX_PENDING_ATTACHMENTS {
        app.items.push(ChatItem::SystemNotice(format!(
            "Attachment limit reached (max {MAX_PENDING_ATTACHMENTS}); send prompt or `/attach clear`."
        )));
        return;
    }
    let RuntimeState::Ready(rt) = &runtime_mgr.state else {
        app.items.push(ChatItem::SystemNotice(
            "ACP agent is not connected yet; cannot inspect prompt capabilities for /attach."
                .to_string(),
        ));
        return;
    };
    match build_attachment_from_path_async(
        app.repo.clone(),
        path.clone(),
        rt.init.agent_capabilities.prompt.clone(),
    )
    .await
    {
        Ok(att) => {
            let label = att.label.clone();
            app.pending_attachments.push(att);
            app.items.push(ChatItem::SystemNotice(format!(
                "Staged attachment: {label} ({} staged)",
                app.pending_attachments.len()
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Cannot attach '{}': {}",
                sanitize_single_line(&path),
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

async fn handle_paste_attachment_command(app: &mut AppState, runtime_mgr: &RuntimeManager) {
    if app.view != AppView::Chat || app.chat_focus != ChatFocus::Input {
        app.push_notice("Available only in Chat input.".to_string());
        return;
    }
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.pending_attachments.len() >= MAX_PENDING_ATTACHMENTS {
        app.items.push(ChatItem::SystemNotice(format!(
            "Attachment limit reached (max {MAX_PENDING_ATTACHMENTS}); send prompt or `/attach clear`."
        )));
        return;
    }
    let RuntimeState::Ready(rt) = &runtime_mgr.state else {
        app.items.push(ChatItem::SystemNotice(
            "ACP agent is not connected yet; cannot inspect prompt capabilities for image paste."
                .to_string(),
        ));
        return;
    };
    if !rt.init.agent_capabilities.prompt.image {
        app.items.push(ChatItem::SystemNotice(
            "Active ACP agent does not advertise promptCapabilities.image.".to_string(),
        ));
        return;
    }
    let res = tokio::task::spawn_blocking(crate::tui::clipboard::try_read_clipboard_image).await;
    match res {
        Ok(Ok(img)) => {
            let ext = crate::tui::clipboard::image_ext_for_mime(img.mime_type);
            let len = img.bytes.len();
            app.pending_attachments
                .push(crate::tui::app::PendingAttachment {
                    label: format!("clipboard.{ext} (image, {len} bytes)"),
                    block: crate::acp::types::PromptBlock::Image {
                        data: crate::tui::clipboard::base64_encode(&img.bytes),
                        mime_type: img.mime_type.to_string(),
                        uri: None,
                        annotations: None,
                    },
                });
            app.items.push(ChatItem::SystemNotice(format!(
                "Attached clipboard image via {} ({len} bytes).",
                img.backend
            )));
        }
        Ok(Err(msg)) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Cannot paste image: {}",
                sanitize_single_line(&msg)
            )));
        }
        Err(e) => {
            app.items.push(ChatItem::SystemNotice(format!(
                "Cannot paste image: {}",
                sanitize_single_line(&e.to_string())
            )));
        }
    }
}

fn handle_toggle_exclude_selected(
    app: &mut AppState,
    logger: &mut Option<SessionLogger>,
    store: &crate::sessions::SessionStore,
) {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before excluding messages.".to_string(),
        ));
        return;
    }
    flush_unlogged_items(app, logger);
    let Some(idx) = app.selected_message_index() else {
        return;
    };
    let Some(item) = app.items.get_mut(idx) else {
        return;
    };
    if matches!(
        item,
        ChatItem::ThoughtBlock { .. } | ChatItem::ToolCallBlock { .. }
    ) {
        app.items.push(ChatItem::SystemNotice(
            "Thinking and tool call blocks are already omitted from agent context; press 'd' to delete."
                .to_string(),
        ));
        return;
    }
    if matches!(item, ChatItem::SystemNotice(_)) {
        app.items.push(ChatItem::SystemNotice(
            "System notices are already omitted from agent context; press 'd' to delete."
                .to_string(),
        ));
        return;
    }
    let new_excluded = !item.is_excluded();
    if let (Some(sid), Some(seq)) = (&app.devacp_session_id, item.event_seq())
        && logger.as_ref().is_some_and(|l| l.is_persisted())
        && let Err(e) = store.set_event_excluded(sid, seq, new_excluded)
    {
        app.items.push(ChatItem::SystemNotice(format!(
            "Failed to update message flag: {e}"
        )));
        return;
    }
    item.set_excluded(new_excluded);
    app.transcript_cache.invalidate_item(idx);
    app.needs_acp_rebuild = true;
}

fn handle_delete_selected(
    app: &mut AppState,
    logger: &mut Option<SessionLogger>,
    store: &crate::sessions::SessionStore,
) {
    if app.read_only {
        app.items.push(ChatItem::SystemNotice(
            "Session is read-only (repository directory missing on disk).".to_string(),
        ));
        return;
    }
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before deleting messages.".to_string(),
        ));
        return;
    }
    flush_unlogged_items(app, logger);
    let Some(idx) = app.selected_message_index() else {
        return;
    };
    let deleted_key = app.selection_key_at(idx);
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
        return;
    }
    if idx < app.items.len() {
        app.items.remove(idx);
        app.transcript_cache.remove_item(idx);
        if idx < app.items.len() {
            app.transcript_cache.invalidate_item(idx);
        }
        if idx < app.flushed_item_count {
            app.flushed_item_count -= 1;
        }
    }
    if affects_context {
        app.needs_acp_rebuild = true;
    }
    let _ = app.index.refresh(store);
    if app.selected_message_key == deleted_key {
        let remaining = app.selectable_message_keys();
        if let Some(&first_key) = remaining.first() {
            app.selected_message_key = Some(first_key);
            app.selection_pinned = true;
        } else {
            app.selected_message_key = None;
            app.exit_transcript_focus();
        }
    }
}

async fn handle_fork_selected(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    if app.is_generating {
        app.items.push(ChatItem::SystemNotice(
            "Wait for generation to finish or cancel before forking.".to_string(),
        ));
        return;
    }
    flush_unlogged_items(app, logger);
    let Some(idx) = app.selected_message_index() else {
        return;
    };
    if matches!(app.items.get(idx), Some(ChatItem::SystemNotice(_))) {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork from a system notice.".to_string(),
        ));
        return;
    }
    let Some(seq) = app.items.get(idx).and_then(ChatItem::event_seq) else {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork: selected message is not persisted yet.".to_string(),
        ));
        return;
    };
    if !logger.as_ref().is_some_and(|l| l.is_persisted()) {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork: session is not persisted yet.".to_string(),
        ));
        return;
    }
    let Some(cur_id) = app.devacp_session_id.clone() else {
        app.items.push(ChatItem::SystemNotice(
            "Cannot fork: no active saved session.".to_string(),
        ));
        return;
    };
    if let Err(msg) =
        fork_session_and_attach(&cur_id, Some(seq), app, runtime_mgr, logger, env).await
    {
        app.items.push(ChatItem::SystemNotice(msg));
    }
}

async fn handle_index_open(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    let store = env.store;
    match app.index.mode {
        IndexMode::Sessions => {
            let Some(summary) = app.index.selected_session().cloned() else {
                return;
            };
            open_existing_session(&summary.id, app, runtime_mgr, logger, env).await;
        }
        IndexMode::Memories => {
            let Some(mem) = app.index.selected_memory().cloned() else {
                return;
            };
            let mem_id = mem.id;
            match store
                .run_blocking(move |s| s.get_memory_by_id(mem_id))
                .await
            {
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
    }
}

async fn handle_index_new(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
    mem_cfg: &crate::config::MemoryConfig,
) {
    let Some(repo_ctx) = resolve_target_repo_for_new(app) else {
        app.index.status_flash = Some("No existing repository directory selected.".to_string());
        return;
    };
    match app.index.mode {
        IndexMode::Sessions => {
            start_new_chat_session(repo_ctx, app, runtime_mgr, logger, env).await;
        }
        IndexMode::Memories => {
            if !mem_cfg.enabled {
                app.index.status_flash = Some("Memory storage is disabled in config.".to_string());
                return;
            }
            app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::new_blank(
                repo_ctx.root.clone(),
                repo_ctx.repo_name(),
            )));
        }
    }
}

/// Start a brand-new empty chat session (used by `:new-chat` / Ctrl+x Ctrl+n).
async fn handle_new_chat(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    let Some(repo_ctx) = resolve_target_repo_for_new(app) else {
        app.push_notice("No repository directory available for a new session.".to_string());
        return;
    };
    start_new_chat_session(repo_ctx, app, runtime_mgr, logger, env).await;
}

fn handle_index_edit(
    app: &mut AppState,
    store: &crate::sessions::SessionStore,
    mem_cfg: &crate::config::MemoryConfig,
) {
    if app.index.mode != IndexMode::Memories {
        return;
    }
    if !mem_cfg.enabled {
        app.index.status_flash = Some("Memory storage is disabled in config.".to_string());
        return;
    }
    let Some(mem) = app.index.selected_memory().cloned() else {
        app.index.status_flash = Some("No memory note selected to edit.".to_string());
        return;
    };
    match store.get_memory_by_id(mem.id) {
        Ok(Some(entry)) => {
            app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::from_entry(
                &entry,
            )));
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

async fn handle_index_fork(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    env: RunnerEnv<'_>,
) {
    let Some(summary) = app.index.selected_session().cloned() else {
        app.index.status_flash = Some("No session selected to fork.".to_string());
        return;
    };
    if let Err(msg) =
        fork_session_and_attach(&summary.id, None, app, runtime_mgr, logger, env).await
    {
        app.index.status_flash = Some(msg);
    }
}

async fn handle_expunge(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    logger: &mut Option<SessionLogger>,
    store: &crate::sessions::SessionStore,
    sess_cfg: &crate::config::SessionsConfig,
) {
    let deleting_active = app.index.mode == crate::tui::index::IndexMode::Sessions
        && app
            .devacp_session_id
            .as_deref()
            .is_some_and(|cur| app.index.marked_delete.contains(cur));
    if deleting_active {
        runtime_mgr
            .close_active_session_and_shutdown(app, logger, sess_cfg.delete_agent_session_on_exit)
            .await;
        app.clear_active_session_state();
        runtime_mgr.set_active_session_id(None);
    }
    if let Err(e) = app.index.expunge_marked(store) {
        app.index.status_flash = Some(format!("Expunge failed: {e}"));
    }
}

fn snapshot_runtime_config(
    app: &AppState,
    runtime_mgr: &RuntimeManager,
) -> crate::config::AppConfig {
    crate::config::AppConfig {
        message_format: app.message_format,
        plan_banner_mode: app.plan_banner_mode,
        edit_preview_lines: app.edit_preview_lines,
        search_preview_lines: app.search_preview_lines,
        show_thoughts: app.show_thoughts,
        collapse_tools: app.collapse_tools,
        notify_mode: app.notify_mode,
        window_title: app.window_title,
        mouse: app.mouse,
        keymap: app.keymap.clone(),
        commands: app.commands.clone(),
        theme: app.theme.clone(),
        status_bar: app.status_bar.clone(),
        loop_guard: app.loop_guard.clone(),
        clipboard_command: runtime_mgr.clipboard_command.clone(),
        container_build: runtime_mgr.container_build.clone(),
        ..Default::default()
    }
}

fn apply_runtime_config(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    cfg: crate::config::AppConfig,
    prev_default_agent: &Option<String>,
    prev_default_sandbox: &Option<String>,
) -> bool {
    let prev_commands = app.commands.clone();
    let prev_timeout = app.keymap.chord_timeout_ms;

    app.message_format = cfg.message_format;
    app.plan_banner_mode = cfg.plan_banner_mode;
    app.edit_preview_lines = cfg.edit_preview_lines;
    app.search_preview_lines = cfg.search_preview_lines;
    let thoughts_changed = app.show_thoughts != cfg.show_thoughts;
    let collapse_changed = app.collapse_tools != cfg.collapse_tools;
    app.show_thoughts = cfg.show_thoughts;
    app.collapse_tools = cfg.collapse_tools;
    app.notify_mode = cfg.notify_mode;
    app.window_title = cfg.window_title;
    app.mouse = cfg.mouse;
    if (thoughts_changed || collapse_changed) && app.chat_focus == ChatFocus::Transcript {
        app.sync_selection_after_visibility_change();
    }
    app.keymap = cfg.keymap;
    if app.keymap.chord_timeout_ms != prev_timeout {
        app.chord_matcher
            .set_timeout(std::time::Duration::from_millis(
                app.keymap.chord_timeout_ms,
            ));
    }
    app.theme = cfg.theme;
    app.status_bar = cfg.status_bar;
    app.set_loop_guard(cfg.loop_guard.clone());
    runtime_mgr.mcp_opts.loop_guard = cfg.loop_guard;
    runtime_mgr.clipboard_command = cfg.clipboard_command;
    if runtime_mgr.container_build != cfg.container_build {
        runtime_mgr.container_build = cfg.container_build;
        app.available_agents = crate::tui::runner::actions::agent_options_from_catalog(
            &runtime_mgr.presets,
            &runtime_mgr.container_build,
            runtime_mgr.probe_snapshot.as_ref(),
        );
    }
    if cfg.commands != prev_commands {
        app.set_commands(cfg.commands);
    }

    let defaults = crate::config::AppConfig::default();
    &cfg.default_agent != prev_default_agent
        || &cfg.default_sandbox != prev_default_sandbox
        || cfg.mcp != defaults.mcp
        || cfg.sessions != defaults.sessions
        || cfg.memory != defaults.memory
}

fn is_startup_only_option(name: &str) -> bool {
    matches!(
        name.trim(),
        "default_agent"
            | "default_sandbox"
            | "interactive_shell"
            | "mcp_enabled"
            | "mcp_transport"
            | "mcp_access"
            | "mcp_bind"
            | "mcp_advertise_url"
            | "mcp_isolate_image"
            | "mcp_max_search_matches"
            | "mcp_max_tree_entries"
            | "sessions_enabled"
            | "sessions_db_path"
            | "sessions_delete_agent_session_on_exit"
            | "sessions_max_replay_bytes"
            | "memory_enabled"
            | "memory_allow_agent_write"
            | "memory_max_memories_per_repo"
            | "memory_max_memory_bytes"
    )
}

/// Evaluate a single `devacprc` directive line against the live runtime config
/// and report status or errors via `app.push_notice`.
pub(crate) fn eval_runtime_rc_line(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    line: &str,
    custom_notice: Option<String>,
) {
    let mut cfg = snapshot_runtime_config(app, runtime_mgr);
    let prev_default_agent = cfg.default_agent.clone();
    let prev_default_sandbox = cfg.default_sandbox.clone();
    let base_dir = runtime_mgr
        .config_path
        .as_deref()
        .and_then(std::path::Path::parent);
    let mut stack = Vec::new();

    if let Err(e) =
        crate::rc::parser::eval_rc_str(&mut cfg, line, "<runtime>", base_dir, &mut stack)
    {
        app.push_notice(format!(
            "Command failed: {}",
            sanitize_single_line(&e.to_string())
        ));
        return;
    }

    if let Err(e) = cfg.loop_guard.validate() {
        app.push_notice(format!(
            "Invalid loop_guard configuration: {}",
            sanitize_single_line(&e.to_string())
        ));
        return;
    }

    let startup_changed = apply_runtime_config(
        app,
        runtime_mgr,
        cfg,
        &prev_default_agent,
        &prev_default_sandbox,
    );
    if let Some(msg) = custom_notice {
        app.push_notice(msg);
    } else if startup_changed {
        app.push_notice(
            "Startup-only option updated (takes effect on next session/restart).".to_string(),
        );
    }
}

pub(crate) fn execute_runtime_rc_command(
    app: &mut AppState,
    runtime_mgr: &mut RuntimeManager,
    call: &CommandCall,
) {
    match call.id {
        CommandId::Toggle => match call.args.as_slice() {
            [opt] => {
                let mut cfg = snapshot_runtime_config(app, runtime_mgr);
                let prev_default_agent = cfg.default_agent.clone();
                let prev_default_sandbox = cfg.default_sandbox.clone();
                match crate::rc::options::toggle_option(&mut cfg, opt) {
                    Ok(val) => {
                        let startup_note = if is_startup_only_option(opt) {
                            " (takes effect on next session/restart)"
                        } else {
                            ""
                        };
                        if let Err(e) = cfg.loop_guard.validate() {
                            app.push_notice(format!(
                                "Invalid loop_guard configuration: {}",
                                sanitize_single_line(&e.to_string())
                            ));
                            return;
                        }
                        apply_runtime_config(
                            app,
                            runtime_mgr,
                            cfg,
                            &prev_default_agent,
                            &prev_default_sandbox,
                        );
                        app.push_notice(format!("Set {opt} = {val}{startup_note}"));
                    }
                    Err(e) => {
                        app.push_notice(format!(
                            "Command failed: {}",
                            sanitize_single_line(&e.to_string())
                        ));
                    }
                }
            }
            _ => app.push_notice("Usage: %toggle <bool_option>".to_string()),
        },
        CommandId::Set => {
            let line = match call.args.as_slice() {
                [opt] => format!("set {}", quote_rc_arg(opt)),
                [opt, eq, val] if eq == "=" => {
                    format!("set {} = {}", quote_rc_arg(opt), quote_rc_arg(val))
                }
                [opt, val] => format!("set {} = {}", quote_rc_arg(opt), quote_rc_arg(val)),
                _ => {
                    app.push_notice(
                        "Usage: %set <option> [=] <value> or %set <bool_option>".to_string(),
                    );
                    return;
                }
            };
            let msg = call
                .args
                .first()
                .filter(|opt| is_startup_only_option(opt))
                .map(|opt| {
                    format!("Option '{opt}' updated (takes effect on next session/restart).")
                });
            eval_runtime_rc_line(app, runtime_mgr, &line, msg);
        }
        other => {
            let Some(directive) = rc_directive_name(other) else {
                return;
            };
            let mut line = directive.to_string();
            for arg in &call.args {
                line.push(' ');
                line.push_str(&quote_rc_arg(arg));
            }
            let msg = if other == CommandId::Source {
                call.args
                    .first()
                    .map(|p| format!("Sourced '{}'.", sanitize_single_line(p)))
            } else {
                None
            };
            eval_runtime_rc_line(app, runtime_mgr, &line, msg);
        }
    }
}

fn rc_directive_name(id: CommandId) -> Option<&'static str> {
    match id {
        CommandId::Unset => Some("unset"),
        CommandId::Reset => Some("reset"),
        CommandId::Bind => Some("bind"),
        CommandId::Unbind => Some("unbind"),
        CommandId::Command => Some("command"),
        CommandId::Uncommand => Some("uncommand"),
        CommandId::Color => Some("color"),
        CommandId::Source => Some("source"),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_runner_commands.rs"]
mod tests;
