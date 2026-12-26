// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::{MemoryConfig, SessionsConfig};
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, setup_runner_harness};
use std::collections::BTreeMap;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn minibuffer_handles_command_search_pipe_limit_and_tag_modes() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    // Esc closes minibuffer
    app.open_command_minibuffer();
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.minibuffer.is_none());

    // Command popup Tab/Up/Down/Enter
    app.open_command_minibuffer();
    for ch in "hel".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Tab), &mut logger, env).await;
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Up), &mut logger, env).await;
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(app.minibuffer.is_none());

    // Invalid / empty / rc command dispatch
    execute_command_line(&mut app, &mut mgr, "no-such-command", &mut logger, env).await;
    execute_command_line(&mut app, &mut mgr, "   ", &mut logger, env).await;
    execute_command_line(
        &mut app,
        &mut mgr,
        "set show_thoughts = true",
        &mut logger,
        env,
    )
    .await;

    // TranscriptSearch no match
    app.open_transcript_search();
    for ch in "zzzz".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;

    // Pipe empty, control char, nothing selected
    submit_pipe_command(&mut app, &mgr, "   ".into());
    submit_pipe_command(&mut app, &mgr, "cat\n".into());
    submit_pipe_command(&mut app, &mgr, "cat".into());

    // IndexLimit and IndexTag
    app.open_index_limit();
    for ch in "demo".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert_eq!(app.index.limit_query, "demo");

    if app.open_index_tag() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    }
}

#[tokio::test]
async fn minibuffer_shares_keymap_text_editing_kill_buffer_and_history() {
    use crate::config::AppConfig;

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);

    // Kill multiline text from chat input so minibuffer yank must sanitize newlines.
    app.input = "line one\nline two".into();
    app.cursor_chars = app.input.chars().count();
    app.apply_input_edit(CommandId::ClearInput);

    app.command_history = vec!["old-cmd".into()];
    app.open_command_minibuffer();
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('y'), &mut logger, env).await;
    let yanked = app.minibuffer.as_ref().unwrap().buf.text.clone();
    assert!(!yanked.contains('\n'), "unexpected newline in '{yanked}'");
    assert!(yanked.contains("line one"));

    // Ctrl+a, Ctrl+e, Ctrl+Backspace, Ctrl+w, Ctrl+k, Ctrl+u.
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('a'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.cursor_chars, 0);
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('e'), &mut logger, env).await;
    let end_pos = app.minibuffer.as_ref().unwrap().buf.cursor_chars;
    assert_eq!(end_pos, yanked.chars().count());

    handle_minibuffer_key(&mut app, &mut mgr, ctrl('u'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "");
    for ch in "set foo=bar/baz".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_minibuffer_key(
        &mut app,
        &mut mgr,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "set foo=bar/");
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('w'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "set ");
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('a'), &mut logger, env).await;
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('k'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "");

    // Ctrl+p / Ctrl+n step command history.
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('p'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "old-cmd");
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('n'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "");

    // Custom keymap binding works inside minibuffer.
    let custom_cfg = AppConfig::from_rc_str(
        r#"bind chat "Ctrl+l" "%kill-line-start" "Kill start""#,
        None,
    )
    .unwrap();
    app.keymap = custom_cfg.keymap;
    for ch in "abc".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    handle_minibuffer_key(&mut app, &mut mgr, ctrl('l'), &mut logger, env).await;
    assert_eq!(app.minibuffer.as_ref().unwrap().buf.text, "");
}

#[tokio::test]
async fn history_search_minibuffer_filters_cycles_inserts_and_cancels() {
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;
    app.input = "original".into();
    app.input_history = vec!["cargo build".into(), "cargo test".into()];
    app.open_history_search(vec!["git status".into()]);

    for ch in "cargo".chars() {
        handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Char(ch)), &mut logger, env).await;
    }
    assert_eq!(app.history_search_selected(), Some("cargo test"));
    // Repeating Ctrl+r cycles to older match.
    handle_minibuffer_key(
        &mut app,
        &mut mgr,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.history_search_selected(), Some("cargo build"));
    // Up steps back to newer match.
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Up), &mut logger, env).await;
    assert_eq!(app.history_search_selected(), Some("cargo test"));
    // Esc cancels without replacing existing input.
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Esc), &mut logger, env).await;
    assert!(app.minibuffer.is_none());
    assert_eq!(app.input, "original");

    // Reopen, cycle via Down, and insert with Enter.
    app.open_history_search(vec!["git status".into()]);
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Down), &mut logger, env).await;
    assert_eq!(app.history_search_selected(), Some("cargo build"));
    handle_minibuffer_key(&mut app, &mut mgr, key(KeyCode::Enter), &mut logger, env).await;
    assert!(app.minibuffer.is_none());
    assert_eq!(app.input, "cargo build");
    assert_eq!(app.cursor_chars, "cargo build".chars().count());
}
