// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::SessionsConfig;
use crate::refs::{RefRepoConfig, RefRepoRegistry};
use crate::sandbox::{SandboxConfig, SandboxDriverKind};
use crate::sessions::LoadedSession;
use crate::test_support::setup_runner_harness;

#[tokio::test]
async fn runtime_manager_status_project_apply_hot_swap_and_boot_error() {
    let (repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("README.md", "hi\n")]);
    let (ref_dir, _ref_repo) = crate::test_support::init_git_repo_ctx(&[("ref.h", "")]);
    let (_tmp, _store, mut app, mut mgr) = setup_runner_harness();

    let err = RuntimeBootError::from_error(anyhow::anyhow!("\x1b[31mline 1\x1b[0m\nline 2"));
    assert_eq!(err.summary, "line 1");
    assert!(err.details.contains("line 2"));

    assert_eq!(
        mgr.effective_message_format(&mgr.active_preset().unwrap().clone()),
        MessageFormat::Markdown
    );
    assert!(!mgr.mcp_access_is_edit());
    assert!(mgr.current_runtime_repo_root().is_none());
    assert!(!mgr.ready_for(&repo.root));
    assert!(!mgr.connecting_for(&repo.root));
    assert!(mgr.ready_client().is_none());
    assert!(mgr.active_mcp_policy().is_none());
    assert!(mgr.isolated_workspace_hint().is_none());
    mgr.finish_active_turn_checkpoint().await;
    assert!(mgr.rollback_latest_checkpoint(false).await.is_err());

    // retry_sandbox_start returns false when Idle.
    assert!(!mgr.retry_sandbox_start("local", &mut app).await);

    // apply_project_for_repo populates sandbox and refs and syncs cockpit status.
    mgr.project_defaults.sandboxes.insert(
        "local".into(),
        SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            description: Some("local".into()),
            ..Default::default()
        },
    );
    mgr.project_defaults.default_sandbox = Some("local".into());
    mgr.project_defaults.base_refs.insert(
        "docs".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: Some("Reference docs".into()),
            mount_in_sandbox: true,
        },
    );
    mgr.apply_project_for_repo(&repo, &mut app).await;
    assert_eq!(app.sandbox_name.as_deref(), Some("local"));
    assert_eq!(app.refs_count, 1);
    assert_eq!(app.ref_options.len(), 1);
    assert_eq!(app.ref_options[0].mount.as_deref(), Some("/refs/docs"));

    // hot_swap_sandbox clears sandbox when Idle.
    mgr.hot_swap_sandbox(None, &mut app).await;
    assert!(app.sandbox_name.is_none());

    // populate_app_from_loaded transfers session fields.
    let loaded = LoadedSession {
        id: "1700000000-rt111111".into(),
        parent_session_id: Some("1700000000-parent00".into()),
        repo_root: repo_dir.path().to_string_lossy().into_owned(),
        title: "Saved".into(),
        last_agent: Some("opencode".into()),
        last_model: Some("m1".into()),
        last_mode: Some("build".into()),
        last_sandbox: None,
        last_acp_session_id: Some("acp-old".into()),
        agent_session_deleted: false,
        fork_from_seq: None,
        items: vec![crate::tui::app::ChatItem::user("hi".into())],
        plans: Vec::new(),
        replay_turns: Vec::new(),
    };
    populate_app_from_loaded(&mut app, &loaded);
    assert_eq!(
        app.devacp_session_id.as_deref(),
        Some("1700000000-rt111111")
    );
    assert_eq!(app.session_title.as_deref(), Some("Saved"));
    assert_eq!(app.items.len(), 1);

    // boot_repo_runtime with a failing mock script returns RuntimeBootError cleanly.
    let fail_script = _tmp.path().join("boot-fail.sh");
    std::fs::write(&fail_script, "echo 'bad boot' >&2\nexit 1\n").unwrap();
    let mut preset =
        AgentPreset::ollama_cmd("/bin/sh", vec![fail_script.to_string_lossy().into_owned()]);
    preset.env.clear();
    let (err_tx, _err_rx) = mpsc::unbounded_channel();
    let res = boot_repo_runtime(RepoBootParams {
        repo: repo.clone(),
        agent_label: "fail".into(),
        preset,
        mcp_opts: mgr.mcp_opts.clone(),
        tool_ctx: McpToolContext {
            refs: Arc::new(RefRepoRegistry::default()),
            ..Default::default()
        },
        sandbox_cfg: None,
        skills_dir: None,
        sandbox_allow_commands: Vec::new(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sandbox_err_tx: err_tx,
        config_path: None,
        preserved: None,
        cancel_rx: watch::channel(false).1,
    })
    .await;
    assert!(res.is_err());

    let mut logger = None;
    let sess_cfg = SessionsConfig::default();
    mgr.close_active_session_and_shutdown(
        &mut app,
        &mut logger,
        sess_cfg.delete_agent_session_on_exit,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn boot_repo_runtime_succeeds_with_mock_agent_and_preserves_infra_on_switch() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("lib.rs", "fn f() {}\n")]);
    let (_tmp, _store, mut app, mut mgr) = setup_runner_harness();
    let ok_script = _tmp.path().join("boot-ok.sh");
    std::fs::write(
        &ok_script,
        concat!(
            "IFS= read -r _req\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    )
    .unwrap();
    let preset = AgentPreset::ollama_cmd("/bin/sh", vec![ok_script.to_string_lossy().into_owned()]);
    let (err_tx, _err_rx) = mpsc::unbounded_channel();
    let sb_cfg = (
        "local".into(),
        Arc::new(SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        }),
    );
    let rt = boot_repo_runtime(RepoBootParams {
        repo: repo.clone(),
        agent_label: "mock".into(),
        preset,
        mcp_opts: mgr.mcp_opts.clone(),
        tool_ctx: McpToolContext {
            refs: Arc::new(RefRepoRegistry::default()),
            ..Default::default()
        },
        sandbox_cfg: Some(sb_cfg.clone()),
        skills_dir: None,
        sandbox_allow_commands: Vec::new(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sandbox_err_tx: err_tx,
        config_path: None,
        preserved: None,
        cancel_rx: watch::channel(false).1,
    })
    .await
    .unwrap();
    mgr.agent_label = "mock".into();
    mgr.sandbox_cfg = Some(sb_cfg);
    mgr.state = RuntimeState::Ready(Box::new(rt));
    assert!(mgr.ready_for(&repo.root));
    assert!(mgr.ready_client().is_some());
    assert!(mgr.active_mcp_policy().is_some());
    assert!(mgr.isolated_workspace_hint().is_none());
    mgr.sync_cockpit_status(&mut app).await;
    assert!(mgr.retry_sandbox_start("local", &mut app).await);
    assert!(!mgr.retry_sandbox_start("other", &mut app).await);

    let mut logger = None;
    let preserved = mgr
        .take_preserved_infra_closing_agent(&repo.root, &mut app, &mut logger, false)
        .await;
    assert!(preserved.is_some());
}

#[tokio::test]
async fn apply_project_for_repo_and_ensure_repo_connected_cover_branches() {
    let (_tmp, _store, mut app, mut mgr) = setup_runner_harness();
    let (repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[]);

    // ensure_repo_connected without preset sets pending_start_repo.
    mgr.preset = None;
    let mut logger = None;
    mgr.ensure_repo_connected(repo.clone(), &mut app, &mut logger, false)
        .await;
    assert!(mgr.pending_start_repo.is_some());
    assert_eq!(app.agent_status, "select agent");

    // apply_project_for_repo with invalid project sandbox & ref triggers fallback notices.
    mgr.project_defaults.sandboxes.insert(
        "local".into(),
        crate::sandbox::SandboxConfig {
            driver: crate::sandbox::SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        },
    );
    mgr.project_defaults.projects.insert(
        "proj".into(),
        crate::config::ProjectConfig {
            path: repo_dir.path().to_path_buf(),
            default_agent: None,
            mcp_access: None,
            message_format: None,
            sandbox: Some("no-such-sandbox".into()),
            sandbox_shell: None,
            commit_changes: None,
            prepare_timeout_sec: None,
            sandbox_prepare: Vec::new(),
            refs: BTreeMap::from([(
                "badref".into(),
                crate::refs::RefRepoConfig {
                    path: repo_dir.path().join("does-not-exist-ref"),
                    description: None,
                    mount_in_sandbox: false,
                },
            )]),
            sandbox_allow_commands: Vec::new(),
            skills_dir: None,
        },
    );
    app.view = crate::tui::index::AppView::Chat;
    mgr.apply_project_for_repo(&repo, &mut app).await;
    assert!(
        app.items.iter().any(
            |i| matches!(i, crate::tui::app::ChatItem::SystemNotice(m) if m.contains("sandbox"))
        )
    );
    assert!(app.items.iter().any(
        |i| matches!(i, crate::tui::app::ChatItem::SystemNotice(m) if m.contains("reference"))
    ));
    assert!(
        mgr.take_preserved_infra_closing_agent(&repo.root, &mut app, &mut logger, false)
            .await
            .is_none()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn boot_repo_runtime_cancels_hung_initialize_and_drains_cleanup() {
    let (_repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[]);
    let (_tmp, _store, _app, mut mgr) = setup_runner_harness();
    let hang_script = _tmp.path().join("boot-hang.sh");
    std::fs::write(&hang_script, "IFS= read -r _req\nsleep 30\n").unwrap();
    let preset =
        AgentPreset::ollama_cmd("/bin/sh", vec![hang_script.to_string_lossy().into_owned()]);
    let (err_tx, _err_rx) = mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = watch::channel(false);

    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = cancel_tx.send(true);
    });

    let started = std::time::Instant::now();
    let res = boot_repo_runtime(RepoBootParams {
        repo: repo.clone(),
        agent_label: "hang".into(),
        preset,
        mcp_opts: mgr.mcp_opts.clone(),
        tool_ctx: McpToolContext {
            refs: Arc::new(RefRepoRegistry::default()),
            ..Default::default()
        },
        sandbox_cfg: None,
        skills_dir: None,
        sandbox_allow_commands: Vec::new(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sandbox_err_tx: err_tx,
        config_path: None,
        preserved: None,
        cancel_rx,
    })
    .await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "cancel took too long: {:?}",
        started.elapsed()
    );
    let err = res.err().expect("cancelled boot must return Err");
    assert!(
        err.summary.contains("cancelled"),
        "unexpected error summary: {}",
        err.summary
    );

    // Also verify spawn_runtime_cleanup + drain_background_shutdowns completes cleanly.
    let ok_script = _tmp.path().join("boot-stale.sh");
    std::fs::write(
        &ok_script,
        concat!(
            "IFS= read -r _req\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    )
    .unwrap();
    let ok_preset =
        AgentPreset::ollama_cmd("/bin/sh", vec![ok_script.to_string_lossy().into_owned()]);
    let (err_tx2, _err_rx2) = mpsc::unbounded_channel();
    let (_cancel_tx2, cancel_rx2) = watch::channel(false);
    let stale_rt = boot_repo_runtime(RepoBootParams {
        repo,
        agent_label: "stale".into(),
        preset: ok_preset,
        mcp_opts: mgr.mcp_opts.clone(),
        tool_ctx: McpToolContext {
            refs: Arc::new(RefRepoRegistry::default()),
            ..Default::default()
        },
        sandbox_cfg: None,
        skills_dir: None,
        sandbox_allow_commands: Vec::new(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sandbox_err_tx: err_tx2,
        config_path: None,
        preserved: None,
        cancel_rx: cancel_rx2,
    })
    .await
    .unwrap();
    mgr.spawn_runtime_cleanup(stale_rt);
    mgr.drain_background_shutdowns().await;
}

#[test]
fn auth_attempt_generation_ids_reject_stale_and_cancelled_attempts() {
    let (_tmp, _store, _app, mut mgr) = crate::test_support::setup_runner_harness();

    assert!(!mgr.take_matching_auth_attempt(1));

    let first = mgr.next_auth_attempt_id();
    let second = mgr.next_auth_attempt_id();
    assert_ne!(first, second);
    assert!(!mgr.take_matching_auth_attempt(first));
    assert!(mgr.take_matching_auth_attempt(second));
    assert!(!mgr.take_matching_auth_attempt(second));

    let third = mgr.next_auth_attempt_id();
    mgr.cancel_active_auth_attempt();
    assert!(!mgr.take_matching_auth_attempt(third));
}
