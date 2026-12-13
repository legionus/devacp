// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::{MemoryConfig, SessionsConfig};
use crate::sessions::{SessionLogger, SessionStore};
use crate::tui::app::{ActiveModal, AppState, MemoryEditorState};
use crate::tui::index::{AppView, IndexFocus, IndexMode};
use crate::tui::runner::actions::{fork_session_and_attach, open_existing_session, start_new_chat_session};
use crate::tui::runner::events::{resolve_target_repo_for_new, switch_folder_and_runtime};
use crate::tui::runner::runtime::RuntimeManager;
use crossterm::event::{KeyCode, KeyEvent};

/// Handle a key press while the Sessions Index view is focused.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_index_key(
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
        if let Some(confirmed) = crate::tui::runner::keys_chat::handle_prompt_edit_key(
            key,
            &mut app.index.limit_draft,
        ) {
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
        if let Some(confirmed) = crate::tui::runner::keys_chat::handle_prompt_edit_key(
            key,
            &mut app.index.tag_draft,
        ) {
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
        app.help_scroll.offset = 0;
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
    if app.keybindings.sandbox_picker.matches(key) {
        app.open_sandbox_picker();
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
                        app.transcript_cache.invalidate_all();
                        app.window_start_seq = None;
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