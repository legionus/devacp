// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::MemoryConfig;
use crate::sessions::{MemorySaveParams, MemorySource, SessionStore};
use crate::tui::app::{ActiveModal, AppState, ChatItem};
use crate::tui::editor;
use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalExternalAction {
    EditChatInput,
    EditMemoryEditorContent,
    EditTaskBrief,
    ViewGitDiff,
    OpenSandboxShell(crate::sandbox::inspect::SandboxEndpoint),
    AgentLogin {
        agent_label: String,
        preset: Box<crate::config::AgentPreset>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalActionOutcome {
    Done,
    ReconnectAgent,
}

const DEFAULT_TASK_BRIEF_TEMPLATE: &str = "# Task Brief\n\n## Goal\n\n## Constraints\n\n## Notes";

pub(crate) fn enter_tui_terminal() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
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
    execute!(
        stdout,
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange
    )?;
    Ok(())
}

pub(crate) async fn run_external_action(
    terminal: &mut crate::tui::render_pipeline::FixedDiffTerminal<CrosstermBackend<io::Stdout>>,
    app: &mut AppState,
    action: TerminalExternalAction,
    store: &SessionStore,
    mem_cfg: &MemoryConfig,
    interactive_shell: Option<&str>,
) -> Result<ExternalActionOutcome> {
    match action {
        TerminalExternalAction::EditChatInput => {
            let initial_text = app.input.clone();
            let outcome =
                suspend_run_blocking(terminal, move || {
                    editor::edit_in_external_editor(
                        &initial_text,
                        ".md",
                        editor::MAX_CHAT_EDITOR_BYTES,
                    )
                })
                .await?;
            match outcome {
                Ok(edited) => {
                    app.input = edited;
                    app.cursor_chars = app.input.chars().count();
                    app.input_viewport.follow_cursor = true;
                    app.history_idx = None;
                    app.refresh_slash_popup();
                }
                Err(e) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "External editor failed: {e}"
                    )));
                }
            }
        }
        TerminalExternalAction::EditMemoryEditorContent => {
            let initial_text = match &app.modal {
                Some(ActiveModal::MemoryEditor(ed)) => ed.content.text.clone(),
                _ => return Ok(ExternalActionOutcome::Done),
            };
            let max_bytes = mem_cfg.max_memory_bytes;
            let outcome = suspend_run_blocking(terminal, move || {
                editor::edit_in_external_editor(&initial_text, ".md", max_bytes)
            })
            .await?;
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
        TerminalExternalAction::EditTaskBrief => {
            if !mem_cfg.enabled {
                app.items.push(ChatItem::SystemNotice(
                    "Repository memories are disabled in configuration.".to_string(),
                ));
                return Ok(ExternalActionOutcome::Done);
            }
            let existing = store
                .get_memory(&app.repo.root, "task-brief")
                .ok()
                .flatten();
            let initial_text = existing
                .as_ref()
                .map(|m| m.content.clone())
                .unwrap_or_else(|| DEFAULT_TASK_BRIEF_TEMPLATE.to_string());
            let max_bytes = mem_cfg.max_memory_bytes;
            let outcome = suspend_run_blocking(terminal, move || {
                editor::edit_in_external_editor(&initial_text, ".md", max_bytes)
            })
            .await?;
            match outcome {
                Ok(edited) => {
                    if edited.trim().is_empty() {
                        app.items.push(ChatItem::SystemNotice(
                            "Task brief left unchanged (empty content ignored).".to_string(),
                        ));
                    } else {
                        let params = MemorySaveParams {
                            repo_root: app.repo.root.to_string_lossy().into_owned(),
                            repo_name: app.repo.repo_name(),
                            key: "task-brief".to_string(),
                            title: existing
                                .as_ref()
                                .map(|m| m.summary.title.clone())
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or_else(|| "Task Brief".to_string()),
                            content: edited,
                            source: MemorySource::User,
                            agent: app.agent_label.clone(),
                            tags: vec!["brief".to_string()],
                            max_memories_per_repo: mem_cfg.max_memories_per_repo,
                            max_memory_bytes: mem_cfg.max_memory_bytes,
                        };
                        match store.save_memory(&params) {
                            Ok(_) => {
                                let _ = app.index.refresh(store);
                                app.items.push(ChatItem::SystemNotice(
                                    "Saved 'task-brief' repository note.".to_string(),
                                ));
                            }
                            Err(e) => {
                                app.items.push(ChatItem::SystemNotice(format!(
                                    "Failed to save task-brief: {e}"
                                )));
                            }
                        }
                    }
                }
                Err(e) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "External editor failed: {e}"
                    )));
                }
            }
        }
        TerminalExternalAction::ViewGitDiff => {
            let repo = app.repo.clone();
            let outcome = suspend_run_blocking(terminal, move || {
                editor::view_git_diff_in_pager(&repo)
            })
            .await?;
            match outcome {
                Ok(true) => {}
                Ok(false) => {
                    app.items.push(ChatItem::SystemNotice(
                        "Working tree has no tracked git diff to view.".to_string(),
                    ));
                }
                Err(e) => {
                    app.items.push(ChatItem::SystemNotice(format!(
                        "Failed to open git diff in pager: {e}"
                    )));
                }
            }
        }
        TerminalExternalAction::OpenSandboxShell(endpoint) => {
            let shell = interactive_shell.map(str::to_string);
            let outcome = suspend_run_blocking(terminal, move || {
                let (program, args) = crate::sandbox::inspect::build_interactive_shell_command(
                    &endpoint,
                    shell.as_deref(),
                );
                let status = std::process::Command::new(&program)
                    .args(&args)
                    .status()
                    .map_err(|e| anyhow::anyhow!("Failed to start '{program}': {e}"))?;
                Ok(status.code())
            })
            .await?;
            if let Err(e) = outcome {
                app.items.push(ChatItem::SystemNotice(format!(
                    "Sandbox shell failed: {e}"
                )));
            }
        }
        TerminalExternalAction::AgentLogin {
            agent_label,
            preset,
        } => {
            let outcome = suspend_run_blocking(terminal, move || {
                crate::acp::launcher::run_agent_login_blocking(&agent_label, &preset)
            })
            .await?;
            match outcome {
                Ok(true) => {
                    if matches!(app.modal, Some(ActiveModal::AuthDialog { .. })) {
                        app.modal = None;
                        app.promote_next_acp_permission();
                    }
                    app.items.push(ChatItem::SystemNotice(
                        "Agent login succeeded; reconnecting ACP agent...".to_string(),
                    ));
                    return Ok(ExternalActionOutcome::ReconnectAgent);
                }
                Ok(false) => {
                    let msg = "Terminal login exited with a non-zero status.".to_string();
                    if let Some(ActiveModal::AuthDialog { error, .. }) = &mut app.modal {
                        *error = Some(msg);
                    } else {
                        app.items.push(ChatItem::SystemNotice(msg));
                    }
                }
                Err(e) => {
                    let msg = crate::sanitize::sanitize_single_line(&format!(
                        "Terminal login failed: {e}"
                    ));
                    if let Some(ActiveModal::AuthDialog { error, .. }) = &mut app.modal {
                        *error = Some(msg);
                    } else {
                        app.items.push(ChatItem::SystemNotice(msg));
                    }
                }
            }
        }
    }

    Ok(ExternalActionOutcome::Done)
}

async fn suspend_run_blocking<T, F>(
    terminal: &mut crate::tui::render_pipeline::FixedDiffTerminal<CrosstermBackend<io::Stdout>>,
    f: F,
) -> Result<Result<T>>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    restore_terminal()?;
    let res = tokio::task::spawn_blocking(f).await;
    enter_tui_terminal()?;
    terminal.clear()?;
    match res {
        Ok(inner) => Ok(inner),
        Err(e) => Err(anyhow::anyhow!("External terminal task failed: {e}")),
    }
}