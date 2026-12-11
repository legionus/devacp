// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::MemoryConfig;
use crate::tui::app::{ActiveModal, AppState, ChatItem};
use crate::tui::editor;
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::backend::CrosstermBackend;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) static KEYBOARD_ENHANCEMENT_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalEditTarget {
    ChatInput,
    MemoryEditorContent,
}

pub(crate) fn enter_tui_terminal() -> Result<()> {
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

pub(crate) fn restore_terminal() -> Result<()> {
    let mut stdout = io::stdout();
    if KEYBOARD_ENHANCEMENT_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    disable_raw_mode()?;
    execute!(stdout, LeaveAlternateScreen, DisableMouseCapture)?;
    Ok(())
}

pub(crate) async fn run_external_edit_target(
    terminal: &mut crate::tui::render_pipeline::FixedDiffTerminal<CrosstermBackend<io::Stdout>>,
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