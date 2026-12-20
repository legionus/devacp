// SPDX-License-Identifier: GPL-2.0-or-later

use crate::tui::app::AppState;
use crate::tui::runner::keys_chat::handle_prompt_edit_key;
use crate::tui::runner::RunnerEnv;
use crossterm::event::KeyEvent;

/// Handle keys while an inline prompt (`limit_editing` or `tag_editing`) is active
/// in the Sessions/Memories Index view. Returns `true` if the key was consumed.
pub(crate) fn handle_index_prompt_key(
    app: &mut AppState,
    key: KeyEvent,
    env: RunnerEnv<'_>,
) -> bool {
    let store = env.store;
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
        return true;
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
        return true;
    }

    app.index.status_flash = None;
    false
}
