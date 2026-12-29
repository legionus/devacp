// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::{MemoryConfig, SessionsConfig};
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, setup_runner_harness};
use std::collections::BTreeMap;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn rollback_guard_permissions_and_prompt_guards() {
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

    // guard_external_action
    app.read_only = true;
    assert!(guard_external_action(&mut app, TerminalExternalAction::EditChatInput).is_none());
    perform_rollback_checkpoint(&mut app, &mgr, false).await;
    forward_prompt_to_agent(&mut app, &mut mgr, &mut logger, env, "hi".into()).await;

    app.read_only = false;
    app.is_generating = true;
    assert!(guard_external_action(&mut app, TerminalExternalAction::ViewGitDiff).is_none());
    perform_rollback_checkpoint(&mut app, &mgr, false).await;

    app.is_generating = false;
    assert!(guard_external_action(&mut app, TerminalExternalAction::ViewGitDiff).is_some());
    perform_rollback_checkpoint(&mut app, &mgr, false).await;
    forward_prompt_to_agent(&mut app, &mut mgr, &mut logger, env, "hi".into()).await;
    assert!(
        submit_chat_input(&mut app, &mut mgr, &mut logger, env)
            .await
            .is_none()
    );

    // apply_permissions_command with None and with policy
    apply_permissions_command(&mut app, &[], None, PermissionsCommand::List);
    apply_permissions_command(
        &mut app,
        &[vec!["cargo".into()]],
        None,
        PermissionsCommand::List,
    );
    apply_permissions_command(&mut app, &[], None, PermissionsCommand::Reset);
    apply_permissions_command(&mut app, &[], None, PermissionsCommand::Remove(1));

    let policy = Arc::new(RwLock::new(McpPermissionPolicy::new(vec![vec![
        "make".into(),
    ]])));
    apply_permissions_command(&mut app, &[], Some(&policy), PermissionsCommand::List);
    apply_permissions_command(&mut app, &[], Some(&policy), PermissionsCommand::Remove(99));
    apply_permissions_command(&mut app, &[], Some(&policy), PermissionsCommand::Reset);
}

#[test]
fn chat_text_buffer_and_popup_key_handlers() {
    let (_tmp, store, mut app, _mgr) = setup_runner_harness();
    for code in [
        KeyCode::Char('h'),
        KeyCode::Char('i'),
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Backspace,
        KeyCode::Delete,
    ] {
        handle_chat_text_input(&mut app, key(code));
    }

    let mut buf = TextBuffer::new(String::new());
    assert!(handle_text_buffer_edit_key(
        &mut buf,
        key(KeyCode::Char('a'))
    ));
    assert!(handle_text_buffer_edit_key(
        &mut buf,
        key(KeyCode::Char('b'))
    ));
    assert!(!handle_text_buffer_edit_key(&mut buf, key(KeyCode::Left)));
    assert!(!handle_text_buffer_edit_key(&mut buf, key(KeyCode::Right)));
    assert!(!handle_text_buffer_edit_key(&mut buf, key(KeyCode::Home)));
    assert!(!handle_text_buffer_edit_key(&mut buf, key(KeyCode::End)));
    assert!(!handle_text_buffer_edit_key(&mut buf, key(KeyCode::Delete)));
    assert!(handle_text_buffer_edit_key(
        &mut buf,
        key(KeyCode::Backspace)
    ));

    app.input = "/".into();
    app.cursor_chars = 1;
    app.refresh_slash_popup();
    assert!(handle_chat_popup_key(&mut app, key(KeyCode::Down)));
    assert!(handle_chat_popup_key(&mut app, key(KeyCode::Up)));
    assert!(handle_chat_popup_key(&mut app, key(KeyCode::Esc)));
    assert!(app.slash_popup.is_none());

    let mut logger = None;
    switch_to_index(&mut app, &store, &mut logger, IndexMode::Sessions);
    assert_eq!(app.view, crate::tui::index::AppView::Index);
}

#[tokio::test]
async fn copy_text_and_notify_handles_empty_and_oversized() {
    let (_tmp, _store, mut app, _mgr) = setup_runner_harness();
    copy_text_and_notify(&mut app, String::new(), "msg", None).await;
    copy_text_and_notify(
        &mut app,
        "x".repeat(clipboard::MAX_CLIPBOARD_BYTES + 1),
        "msg",
        None,
    )
    .await;
    assert!(app.items.len() >= 2);
}

#[tokio::test]
async fn forward_prompt_covers_not_ready_empty_session_generating_and_popups() {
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

    // Attach mock ACP runtime to exercise empty session_id, generating, and rebuild-fail paths.
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    app.repo = repo.clone();
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-chat\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo, &mut mgr, script).await;

    app.session_id = "s-chat".into();
    let saved_sid = std::mem::take(&mut app.session_id);
    forward_prompt_to_agent(&mut app, &mut mgr, &mut logger, env, "hello".into()).await;
    assert!(
        app.items
            .iter()
            .any(|i| matches!(i, ChatItem::SystemNotice(m) if m.contains("initializing")))
    );
    app.session_id = saved_sid;

    app.is_generating = true;
    forward_prompt_to_agent(&mut app, &mut mgr, &mut logger, env, "hello".into()).await;
    assert_eq!(
        app.queued_prompts.front().map(String::as_str),
        Some("hello")
    );
    app.queued_prompts.clear();
    app.is_generating = false;

    // Slash popup Tab and non-exact Enter substitute and close properly.
    app.input = "/he".into();
    app.cursor_chars = 3;
    app.refresh_slash_popup();
    assert!(handle_chat_popup_key(&mut app, key(KeyCode::Tab)));
    app.input = "/he".into();
    app.cursor_chars = 3;
    app.refresh_slash_popup();
    assert!(!handle_chat_popup_key(&mut app, key(KeyCode::Enter)));

    // Exact match Enter dismisses slash popup without substituting.
    app.input = "/help".into();
    app.cursor_chars = 5;
    app.refresh_slash_popup();
    if app.slash_popup.is_some() {
        assert!(!handle_chat_popup_key(&mut app, key(KeyCode::Enter)));
        assert!(app.slash_popup.is_none());
    }

    // File popup navigation and Esc dismissal.
    app.input = "@README".into();
    app.cursor_chars = app.input.chars().count();
    app.refresh_file_popup();
    if app.file_popup.is_some() {
        assert!(handle_chat_popup_key(&mut app, key(KeyCode::Down)));
        assert!(handle_chat_popup_key(&mut app, key(KeyCode::Up)));
        assert!(handle_chat_popup_key(&mut app, key(KeyCode::Esc)));
        assert!(app.file_popup.is_none());
    }

    // Control-modified char is ignored by handle_chat_text_input.
    let before = app.input.clone();
    handle_chat_text_input(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
    );
    assert_eq!(app.input, before);

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[tokio::test]
async fn inline_sandbox_command_guards_and_runs_in_local_sandbox() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind};
    use std::sync::Arc;

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let repo = crate::repo::RepoContext::discover(Some(_tmp.path())).unwrap();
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

    // Empty `!` prints usage notice.
    app.input = "!   ".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("Usage: !<command>")
    ));

    // Unclosed quote prints syntax error notice.
    app.input = "!\"oops".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("Invalid !<cmd> syntax:")
    ));

    // Without an active sandbox prints helpful notice.
    app.input = "!echo hi".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("No active sandbox configured")
    ));

    // Attach mock ACP runtime + Local ActiveSandbox and execute `!echo hello-sandbox`.
    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-sb\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, script).await;
    if let RuntimeState::Ready(ref rt) = mgr.state {
        let cfg = Arc::new(SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        });
        let sb = ActiveSandbox::new_test_local(
            "local".into(),
            cfg,
            Arc::new(repo),
            Arc::new(RefRepoRegistry::default()),
            None,
        );
        *rt.sandbox.write().await = Some(sb);
    }

    let (pipe_tx, mut pipe_rx) = tokio::sync::mpsc::unbounded_channel();
    mgr.pipe_tx = pipe_tx;
    app.input = "!echo hello-sandbox".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(!app.is_generating);
    let done = tokio::time::timeout(std::time::Duration::from_secs(3), pipe_rx.recv())
        .await
        .expect("inline sandbox command must complete via pipe_rx")
        .expect("pipe_rx must not close");
    assert!(
        done.summary
            .contains("$ echo hello-sandbox [sandbox:local] (exit 0)")
            && done.summary.contains("hello-sandbox"),
        "unexpected summary: {}",
        done.summary
    );

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[cfg(unix)]
#[tokio::test]
async fn inline_sandbox_command_is_async_rejects_overlap_and_cancels() {
    use crate::refs::RefRepoRegistry;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind};
    use std::sync::Arc;

    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let repo = crate::repo::RepoContext::discover(Some(_tmp.path())).unwrap();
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

    let script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"s-sb-async\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    crate::test_support::attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, script).await;
    if let RuntimeState::Ready(ref rt) = mgr.state {
        let cfg = Arc::new(SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        });
        let sb = ActiveSandbox::new_test_local(
            "local".into(),
            cfg,
            Arc::new(repo),
            Arc::new(RefRepoRegistry::default()),
            None,
        );
        *rt.sandbox.write().await = Some(sb);
    }

    let (pipe_tx, mut pipe_rx) = tokio::sync::mpsc::unbounded_channel();
    mgr.pipe_tx = pipe_tx;

    let started = std::time::Instant::now();
    app.input = "!sleep 0.3".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(
        started.elapsed() < std::time::Duration::from_millis(150),
        "inline !<cmd> must return immediately, took {:?}",
        started.elapsed()
    );
    assert!(mgr.has_running_inline_cmd());

    // Overlapping inline command is rejected while the first is running.
    app.input = "!echo second".into();
    submit_chat_input(&mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(m)) if m.contains("already running")
    ));

    // Cancelling aborts the running task cleanly.
    assert!(mgr.cancel_inline_cmd());
    assert!(!mgr.has_running_inline_cmd());
    assert!(pipe_rx.try_recv().is_err());

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}
