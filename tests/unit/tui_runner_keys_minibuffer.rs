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
