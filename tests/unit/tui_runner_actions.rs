// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{AgentCapabilities, SessionCapabilities};
use crate::config::{MemoryConfig, SessionsConfig};
use crate::test_support::{EMPTY_INITIAL_DEFAULTS, attach_mock_acp_runtime, setup_runner_harness};
use crate::tui::runner::RunnerEnv;
use std::collections::BTreeMap;

const MOCK_FULL_SCRIPT: &str = concat!(
    "while IFS= read -r line; do\n",
    "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
    "  case \"$line\" in\n",
    "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"loadSession\":true,\"promptCapabilities\":{\"image\":true,\"embeddedContext\":true},\"sessionCapabilities\":{\"close\":{},\"delete\":{},\"resume\":{}}}}}\\n' \"$id\" ;;\n",
    "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-new-1\",\"modes\":{\"currentModeId\":\"build\",\"availableModes\":[{\"id\":\"build\",\"name\":\"Build\"},{\"id\":\"plan\",\"name\":\"Plan\"}]},\"models\":{\"currentModelId\":\"m1\",\"availableModels\":[{\"modelId\":\"m1\",\"name\":\"M1\"},{\"modelId\":\"m2\",\"name\":\"M2\"}]}}}\\n' \"$id\" ;;\n",
    "    *session/resume*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-res-1\"}}\\n' \"$id\" ;;\n",
    "    *session/load*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-load-1\"}}\\n' \"$id\" ;;\n",
    "    *session/set_config_option*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"configOptions\":[]}}\\n' \"$id\" ;;\n",
    "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
    "  esac\n",
    "done\n",
);

#[test]
fn sandbox_options_and_agent_catalog_and_prompt_blocks() {
    let mut presets = BTreeMap::new();
    assert!(sandbox_options_from_presets(&presets).is_empty());
    presets.insert(
        "local".into(),
        SandboxConfig {
            driver: crate::sandbox::SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            description: Some("local".into()),
            ..Default::default()
        },
    );
    let opts = sandbox_options_from_presets(&presets);
    assert_eq!(opts.len(), 2);
    assert!(opts[0].name.is_none());
    assert_eq!(opts[1].name.as_deref(), Some("local"));

    let mut agent_presets = BTreeMap::new();
    agent_presets.insert(
        "opencode".into(),
        AgentPreset::podman(
            "ghcr.io/anomalyco/opencode:latest",
            "opencode",
            vec!["acp".into()],
        ),
    );
    let catalog_opts =
        agent_options_from_catalog(&agent_presets, &AgentBuildConfig::default(), None);
    assert!(!catalog_opts.is_empty());

    let (repo_dir, repo) =
        crate::test_support::init_git_repo_ctx(&[("src/main.rs", "fn main() {}\n")]);
    let (_tmp, _store, mut app, _mgr) = setup_runner_harness();
    app.repo = repo.clone();

    let caps = PromptCapabilities {
        image: true,
        audio: false,
        embedded_context: true,
    };
    assert!(build_attachment_from_path(&repo, "missing.txt", &caps).is_err());
    assert!(build_attachment_from_path(&repo, "src/main.rs", &caps).is_ok());

    // @mentions always emit MCP repo_read guidance rather than host file:// links.
    let (blocks, _dropped) = build_prompt_blocks_for_submit(
        &mut app,
        "look at @src/main.rs",
        "look at @src/main.rs".into(),
        &caps,
    );
    assert_eq!(blocks.len(), 1);
    let _ = repo_dir;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_chat_actions_cover_new_attach_continue_fork_rebuild_mode_model_and_config() {
    let (repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig {
        delete_agent_session_on_exit: false,
        ..Default::default()
    };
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

    let (client, init) =
        attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, MOCK_FULL_SCRIPT).await;
    app.repo = repo.clone();

    // 1. start_new_chat_session creates a deferred session.
    start_new_chat_session(repo.clone(), &mut app, &mut mgr, &mut logger, env).await;
    assert_eq!(app.session_id, "acp-new-1");
    let sid = app.devacp_session_id.clone().unwrap();
    app.items.push(ChatItem::user("hello".into()));
    crate::tui::runner::events::flush_unlogged_items(&mut app, &mut logger);

    // 2. switch_mode, apply_model_selection, apply_generic_config_option.
    switch_mode(&mut app, &client, "plan".into(), "Plan", &mut logger).await;
    apply_model_selection(&mut app, &client, "m2".into(), &mut logger).await;
    apply_generic_config_option(
        &mut app,
        &client,
        "custom_flag".into(),
        ConfigOptionValue::Bool(true),
        &mut logger,
    )
    .await;

    // 3. fork_session_and_attach + open_existing_session (live fast path + resume).
    fork_session_and_attach(&sid, None, &mut app, &mut mgr, &mut logger, env)
        .await
        .unwrap();
    let fork_id = app.devacp_session_id.clone().unwrap();
    open_existing_session(&fork_id, &mut app, &mut mgr, &mut logger, env).await;
    let loaded = store.load_session(&sid).unwrap();
    run_pending_chat_action(
        PendingChatAction::AttachExisting {
            loaded: Box::new(loaded),
        },
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;

    // 4. ContinueCurrentSession with handoff.
    run_pending_chat_action(
        PendingChatAction::ContinueCurrentSession(Box::new(
            crate::tui::runner::ContinueSessionParams {
                was_persisted: true,
                deferred_tags: vec!["t1".into()],
                handoff_from_agent: Some("prev-agent".into()),
                restore_mode: None,
                restore_model: None,
                resume_acp_session_id: None,
                auto_send_prompt: None,
            },
        )),
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;

    // 5. rebuild_acp_session_for_context.
    rebuild_acp_session_for_context(&mut app, &mut mgr, &store, &sess_cfg)
        .await
        .unwrap();

    // 6. close_or_delete_acp_session both delete & close paths.
    assert!(close_or_delete_acp_session(&client, &init, "acp-new-1", true).await);
    assert!(!close_or_delete_acp_session(&client, &init, "acp-new-1", false).await);

    // 7. drain_attach_meta_updates helper.
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::CurrentModeUpdate {
            current_mode_id: "plan".into(),
        },
    })
    .unwrap();
    assert_eq!(drain_attach_meta_updates(&mut rx, "s1").events.len(), 1);

    let init_min = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities {
            session: SessionCapabilities::default(),
            ..Default::default()
        },
        auth_methods: Vec::new(),
    };
    assert!(!close_or_delete_acp_session(&client, &init_min, "s1", true).await);

    // Shutdown cleanly.
    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
    let _ = repo_dir;
}

#[cfg(unix)]
#[tokio::test]
async fn open_existing_session_handles_missing_repo_read_only_and_load_fallback() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "")]);
    let (_tmp, store, mut app, mut mgr) = setup_runner_harness();
    let sess_cfg = SessionsConfig {
        delete_agent_session_on_exit: false,
        ..Default::default()
    };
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

    // Missing repo directory opens read-only.
    let missing_id = "1700000000-miss0001";
    let mut ml = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: missing_id.into(),
            parent_session_id: None,
            repo_root: "/nonexistent/devacp-missing-repo".into(),
            repo_name: "gone".into(),
            git_branch: "main".into(),
            agent: "missing-agent".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-gone".into(),
            title: "Gone".into(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    ml.append(&SessionRecord::UserMessage {
        ts: 1_700_000_001,
        text: "archived".into(),
    })
    .unwrap();
    open_existing_session(missing_id, &mut app, &mut mgr, &mut logger, env).await;
    assert!(app.read_only);
    assert!(
        fork_session_and_attach(missing_id, None, &mut app, &mut mgr, &mut logger, env)
            .await
            .is_err()
    );

    // Load-only fallback (no resume capability) + error fallback to session/new.
    let load_script = concat!(
        "while IFS= read -r line; do\n",
        "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
        "  case \"$line\" in\n",
        "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"loadSession\":true}}}\\n' \"$id\" ;;\n",
        "    *session/load*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-loaded\"}}\\n' \"$id\" ;;\n",
        "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"sessionId\":\"acp-fresh\"}}\\n' \"$id\" ;;\n",
        "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
        "  esac\n",
        "done\n",
    );
    attach_mock_acp_runtime(_tmp.path(), repo.clone(), &mut mgr, load_script).await;
    let sid = "1700000000-load0001";
    let mut sl = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: sid.into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: "demo".into(),
            git_branch: "master".into(),
            agent: "opencode".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-prev".into(),
            title: String::new(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    sl.append(&SessionRecord::UserMessage {
        ts: 1_700_000_001,
        text: "hi".into(),
    })
    .unwrap();
    open_existing_session(sid, &mut app, &mut mgr, &mut logger, env).await;
    assert_eq!(app.session_id, "acp-loaded");
    mgr.close_active_session_and_shutdown(&mut app, &mut logger, false)
        .await;
}

#[test]
fn pick_fallback_error_and_handle_session_create_error_cover_branches() {
    let (_tmp, _store, mut app, _mgr) = setup_runner_harness();
    let not_found = anyhow::Error::new(crate::acp::types::JsonRpcError {
        code: -32601,
        message: "not found".into(),
        data: None,
    });
    let other = anyhow!("real failure");
    assert!(
        pick_fallback_error(not_found, other)
            .to_string()
            .contains("real failure")
    );
    assert!(
        pick_fallback_error(anyhow!("primary"), anyhow!("secondary"))
            .to_string()
            .contains("primary")
    );

    let mut slot = None;
    let auth_err = anyhow::Error::new(crate::acp::types::JsonRpcError {
        code: -32000,
        message: "auth required".into(),
        data: None,
    });
    let methods = vec![AuthMethod {
        id: "oauth".into(),
        name: "OAuth".into(),
        description: None,
        kind: crate::acp::types::AuthMethodKind::Agent,
    }];
    handle_session_create_error(
        &auth_err,
        &methods,
        false,
        PendingChatAction::NewSession {
            parent_session_id: None,
            replay_context: None,
            title: String::new(),
        },
        &mut app,
        &mut slot,
    );
    assert!(slot.is_some());
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::AuthDialog { .. })
    ));

    slot = None;
    handle_session_create_error(
        &anyhow!("boom"),
        &methods,
        false,
        PendingChatAction::NewSession {
            parent_session_id: None,
            replay_context: None,
            title: String::new(),
        },
        &mut app,
        &mut slot,
    );
    assert!(slot.is_none());
}

#[test]
fn drain_attach_meta_updates_preserves_non_replay_events_and_filters_replay() {
    use crate::acp::elicitation::{ElicitationMode, ElicitationOutcome, ElicitationRequest};
    use crate::acp::types::{
        NoticeSeverity, PermissionOutcome, PermissionRequest, PermissionToolCall, PlanContent,
        PlanUpdate, QuotaExceededInfo, SessionUpdate,
    };

    let (_tmp, _store, mut app, _mgr) = setup_runner_harness();
    app.session_id = "s1".into();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);

    // Replay update for target session: dropped.
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::AgentMessageChunk("replayed".into()),
    })
    .unwrap();
    // Metadata update for a foreign session: dropped.
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("other".into()),
        update: SessionUpdate::CurrentModeUpdate {
            current_mode_id: "wrong".into(),
        },
    })
    .unwrap();
    // Non-replay SessionUpdates for target session: kept.
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::CurrentModeUpdate {
            current_mode_id: "plan".into(),
        },
    })
    .unwrap();
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::PlanUpdate(PlanUpdate {
            plan_id: "p1".into(),
            content: PlanContent::Items {
                entries: vec![crate::acp::types::PlanEntry {
                    content: "step 1".into(),
                    status: Some("in_progress".into()),
                    priority: None,
                }],
            },
        }),
    })
    .unwrap();
    tx.try_send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::SessionNotice {
            title: "note".into(),
            severity: NoticeSeverity::Info,
            description: None,
        },
    })
    .unwrap();
    // Non-SessionUpdate ACP events: kept.
    let (perm_tx, mut perm_rx) = tokio::sync::oneshot::channel::<PermissionOutcome>();
    tx.try_send(AcpEvent::PermissionRequest {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: Some("tc1".into()),
                title: Some("run".into()),
                ..Default::default()
            },
            options: Vec::new(),
        },
        reply: perm_tx,
    })
    .unwrap();
    let (elicit_tx, _elicit_rx) = tokio::sync::oneshot::channel::<ElicitationOutcome>();
    tx.try_send(AcpEvent::ElicitationRequest {
        req: ElicitationRequest {
            session_id: Some("s1".into()),
            tool_call_id: None,
            request_id: None,
            message: "need input".into(),
            mode: ElicitationMode::Url {
                elicitation_id: "e1".into(),
                url: "https://example.com".into(),
                host_display: "example.com".into(),
            },
        },
        reply: elicit_tx,
    })
    .unwrap();
    tx.try_send(AcpEvent::QuotaExceeded(QuotaExceededInfo {
        message: "limit hit".into(),
        pool_id: None,
        meter_id: None,
        resets_at: None,
    }))
    .unwrap();
    tx.try_send(AcpEvent::StderrLine("warn line".into()))
        .unwrap();
    tx.try_send(AcpEvent::AgentExited {
        reason: Some("crashed".into()),
    })
    .unwrap();

    let drained = drain_attach_meta_updates(&mut rx, "s1");
    assert_eq!(drained.events.len(), 8);

    let exited = apply_drained_attach_meta(&mut app, drained);
    assert_eq!(exited, Some(Some("crashed".into())));
    assert_eq!(app.current_mode, "plan");
    assert_eq!(app.plans.len(), 1);
    assert!(app.quota_exceeded.is_some());
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::Permission { is_acp: true, .. })
    ));
    assert!(perm_rx.try_recv().is_err());
    assert!(!app.pending_acp_elicitations.is_empty());
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(msg) if msg.contains("note")
    )));
    assert!(app.items.iter().all(|i| !matches!(
        i,
        ChatItem::AssistantMessage { text, .. } if text.contains("replayed")
    )));
}

const MOCK_OLLAMA_CONNECT_FAIL_SCRIPT: &str = concat!(
    "while IFS= read -r line; do\n",
    "  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
    "  case \"$line\" in\n",
    "    *initialize*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}\\n' \"$id\" ;;\n",
    "    *session/new*) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32603,\"message\":\"Failed to connect to Ollama at http://127.0.0.1:11434/api/tags\"}}\\n' \"$id\" ;;\n",
    "    *) printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\" ;;\n",
    "  esac\n",
    "done\n",
);

fn make_saved_session_for_repo(store: &SessionStore, repo: &RepoContext, id: &str, agent: &str) {
    let mut sl = SessionLogger::create_new(
        store,
        &CreateSessionParams {
            id: id.into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: repo.repo_name(),
            git_branch: repo.branch.clone().unwrap_or_default(),
            agent: agent.into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-old".into(),
            title: "Prev".into(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    sl.append(&SessionRecord::UserMessage {
        ts: 1_700_000_001,
        text: "hello".into(),
    })
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn attach_existing_ollama_failure_then_new_chat_opens_agent_picker() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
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

    attach_mock_acp_runtime(
        _tmp.path(),
        repo.clone(),
        &mut mgr,
        MOCK_OLLAMA_CONNECT_FAIL_SCRIPT,
    )
    .await;
    app.repo = repo.clone();
    mgr.agent_label = "ollama-native".into();
    if let RuntimeState::Ready(rt) = &mut mgr.state {
        rt.agent_label = "ollama-native".into();
    }
    let sid = "1700000000-ollama01";
    make_saved_session_for_repo(&store, &repo, sid, "ollama-native");
    let loaded = store.load_session(sid).unwrap();

    run_pending_chat_action(
        PendingChatAction::AttachExisting {
            loaded: Box::new(loaded),
        },
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;

    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m.contains("Failed to create ACP session:") && m.contains("127.0.0.1:11434")
    )));
    assert!(matches!(mgr.state, RuntimeState::Error { .. }));
    assert!(!mgr.has_active_agent());
    assert!(app.agent_status.starts_with("error:"));
    assert!(mgr.active_preset().is_some());

    // Starting a new chat after the failed Ollama session clears the old chat,
    // resets the active agent, and opens the agent picker.
    app.view = crate::tui::index::AppView::Index;
    start_new_chat_session(repo.clone(), &mut app, &mut mgr, &mut logger, env).await;
    assert_eq!(app.view, AppView::Chat);
    assert!(app.devacp_session_id.is_none());
    assert!(mgr.active_preset().is_none());
    assert!(app.agent_label.is_empty());
    assert_eq!(app.agent_status, "select agent");
    assert_eq!(
        mgr.pending_start_repo.as_ref().map(|r| &r.root),
        Some(&repo.root)
    );
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::NewSession { .. })
    ));
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::AgentPicker { .. })
    ));
    assert!(app.agent_probe_requested);
    assert_eq!(app.items.len(), 1);
    assert!(matches!(
        app.items.first(),
        Some(ChatItem::SystemNotice(m)) if m == "Select an ACP agent to start..."
    ));
}

#[tokio::test]
async fn start_new_chat_session_without_active_agent_opens_chat_and_picker() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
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

    mgr.clear_active_agent();
    app.view = crate::tui::index::AppView::Index;
    app.items.push(ChatItem::user("stale message".into()));
    app.devacp_session_id = Some("1700000000-stale001".into());

    start_new_chat_session(repo.clone(), &mut app, &mut mgr, &mut logger, env).await;

    assert_eq!(app.view, AppView::Chat);
    assert!(app.devacp_session_id.is_none());
    assert!(mgr.active_preset().is_none());
    assert!(app.agent_label.is_empty());
    assert_eq!(app.agent_status, "select agent");
    assert_eq!(
        mgr.pending_start_repo.as_ref().map(|r| &r.root),
        Some(&repo.root)
    );
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::NewSession { .. })
    ));
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::AgentPicker { .. })
    ));
    assert!(app.agent_probe_requested);
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m == "Select an ACP agent to start..."
    )));
    assert!(app.items.iter().all(|i| !matches!(
        i,
        ChatItem::UserMessage { text, .. } if text == "stale message"
    )));
}

#[cfg(unix)]
#[tokio::test]
async fn start_new_chat_session_ready_session_new_failure_clears_chat_and_opens_picker() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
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

    attach_mock_acp_runtime(
        _tmp.path(),
        repo.clone(),
        &mut mgr,
        MOCK_OLLAMA_CONNECT_FAIL_SCRIPT,
    )
    .await;
    app.repo = repo.clone();
    app.items.push(ChatItem::user("old chat".into()));
    app.devacp_session_id = Some("1700000000-oldchat1".into());

    start_new_chat_session(repo.clone(), &mut app, &mut mgr, &mut logger, env).await;

    assert_eq!(app.view, AppView::Chat);
    assert!(app.devacp_session_id.is_none());
    assert!(matches!(mgr.state, RuntimeState::Idle));
    assert!(mgr.active_preset().is_none());
    assert!(app.agent_label.is_empty());
    assert_eq!(app.agent_status, "select agent");
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::NewSession { .. })
    ));
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::AgentPicker { .. })
    ));
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m.contains("Failed to create ACP session:")
    )));
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m == "Select an ACP agent to start..."
    )));
    assert!(app.items.iter().all(|i| !matches!(
        i,
        ChatItem::UserMessage { text, .. } if text == "old chat"
    )));
}

#[cfg(unix)]
#[tokio::test]
async fn continue_current_session_non_auth_failure_errors_and_restores_prompt() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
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

    attach_mock_acp_runtime(
        _tmp.path(),
        repo.clone(),
        &mut mgr,
        MOCK_OLLAMA_CONNECT_FAIL_SCRIPT,
    )
    .await;
    app.repo = repo;
    app.input.clear();

    run_pending_chat_action(
        PendingChatAction::ContinueCurrentSession(Box::new(
            crate::tui::runner::ContinueSessionParams {
                was_persisted: false,
                deferred_tags: Vec::new(),
                handoff_from_agent: None,
                restore_mode: None,
                restore_model: None,
                resume_acp_session_id: None,
                auto_send_prompt: Some("retry me".into()),
            },
        )),
        &mut app,
        &mut mgr,
        &mut logger,
        env,
    )
    .await;

    assert!(matches!(mgr.state, RuntimeState::Error { .. }));
    assert!(app.agent_status.starts_with("error:"));
    assert_eq!(app.input, "retry me");
}

#[tokio::test]
async fn open_existing_session_missing_agent_without_active_agent_opens_picker() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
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

    mgr.clear_active_agent();
    let sid = "1700000000-missag01";
    make_saved_session_for_repo(&store, &repo, sid, "deleted-agent");

    open_existing_session(sid, &mut app, &mut mgr, &mut logger, env).await;

    assert_eq!(app.view, AppView::Chat);
    assert_eq!(app.devacp_session_id.as_deref(), Some(sid));
    assert_eq!(app.agent_status, "select agent");
    assert!(matches!(
        mgr.pending_action,
        Some(PendingChatAction::AttachExisting { .. })
    ));
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::AgentPicker { .. })
    ));
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m.contains("select an agent to continue.")
    )));
    assert!(app.items.iter().any(|i| matches!(
        i,
        ChatItem::SystemNotice(m) if m == "Select an ACP agent to start..."
    )));
}
