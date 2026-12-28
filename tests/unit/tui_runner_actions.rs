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
            driver: crate::sandbox::SandboxDriverKind::Local,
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
        AgentPreset::host("opencode", vec!["acp".into()]),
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
    assert!(build_attachment_from_path(&repo, "missing.txt", &caps, AgentRuntime::Host).is_err());
    assert!(build_attachment_from_path(&repo, "src/main.rs", &caps, AgentRuntime::Host).is_ok());
    assert!(build_attachment_from_path(&repo, "src/main.rs", &caps, AgentRuntime::Podman).is_ok());

    // Host runtime emits resource_link for @mentions; Podman emits MCP guidance.
    let (blocks_host, _dropped) = build_prompt_blocks_for_submit(
        &mut app,
        "look at @src/main.rs",
        "look at @src/main.rs".into(),
        AgentRuntime::Host,
        &caps,
    );
    assert!(!blocks_host.is_empty());

    let (blocks_podman, _) = build_prompt_blocks_for_submit(
        &mut app,
        "look at @src/main.rs",
        "look at @src/main.rs".into(),
        AgentRuntime::Podman,
        &caps,
    );
    assert_eq!(blocks_podman.len(), 1);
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
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(AcpEvent::SessionUpdate {
        session_id: Some("s1".into()),
        update: SessionUpdate::CurrentModeUpdate {
            current_mode_id: "plan".into(),
        },
    })
    .unwrap();
    assert_eq!(
        drain_attach_meta_updates(&mut rx, "s1")
            .session_updates
            .len(),
        1
    );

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
