// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{PlanContent, PlanUpdate, SessionUpdate};
use crate::config::{MemoryConfig, SessionsConfig};
use crate::sessions::{CreateSessionParams, SessionLogger};
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, setup_runner_harness};
use crate::tui::app::ChatItem;
use crate::tui::index::IndexMode;
use crate::tui::runner::RunnerEnv;
use crate::tui::runner::runtime::{RuntimeBootError, RuntimeBootMsg, RuntimeState};
use std::collections::BTreeMap;

#[test]
fn flush_unlogged_items_persists_all_record_types_and_load_older_window_pages() {
    let (_tmp, store, mut app, _mgr) = setup_runner_harness();
    let sid = "1700000000-evt11111";
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: sid.to_string(),
                parent_session_id: None,
                repo_root: _tmp.path().to_string_lossy().into_owned(),
                repo_name: "demo".into(),
                git_branch: "master".into(),
                agent: "opencode".into(),
                model: "m1".into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: "acp-1".into(),
                title: String::new(),
                ts: 1_700_000_000,
            },
        )
        .unwrap(),
    );
    app.devacp_session_id = Some(sid.to_string());
    app.items.push(ChatItem::user("hello".into()));
    app.items.push(ChatItem::thought("hmm".into()));
    app.items.push(ChatItem::assistant("hi".into()));
    app.items.push(ChatItem::ToolCallBlock {
        id: "tc1".into(),
        title: "read".into(),
        kind: Some("read".into()),
        status: "completed".into(),
        input_preview: Some("{}".into()),
        output_preview: Some("ok".into()),
        display: None,
        job_id: None,
        location: None::<String>,
        mime_type: None,
        seq: None,
    });
    app.items.push(ChatItem::SystemNotice("ignored".into()));
    flush_unlogged_items(&mut app, &mut logger);
    assert_eq!(app.flushed_item_count, app.items.len());

    // Now test load_older_window when only the last item is resident.
    let loaded = store.load_session(sid).unwrap();
    assert!(loaded.items.len() >= 4);
    let last_item = loaded.items.last().cloned().unwrap();
    app.items = vec![last_item];
    app.window_start_seq = app.min_resident_seq();
    app.scroll_offset = 0;
    assert!(load_older_window(&mut app, &store));
    assert!(app.items.len() >= 4);

    // No-op when scrolled far down or without session id.
    app.scroll_offset = 500;
    assert!(!load_older_window(&mut app, &store));
    app.devacp_session_id = None;
    assert!(!load_older_window(&mut app, &store));
}

#[test]
fn handle_acp_event_covers_updates_filtering_stderr_turn_finish_and_exit() {
    let (_tmp, store, mut app, _mgr) = setup_runner_harness();
    let sid = "1700000000-evt22222";
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: sid.to_string(),
                parent_session_id: None,
                repo_root: _tmp.path().to_string_lossy().into_owned(),
                repo_name: "demo".into(),
                git_branch: "master".into(),
                agent: "opencode".into(),
                model: "m1".into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: "acp-active".into(),
                title: String::new(),
                ts: 1_700_000_000,
            },
        )
        .unwrap(),
    );
    app.session_id = "acp-active".into();

    // Inactive session update is ignored.
    handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("other".into()),
            update: SessionUpdate::AgentMessageChunk("skip".into()),
        },
        &mut logger,
    );
    assert!(app.items.is_empty());

    // Plan update, plan removal, and title update log to session.
    handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-active".into()),
            update: SessionUpdate::PlanUpdate(PlanUpdate {
                plan_id: "p1".into(),
                content: PlanContent::Markdown {
                    content: "step 1".into(),
                    path: None,
                },
            }),
        },
        &mut logger,
    );
    handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-active".into()),
            update: SessionUpdate::PlanRemoved {
                plan_id: "p1".into(),
            },
        },
        &mut logger,
    );
    handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-active".into()),
            update: SessionUpdate::SessionInfoUpdate {
                title: Some(Some("New Title".into())),
                updated_at: None,
            },
        },
        &mut logger,
    );
    assert_eq!(app.session_title.as_deref(), Some("New Title"));

    // TurnFinished for inactive session ignored; active session finishes turn.
    app.start_turn();
    handle_acp_event(
        &mut app,
        AcpEvent::TurnFinished {
            session_id: "other".into(),
            result: Ok(crate::acp::types::TurnOutcome {
                stop_reason: "end_turn".into(),
                usage: None,
            }),
        },
        &mut logger,
    );
    assert!(app.is_generating);
    handle_acp_event(
        &mut app,
        AcpEvent::TurnFinished {
            session_id: "acp-active".into(),
            result: Ok(crate::acp::types::TurnOutcome {
                stop_reason: "end_turn".into(),
                usage: None,
            }),
        },
        &mut logger,
    );
    assert!(!app.is_generating);

    // Stderr error/fatal lines surface as notices; non-error lines ignored.
    let before = app.items.len();
    handle_acp_event(
        &mut app,
        AcpEvent::StderrLine("harmless info".into()),
        &mut logger,
    );
    assert_eq!(app.items.len(), before);
    handle_acp_event(
        &mut app,
        AcpEvent::StderrLine("fatal: disk full".into()),
        &mut logger,
    );
    assert_eq!(app.items.len(), before + 1);

    // Elicitation complete and AgentExited cancel open AuthDialog.
    handle_acp_event(
        &mut app,
        AcpEvent::ElicitationComplete {
            elicitation_id: "e1".into(),
        },
        &mut logger,
    );
    app.open_empty_auth_dialog("auth");
    if let Some(ActiveModal::AuthDialog { in_progress, .. }) = &mut app.modal {
        *in_progress = Some("oauth".into());
    }
    handle_acp_event(
        &mut app,
        AcpEvent::AgentExited { reason: None },
        &mut logger,
    );
    assert!(matches!(
        app.modal,
        Some(ActiveModal::AuthDialog {
            in_progress: None,
            error: Some(_),
            ..
        })
    ));
}

#[tokio::test]
async fn handle_boot_msg_folder_switch_sandbox_switch_and_resolve_repo() {
    let (repo_dir, _repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "fn a() {}\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let mut sandboxes = BTreeMap::new();
    sandboxes.insert(
        "local".into(),
        SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            description: Some("local host".into()),
            ..Default::default()
        },
    );
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;

    // Boot error with matching generation sets Error state and opens ErrorDialog.
    mgr.state = RuntimeState::Connecting {
        repo_root: repo_dir.path().to_path_buf(),
        agent_label: "opencode".into(),
        generation: 7,
    };
    handle_runtime_boot_msg(
        RuntimeBootMsg {
            generation: 7,
            repo_root: repo_dir.path().to_path_buf(),
            result: Err(RuntimeBootError::from_error(anyhow::anyhow!(
                "spawn failed"
            ))),
        },
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(mgr.state, RuntimeState::Error { .. }));
    assert!(matches!(app.modal, Some(ActiveModal::ErrorDialog { .. })));

    // Stale generation error is ignored.
    app.modal = None;
    handle_runtime_boot_msg(
        RuntimeBootMsg {
            generation: 1,
            repo_root: repo_dir.path().to_path_buf(),
            result: Err(RuntimeBootError::from_error(anyhow::anyhow!("stale"))),
        },
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());

    // resolve_target_repo_for_new with filter and cwd fallback.
    app.index.active_repo_filter = Some(repo_dir.path().to_path_buf());
    assert!(resolve_target_repo_for_new(&app).is_some());
    app.index.active_repo_filter = None;
    app.index.mode = IndexMode::Memories;
    let _ = resolve_target_repo_for_new(&app);

    // switch_folder_and_runtime to index 0 (All repositories).
    switch_folder_and_runtime(&mut app, &mut mgr, 0, &store, &mut logger, &sess_cfg).await;

    // switch_sandbox_preset: unknown, select local, already active, disable, already disabled.
    switch_sandbox_preset(Some("missing"), &mut app, &mut mgr, &sandboxes).await;
    switch_sandbox_preset(Some("local"), &mut app, &mut mgr, &sandboxes).await;
    assert_eq!(app.sandbox_name.as_deref(), Some("local"));
    switch_sandbox_preset(Some("local"), &mut app, &mut mgr, &sandboxes).await;
    switch_sandbox_preset(None, &mut app, &mut mgr, &sandboxes).await;
    assert!(app.sandbox_name.is_none());
    switch_sandbox_preset(None, &mut app, &mut mgr, &sandboxes).await;
}

#[tokio::test]
async fn switch_agent_preset_covers_unknown_same_generating_index_and_read_only() {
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

    mgr.presets.insert(
        "agent-a".into(),
        crate::config::AgentPreset::ollama_cmd("echo", Vec::new()),
    );
    mgr.presets.insert(
        "agent-b".into(),
        crate::config::AgentPreset::ollama_cmd("echo", Vec::new()),
    );
    mgr.agent_label = "agent-a".into();

    switch_agent_preset("unknown", &mut app, &mut mgr, &mut logger, env).await;
    switch_agent_preset("agent-a", &mut app, &mut mgr, &mut logger, env).await;

    app.view = crate::tui::index::AppView::Chat;
    app.is_generating = true;
    switch_agent_preset("agent-b", &mut app, &mut mgr, &mut logger, env).await;
    app.is_generating = false;

    app.read_only = true;
    switch_agent_preset("agent-b", &mut app, &mut mgr, &mut logger, env).await;
    assert_eq!(mgr.agent_label, "agent-b");

    app.view = crate::tui::index::AppView::Index;
    app.read_only = false;
    switch_agent_preset("agent-a", &mut app, &mut mgr, &mut logger, env).await;
    assert_eq!(mgr.agent_label, "agent-a");
    assert!(app.index.status_flash.is_some());

    // switch_folder_and_runtime with a missing repo path reports missing-repo.
    app.index.folders.push(crate::sessions::RepoFolderSummary {
        repo_root: "/tmp/definitely-missing-devacp-repo-9999".into(),
        repo_name: "missing".into(),
        session_count: 1,
        memory_count: 0,
        latest_updated_ts: 0,
    });
    let idx = app.index.folders.len();
    switch_folder_and_runtime(&mut app, &mut mgr, idx, &store, &mut logger, &sess_cfg).await;
    assert_eq!(app.agent_status, "missing-repo");
}

#[cfg(unix)]
#[tokio::test]
async fn handle_agent_exited_restarts_within_budget_then_pauses() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "fn a() {}\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let defaults = crate::tui::runner::InitialSessionDefaults::default();
    let sandboxes = BTreeMap::new();
    let env = crate::tui::runner::RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &defaults,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;
    app.view = crate::tui::index::AppView::Chat;
    app.read_only = false;
    app.repo = repo.clone();
    mgr.set_active_agent(
        "mock".into(),
        crate::config::AgentPreset::ollama_cmd("echo", Vec::new()),
    );

    let make_ready = |mgr: &mut RuntimeManager, repo: &RepoContext| {
        let tmp_script = tempfile::tempdir().unwrap();
        let spec = crate::test_support::mock_acp_spec(tmp_script.path(), "idle.sh", "sleep 30\n");
        let (client, event_rx) = crate::acp::client::AcpClient::spawn_spec(&spec).unwrap();
        let (approval_tx, mcp_approval_rx) = tokio::sync::mpsc::channel(64);
        let (mcp_tool_tx, mcp_tool_rx) = tokio::sync::mpsc::channel(64);
        let rt = crate::tui::runner::runtime::RepoRuntime {
            repo: repo.clone(),
            agent_label: "mock".into(),
            runtime_kind: crate::config::AgentRuntime::Podman,
            client,
            event_rx,
            mcp_approval_rx,
            mcp_tool_rx,
            init: crate::acp::types::InitializeResult {
                protocol_version: 1,
                agent_info: None,
                agent_capabilities: crate::acp::types::AgentCapabilities::default(),
                auth_methods: Vec::new(),
            },
            attached_servers: Vec::new(),
            mcp_label: "off".into(),
            mcp_server: None,
            mcp_call_count: None,
            checkpoints: Arc::new(tokio::sync::Mutex::new(
                crate::checkpoint::CheckpointManager::new(Arc::new(repo.clone())),
            )),
            sandbox: crate::sandbox::new_shared_sandbox(None),
            sandbox_state: None,
            sandbox_platform: None,
            approval_tx,
            mcp_tool_tx,
            mcp_policy: Arc::new(std::sync::RwLock::new(
                crate::mcp::gate::McpPermissionPolicy::default(),
            )),
        };
        mgr.state = RuntimeState::Ready(Box::new(rt));
        tmp_script
    };

    // First two exits auto-restart (DEFAULT_MAX_AUTO_RESTARTS = 2).
    let _g1 = make_ready(&mut mgr, &repo);
    app.start_turn();
    handle_agent_exited(
        Some("killed by signal 9".into()),
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;
    assert!(!app.is_generating);
    assert!(matches!(mgr.state, RuntimeState::Connecting { .. }));
    assert!(matches!(
        mgr.pending_action,
        Some(crate::tui::runner::PendingChatAction::ContinueCurrentSession(_))
    ));

    let _g2 = make_ready(&mut mgr, &repo);
    handle_agent_exited(Some("code 1".into()), &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(mgr.state, RuntimeState::Connecting { .. }));

    // Third exit within the window hits the crash-loop budget and stays in Error.
    let _g3 = make_ready(&mut mgr, &repo);
    handle_agent_exited(Some("code 1".into()), &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(mgr.state, RuntimeState::Error { .. }));
    assert_eq!(app.agent_status, "disconnected");
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("automatic restart paused")
    )));

    // Submitting a prompt while disconnected triggers reconnect preserving the prompt.
    crate::tui::runner::keys_chat::forward_prompt_to_agent(
        &mut app,
        &mut mgr,
        &mut logger,
        env,
        "hello after reconnect".into(),
    )
    .await;
    assert!(matches!(mgr.state, RuntimeState::Connecting { .. }));
    match &mgr.pending_action {
        Some(crate::tui::runner::PendingChatAction::ContinueCurrentSession(p)) => {
            assert_eq!(p.auto_send_prompt.as_deref(), Some("hello after reconnect"));
        }
        _ => panic!("expected ContinueCurrentSession with auto_send_prompt"),
    }

    // Submitting while Connecting restores app.input instead of losing it.
    app.input.clear();
    crate::tui::runner::keys_chat::forward_prompt_to_agent(
        &mut app,
        &mut mgr,
        &mut logger,
        env,
        "still typing".into(),
    )
    .await;
    assert_eq!(app.input, "still typing");
}

#[tokio::test]
async fn parse_reconnect_target_and_sandbox_reconnect_command() {
    assert_eq!(parse_reconnect_target(&[]), Ok(ReconnectTarget::Agent));
    assert_eq!(
        parse_reconnect_target(&["agent".into()]),
        Ok(ReconnectTarget::Agent)
    );
    assert_eq!(
        parse_reconnect_target(&["SANDBOX".into()]),
        Ok(ReconnectTarget::Sandbox)
    );
    assert_eq!(
        parse_reconnect_target(&["All".into()]),
        Ok(ReconnectTarget::All)
    );
    assert!(parse_reconnect_target(&["other".into()]).is_err());
    assert!(parse_reconnect_target(&["agent".into(), "extra".into()]).is_err());

    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "fn a() {}\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let defaults = crate::tui::runner::InitialSessionDefaults::default();
    let sandboxes = BTreeMap::new();
    let env = crate::tui::runner::RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &defaults,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let mut logger = None;
    app.view = crate::tui::index::AppView::Chat;
    app.repo = repo.clone();

    // Invalid arg prints usage notice.
    handle_reconnect_command(&["bogus".into()], &mut app, &mut mgr, &mut logger, env).await;
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Usage: :reconnect [agent|sandbox|all]")
    )));

    // Unconfigured sandbox prints clear notice.
    handle_reconnect_command(&["sandbox".into()], &mut app, &mut mgr, &mut logger, env).await;
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("No active sandbox configured")
    )));

    // Generating blocks sandbox restart.
    app.is_generating = true;
    handle_reconnect_command(&["sandbox".into()], &mut app, &mut mgr, &mut logger, env).await;
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Wait for generation to finish")
    )));
    app.is_generating = false;

    // Ready runtime with local sandbox restarts cleanly.
    let tmp_script = tempfile::tempdir().unwrap();
    let spec = crate::test_support::mock_acp_spec(tmp_script.path(), "idle.sh", "sleep 30\n");
    let (client, event_rx) = crate::acp::client::AcpClient::spawn_spec(&spec).unwrap();
    let (approval_tx, mcp_approval_rx) = tokio::sync::mpsc::channel(64);
    let (mcp_tool_tx, mcp_tool_rx) = tokio::sync::mpsc::channel(64);
    let local_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("alpine:latest".into()),
        ..Default::default()
    });
    let active_sb = crate::sandbox::ActiveSandbox::new(
        "local".into(),
        Arc::clone(&local_cfg),
        Arc::new(repo.clone()),
        Arc::clone(&mgr.refs),
        None,
    );
    mgr.sandbox_cfg = Some(("local".into(), local_cfg));
    mgr.state = RuntimeState::Ready(Box::new(crate::tui::runner::runtime::RepoRuntime {
        repo: repo.clone(),
        agent_label: "mock".into(),
        runtime_kind: crate::config::AgentRuntime::Podman,
        client,
        event_rx,
        mcp_approval_rx,
        mcp_tool_rx,
        init: crate::acp::types::InitializeResult {
            protocol_version: 1,
            agent_info: None,
            agent_capabilities: crate::acp::types::AgentCapabilities::default(),
            auth_methods: Vec::new(),
        },
        attached_servers: Vec::new(),
        mcp_label: "off".into(),
        mcp_server: None,
        mcp_call_count: None,
        checkpoints: Arc::new(tokio::sync::Mutex::new(
            crate::checkpoint::CheckpointManager::new(Arc::new(repo.clone())),
        )),
        sandbox: crate::sandbox::new_shared_sandbox(Some(active_sb)),
        sandbox_state: None,
        sandbox_platform: None,
        approval_tx,
        mcp_tool_tx,
        mcp_policy: Arc::new(std::sync::RwLock::new(
            crate::mcp::gate::McpPermissionPolicy::default(),
        )),
    }));
    handle_reconnect_command(&["sandbox".into()], &mut app, &mut mgr, &mut logger, env).await;
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Restarted sandbox 'local'")
    )));
    if let RuntimeState::Ready(rt) = std::mem::replace(&mut mgr.state, RuntimeState::Idle) {
        rt.shutdown().await;
    }
}

#[test]
fn load_older_window_requires_explicit_start_and_clears_on_short_or_empty_page() {
    let (_tmp, store, mut app, _mgr) = setup_runner_harness();
    let sid = "1700000000-evtpage1";
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: sid.to_string(),
                parent_session_id: None,
                repo_root: _tmp.path().to_string_lossy().into_owned(),
                repo_name: "demo".into(),
                git_branch: "master".into(),
                agent: "opencode".into(),
                model: "m1".into(),
                mode: "build".into(),
                sandbox: String::new(),
                acp_session_id: "acp-page".into(),
                title: String::new(),
                ts: 1_700_000_000,
            },
        )
        .unwrap(),
    );
    app.devacp_session_id = Some(sid.to_string());
    app.items.push(ChatItem::user("first".into()));
    app.items.push(ChatItem::assistant("second".into()));
    flush_unlogged_items(&mut app, &mut logger);

    // Without an explicit window_start_seq, do not fall back to min_resident_seq().
    let loaded = store.load_session(sid).unwrap();
    let last_item = loaded.items.last().cloned().unwrap();
    app.items = vec![last_item];
    app.window_start_seq = None;
    app.scroll_offset = 0;
    assert!(!load_older_window(&mut app, &store));
    assert_eq!(app.items.len(), 1);

    // With an explicit boundary returning fewer than WINDOW_PAGE_SIZE items, clear window_start_seq.
    app.window_start_seq = app.min_resident_seq();
    assert!(load_older_window(&mut app, &store));
    assert_eq!(app.window_start_seq, None);
    assert_eq!(app.items.len(), 2);

    // Empty page also clears window_start_seq.
    app.window_start_seq = Some(0);
    assert!(!load_older_window(&mut app, &store));
    assert_eq!(app.window_start_seq, None);
}

#[tokio::test]
async fn sandbox_reconnect_and_switch_reject_while_generating_in_index_view() {
    let (_tmp, _store, mut app, mut mgr) = setup_runner_harness();
    let sandboxes = BTreeMap::from([(
        "local".to_string(),
        crate::sandbox::SandboxConfig {
            driver: crate::sandbox::SandboxDriverKind::Podman,
            ..Default::default()
        },
    )]);
    mgr.sandbox_cfg = Some(("local".into(), Arc::new(sandboxes["local"].clone())));
    app.sandbox_name = Some("local".into());
    app.view = crate::tui::index::AppView::Index;
    app.is_generating = true;

    reconnect_active_sandbox(&mut app, &mut mgr).await;
    assert!(
        app.index
            .status_flash
            .as_deref()
            .is_some_and(|m| m.contains("Wait for generation"))
            || app.items.iter().any(|i| matches!(
                i,
                ChatItem::SystemNotice(m) if m.contains("Wait for generation")
            ))
    );

    app.index.status_flash = None;
    app.items.clear();
    switch_sandbox_preset(None, &mut app, &mut mgr, &sandboxes).await;
    assert!(
        app.index
            .status_flash
            .as_deref()
            .is_some_and(|m| m.contains("Wait for generation"))
    );
}

#[tokio::test]
async fn switch_agent_preset_retries_error_state_and_preserves_pending_new_session() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[]);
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

    mgr.presets.insert(
        "ollama-native".into(),
        crate::config::AgentPreset::ollama_cmd("/bin/false", Vec::new()),
    );
    mgr.set_active_agent("ollama-native".into(), mgr.presets["ollama-native"].clone());
    mgr.state = RuntimeState::Error {
        repo_root: repo.root.clone(),
    };
    app.repo = repo.clone();
    app.view = crate::tui::index::AppView::Chat;

    // Selecting the same failed agent triggers reconnect rather than a no-op notice.
    switch_agent_preset("ollama-native", &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(mgr.state, RuntimeState::Connecting { .. }));
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::ContinueCurrentSession(_))
    ));

    // After clearing active agent with a pending NewSession, picking an agent
    // preserves NewSession instead of converting it to ContinueCurrentSession.
    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
    crate::tui::runner::actions::clear_agent_selection(&mut app, &mut mgr);
    mgr.pending_start_repo = Some(repo);
    mgr.pending_action = Some(PendingChatAction::NewSession {
        parent_session_id: None,
        replay_context: None,
        title: String::new(),
    });
    switch_agent_preset("ollama-native", &mut app, &mut mgr, &mut logger, env).await;
    assert!(matches!(mgr.state, RuntimeState::Connecting { .. }));
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::NewSession { .. })
    ));

    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}
