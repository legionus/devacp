// SPDX-License-Identifier: GPL-2.0-or-later

use super::actions::{
    agent_options_from_presets, apply_agent_selection, build_agent_catalog,
    sandbox_options_from_presets,
};
use super::events::{switch_agent_preset, switch_sandbox_preset};
use super::runtime::{
    ProjectRuntimeDefaults, RuntimeBootMsg, RuntimeManager, RuntimeManagerConfig,
    SavedAgentResolution, resolve_saved_session_agent,
};
use super::{
    InitialSessionDefaults, ResumeTarget, TuiMcpOptions, TuiStartMode, resolve_tui_start_mode,
};
use crate::config::{
    AgentPreset, AgentRuntime, McpAccessMode, McpTransportMode, MemoryConfig, MessageFormat,
    SessionsConfig,
};
use crate::mcp::tools::McpStoreContext;
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sessions::{SessionLogger, SessionStore};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::tui::app::{AppState, ChatItem};
use crate::tui::index::AppView;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;

const EMPTY_INITIAL_DEFAULTS: InitialSessionDefaults = InitialSessionDefaults {
    cli_mode: None,
    defaults_agent: None,
    saved_mode: None,
    saved_model: None,
};

fn test_presets() -> HashMap<String, AgentPreset> {
    let mut map = HashMap::new();
    let mut agy = AgentPreset::podman("localhost/agy:latest", "agy", vec!["acp".into()]);
    agy.message_format = Some(MessageFormat::Raw);
    map.insert("agy".into(), agy);
    map.insert(
        "opencode".into(),
        AgentPreset::podman(
            "ghcr.io/anomalyco/opencode:latest",
            "opencode",
            vec!["acp".into()],
        ),
    );
    map
}

fn test_runtime_and_app(
    default_format: MessageFormat,
) -> (
    tempfile::TempDir,
    SessionStore,
    AppState,
    RuntimeManager,
    Option<SessionLogger>,
    mpsc::Receiver<RuntimeBootMsg>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("sessions.db");
    let store = SessionStore::open(db_path).unwrap();

    let raw_presets = test_presets();
    let active_preset = raw_presets["opencode"].clone();
    let catalog = build_agent_catalog(raw_presets, Some(("opencode", &active_preset)));

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    app.message_format = default_format;
    app.available_agents = agent_options_from_presets(&catalog);

    let (boot_tx, boot_rx) = mpsc::channel(64);
    let (pipe_tx, _pipe_rx) = mpsc::channel(64);
    let (sandbox_err_tx, _sandbox_err_rx) = mpsc::channel(64);
    let store_ctx = Some(McpStoreContext::with_agent_label(
        store.clone(),
        true,
        MemoryConfig::default(),
        "opencode",
    ));
    let runtime_mgr = RuntimeManager::new(RuntimeManagerConfig {
        agent_label: "opencode".into(),
        preset: Some(active_preset),
        presets: catalog,
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sourced_globs: Vec::new(),
        default_message_format: default_format,
        clipboard_command: None,
        mcp_opts: TuiMcpOptions {
            enabled: false,
            transport: McpTransportMode::Auto,
            access: McpAccessMode::ReadOnly,
            bind: "127.0.0.1:0".into(),
            advertise_url: None,
            isolate_image: None,
            loop_guard: crate::loop_guard::LoopGuardConfig::default(),
        },
        store_ctx,
        refs: Arc::new(RefRepoRegistry::default()),
        skills: Arc::new(crate::skills::SkillRegistry::default()),
        sandbox_cfg: None,
        project_defaults: ProjectRuntimeDefaults {
            base_sandbox_allow_commands: Vec::new(),
            ..Default::default()
        },
        config_path: None,
        boot_tx,
        pipe_tx,
        sandbox_err_tx,
    });

    (tmp, store, app, runtime_mgr, None, boot_rx)
}

#[test]
fn builds_sorted_catalog_including_adhoc_agent() {
    let mut adhoc = AgentPreset::podman(
        "localhost/custom-acp:latest",
        "/usr/local/bin/custom-acp",
        vec!["--stdio".into()],
    );
    adhoc.message_format = Some(MessageFormat::Raw);
    let catalog = build_agent_catalog(test_presets(), Some(("custom-acp", &adhoc)));
    let names: Vec<&str> = catalog.keys().map(String::as_str).collect();
    assert_eq!(names, vec!["agy", "custom-acp", "opencode"]);
    assert_eq!(catalog["custom-acp"].command, "/usr/local/bin/custom-acp");

    let opts = agent_options_from_presets(&catalog);
    assert_eq!(opts.len(), 3);
    assert_eq!(opts[0].name, "agy");
    assert_eq!(opts[0].runtime, AgentRuntime::Podman);
    assert_eq!(opts[0].command_summary, "agy acp");
    assert_eq!(opts[1].command_summary, "/usr/local/bin/custom-acp --stdio");
}

#[test]
fn agent_options_from_presets_sorts_by_runtime_then_name() {
    use std::collections::BTreeMap;

    let mut presets = BTreeMap::new();
    presets.insert(
        "zeta".to_string(),
        AgentPreset::ollama_cmd("zeta", vec!["acp".into()]),
    );
    presets.insert(
        "alpha-ssh".to_string(),
        AgentPreset::ssh("dev-box", "agy", vec!["acp".into()]),
    );
    presets.insert(
        "beta-podman".to_string(),
        AgentPreset::podman("localhost/agy:latest", "agy", vec!["acp".into()]),
    );
    presets.insert(
        "alpha-podman".to_string(),
        AgentPreset::podman("localhost/claude:latest", "claude", vec!["acp".into()]),
    );
    presets.insert(
        "agy".to_string(),
        AgentPreset::ollama_cmd("agy", vec!["acp".into()]),
    );

    let opts = agent_options_from_presets(&presets);
    let summary: Vec<(&str, AgentRuntime)> =
        opts.iter().map(|o| (o.name.as_str(), o.runtime)).collect();
    assert_eq!(
        summary,
        vec![
            ("alpha-podman", AgentRuntime::Podman),
            ("beta-podman", AgentRuntime::Podman),
            ("alpha-ssh", AgentRuntime::Ssh),
            ("agy", AgentRuntime::Ollama),
            ("zeta", AgentRuntime::Ollama),
        ]
    );
}

#[test]
fn resolves_saved_session_agent_cases() {
    let adhoc = test_presets()["opencode"].clone();
    let catalog = build_agent_catalog(test_presets(), Some(("opencode", &adhoc)));

    assert_eq!(
        resolve_saved_session_agent(None, "opencode", &catalog),
        SavedAgentResolution::KeepCurrent
    );
    assert_eq!(
        resolve_saved_session_agent(Some(""), "opencode", &catalog),
        SavedAgentResolution::KeepCurrent
    );
    assert_eq!(
        resolve_saved_session_agent(Some("opencode"), "opencode", &catalog),
        SavedAgentResolution::KeepCurrent
    );
    assert_eq!(
        resolve_saved_session_agent(Some("agy"), "opencode", &catalog),
        SavedAgentResolution::SwitchTo("agy".into(), Box::new(catalog["agy"].clone()))
    );
    assert_eq!(
        resolve_saved_session_agent(Some("deleted\x1b[31m-agent"), "opencode", &catalog),
        SavedAgentResolution::MissingPreset("deleted-agent".into())
    );
}

#[test]
fn apply_agent_selection_updates_app_runtime_and_message_format() {
    let (_tmp, _store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.current_mode = "build".into();
    app.current_model = "big-pickle".into();
    app.usage_used = 1234;
    app.usage_size = 9999;

    let agy_preset = runtime_mgr.presets["agy"].clone();
    apply_agent_selection("agy", agy_preset, &mut app, &mut runtime_mgr);
    assert_eq!(app.agent_label, "agy");
    assert_eq!(app.agent_name, "agy");
    assert_eq!(app.message_format, MessageFormat::Raw);
    assert!(app.current_mode.is_empty());
    assert!(app.current_model.is_empty());
    assert_eq!(app.usage_used, 0);
    assert_eq!(app.usage_size, 0);
    assert_eq!(
        runtime_mgr
            .store_ctx
            .as_ref()
            .map(McpStoreContext::current_agent_label)
            .as_deref(),
        Some("agy")
    );

    let oc_preset = runtime_mgr.presets["opencode"].clone();
    apply_agent_selection("opencode", oc_preset, &mut app, &mut runtime_mgr);
    assert_eq!(app.agent_label, "opencode");
    assert_eq!(app.message_format, MessageFormat::Markdown);
}

#[tokio::test]
async fn runtime_manager_stays_idle_without_initial_agent_until_selected() {
    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let (boot_tx, _rx) = mpsc::channel(64);
    let (pipe_tx, _prx) = mpsc::channel(64);
    let (sandbox_err_tx, _srx) = mpsc::channel(64);
    runtime_mgr = RuntimeManager::new(RuntimeManagerConfig {
        agent_label: String::new(),
        preset: None,
        presets: std::collections::BTreeMap::new(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sourced_globs: Vec::new(),
        default_message_format: MessageFormat::Markdown,
        clipboard_command: None,
        mcp_opts: runtime_mgr.mcp_opts.clone(),
        store_ctx: None,
        refs: Arc::new(RefRepoRegistry::default()),
        skills: Arc::new(crate::skills::SkillRegistry::default()),
        sandbox_cfg: None,
        project_defaults: ProjectRuntimeDefaults::default(),
        config_path: None,
        boot_tx,
        pipe_tx,
        sandbox_err_tx,
    });
    let repo = RepoContext::discover(Some(_tmp.path())).unwrap();
    runtime_mgr
        .ensure_repo_connected(repo.clone(), &mut app, &mut logger, false)
        .await;
    assert!(matches!(runtime_mgr.state, super::RuntimeState::Idle));
    assert_eq!(
        runtime_mgr.pending_start_repo.as_ref().map(|r| &r.root),
        Some(&repo.root)
    );
    assert_eq!(app.agent_status, "select agent");
    assert!(runtime_mgr.active_preset().is_none());
    assert!(!runtime_mgr.has_terminal_login());
    let _ = store;
}

#[tokio::test]
async fn switch_agent_preset_handles_index_guards_and_errors() {
    use super::RunnerEnv;
    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // Unknown preset shows available names
    switch_agent_preset("nonexistent", &mut app, &mut runtime_mgr, &mut logger, env).await;
    assert!(
        app.index
            .status_flash
            .as_deref()
            .is_some_and(|s| s.contains("Unknown agent preset 'nonexistent'") && s.contains("agy"))
    );

    // Already active agent is a no-op with clear feedback
    switch_agent_preset("opencode", &mut app, &mut runtime_mgr, &mut logger, env).await;
    assert_eq!(
        app.index.status_flash.as_deref(),
        Some("Already using agent 'opencode'.")
    );

    // Index switch updates agent_label, clears detached chat state, and applies per-agent format
    app.items.push(ChatItem::SystemNotice("old".into()));
    app.devacp_session_id = Some("old-id".into());
    switch_agent_preset("agy", &mut app, &mut runtime_mgr, &mut logger, env).await;
    assert_eq!(app.agent_label, "agy");
    assert_eq!(app.message_format, MessageFormat::Raw);
    assert!(app.items.is_empty());
    assert!(app.devacp_session_id.is_none());
    assert_eq!(
        app.index.status_flash.as_deref(),
        Some("Switched agent to 'agy'.")
    );

    // Chat generating guard blocks switching
    app.view = AppView::Chat;
    app.is_generating = true;
    switch_agent_preset("opencode", &mut app, &mut runtime_mgr, &mut logger, env).await;
    assert_eq!(app.agent_label, "agy");
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(msg)) if msg.contains("Wait for generation to finish")
    ));

    // Read-only Chat switches label and message_format cleanly without spawning ACP
    app.is_generating = false;
    app.read_only = true;
    switch_agent_preset("opencode", &mut app, &mut runtime_mgr, &mut logger, env).await;
    assert_eq!(app.agent_label, "opencode");
    assert_eq!(app.message_format, MessageFormat::Markdown);
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(msg)) if msg.contains("read-only")
    ));
}

#[test]
fn resolve_tui_start_mode_prefers_repo_first_and_honors_index_flag() {
    let git_repo = RepoContext {
        root: std::path::PathBuf::from("/tmp/project"),
        display_root: None,
        is_git: true,
        branch: Some("main".into()),
        head_short: Some("deadbeef".into()),
        is_worktree: false,
        common_root: None,
    };
    let non_git_dir = RepoContext {
        root: std::path::PathBuf::from("/tmp/plain"),
        display_root: None,
        is_git: false,
        branch: None,
        head_short: None,
        is_worktree: false,
        common_root: None,
    };

    // Inside git repo with no flags -> RepoFirst
    assert!(matches!(
        resolve_tui_start_mode(false, false, None, None, Some(&git_repo), false).unwrap(),
        TuiStartMode::RepoFirst { repo, .. } if repo.root == git_repo.root
    ));

    // Outside git repo with no flags -> Index
    assert!(matches!(
        resolve_tui_start_mode(false, false, None, None, Some(&non_git_dir), false).unwrap(),
        TuiStartMode::Index { initial_repo: None }
    ));

    // --index inside git repo -> Index with initial_repo if explicit or None
    assert!(matches!(
        resolve_tui_start_mode(false, true, None, Some(git_repo.clone()), Some(&git_repo), false).unwrap(),
        TuiStartMode::Index { initial_repo: Some(r) } if r.root == git_repo.root
    ));

    // `devacp new` -> NewSession
    assert!(matches!(
        resolve_tui_start_mode(true, false, None, None, Some(&git_repo), false).unwrap(),
        TuiStartMode::NewSession { repo } if repo.root == git_repo.root
    ));

    // `--resume` -> ResumeSession
    assert!(matches!(
        resolve_tui_start_mode(false, false, Some("abc"), None, Some(&git_repo), true).unwrap(),
        TuiStartMode::ResumeSession {
            target: ResumeTarget::Id(id),
            explicit_agent_override: true,
            ..
        } if id == "abc"
    ));
}

#[test]
fn preserved_repo_infra_keeps_arc_identity_and_updates_store_agent_label() {
    use super::runtime::PreservedRepoInfra;
    use crate::checkpoint::CheckpointManager;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};

    let store_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(store_dir.path().join("sessions.db")).unwrap();
    let ctx = McpStoreContext::with_agent_label(store, true, MemoryConfig::default(), "agy");
    assert_eq!(ctx.current_agent_label(), "agy");
    ctx.set_agent_label("opencode");
    assert_eq!(ctx.current_agent_label(), "opencode");
    assert_eq!(ctx.current_session_id(), None);
    ctx.set_current_session_id(Some("sess-42"));
    assert_eq!(ctx.current_session_id().as_deref(), Some("sess-42"));
    ctx.set_current_session_id(None);
    assert_eq!(ctx.current_session_id(), None);

    let repo = Arc::new(RepoContext {
        root: store_dir.path().to_path_buf(),
        display_root: None,
        is_git: false,
        branch: None,
        head_short: None,
        is_worktree: false,
        common_root: None,
    });
    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("alpine:latest".into()),
        ..Default::default()
    });
    let checkpoints = Arc::new(tokio::sync::Mutex::new(CheckpointManager::new(Arc::clone(
        &repo,
    ))));
    let sandbox = new_shared_sandbox(Some(ActiveSandbox::new(
        "host".into(),
        sandbox_cfg,
        repo,
        Arc::new(RefRepoRegistry::default()),
        None,
    )));
    let (approval_tx, mcp_approval_rx) = mpsc::channel(64);
    let (mcp_tool_tx, mcp_tool_rx) = mpsc::channel(64);
    let mcp_policy = Arc::new(std::sync::RwLock::new(
        crate::mcp::gate::McpPermissionPolicy::default(),
    ));

    let preserved = PreservedRepoInfra {
        mcp_server: None,
        mcp_approval_rx,
        approval_tx,
        mcp_tool_rx,
        mcp_tool_tx,
        mcp_policy,
        checkpoints: Arc::clone(&checkpoints),
        sandbox: Arc::clone(&sandbox),
        sandbox_state: None,
        sandbox_platform: None,
    };
    assert!(Arc::ptr_eq(&preserved.checkpoints, &checkpoints));
    assert!(Arc::ptr_eq(&preserved.sandbox, &sandbox));
    drop(preserved);
}

#[test]
fn runtime_boot_error_splits_summary_and_strips_ansi_details() {
    use super::runtime::RuntimeBootError;

    let raw = anyhow::anyhow!(
        "\x1b[31minitialize failed\x1b[0m: connection closed\n\nAgent stderr:\n\x1b[33mline one\x1b[0m\nline two"
    );
    let parsed = RuntimeBootError::from_error(raw);
    assert_eq!(parsed.summary, "initialize failed: connection closed");
    assert!(!parsed.details.contains('\x1b'));
    assert!(parsed.details.contains("Agent stderr:\nline one\nline two"));
}

#[test]
fn sandbox_options_from_presets_prepends_none_and_sorts_by_driver_then_name() {
    use crate::sandbox::{SandboxConfig, SandboxDriverKind};
    use std::collections::BTreeMap;

    assert!(sandbox_options_from_presets(&BTreeMap::new()).is_empty());

    let mut presets = BTreeMap::new();
    presets.insert(
        "vm-a".to_string(),
        SandboxConfig {
            description: Some("QEMU VM".to_string()),
            driver: SandboxDriverKind::Qemu,
            ..Default::default()
        },
    );
    presets.insert(
        "fedora".to_string(),
        SandboxConfig {
            description: Some("Fedora container".to_string()),
            driver: SandboxDriverKind::Podman,
            ..Default::default()
        },
    );
    presets.insert(
        "arch".to_string(),
        SandboxConfig {
            description: Some("Arch container".to_string()),
            driver: SandboxDriverKind::Podman,
            ..Default::default()
        },
    );
    presets.insert(
        "remote".to_string(),
        SandboxConfig {
            description: Some("SSH box".to_string()),
            driver: SandboxDriverKind::Ssh,
            ..Default::default()
        },
    );
    presets.insert(
        "rust".to_string(),
        SandboxConfig {
            description: Some("Rust toolchain".to_string()),
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        },
    );
    let opts = sandbox_options_from_presets(&presets);
    let summary: Vec<(Option<&str>, Option<SandboxDriverKind>)> =
        opts.iter().map(|o| (o.name.as_deref(), o.driver)).collect();
    assert_eq!(
        summary,
        vec![
            (None, None),
            (Some("arch"), Some(SandboxDriverKind::Podman)),
            (Some("fedora"), Some(SandboxDriverKind::Podman)),
            (Some("rust"), Some(SandboxDriverKind::Podman)),
            (Some("remote"), Some(SandboxDriverKind::Ssh)),
            (Some("vm-a"), Some(SandboxDriverKind::Qemu)),
        ]
    );
    assert_eq!(opts[0].description.as_deref(), Some("Disable sandbox"));
    assert_eq!(
        opts.iter()
            .find(|o| o.name.as_deref() == Some("rust"))
            .and_then(|o| o.description.as_deref()),
        Some("Rust toolchain")
    );
}

#[tokio::test]
async fn hot_swap_sandbox_updates_cfg_and_status_without_restarting_agent() {
    use crate::sandbox::{SandboxConfig, SandboxDriverKind};
    use std::collections::BTreeMap;

    let (_tmp, _store, mut app, mut runtime_mgr, _logger, mut boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);

    // Build an isolated Edit-mode manager so pending_sandbox_notice is queued.
    let (boot_tx2, mut boot_rx2) = mpsc::channel(64);
    let (pipe_tx2, _pipe_rx2) = mpsc::channel(64);
    let (sandbox_err_tx2, _err_rx2) = mpsc::channel(64);
    let mut edit_mgr = RuntimeManager::new(RuntimeManagerConfig {
        agent_label: "opencode".into(),
        preset: Some(runtime_mgr.presets["opencode"].clone()),
        presets: runtime_mgr.presets.clone(),
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sourced_globs: Vec::new(),
        default_message_format: MessageFormat::Markdown,
        clipboard_command: None,
        mcp_opts: TuiMcpOptions {
            enabled: true,
            transport: McpTransportMode::Auto,
            access: McpAccessMode::Edit,
            bind: "127.0.0.1:0".into(),
            advertise_url: None,
            isolate_image: None,
            loop_guard: crate::loop_guard::LoopGuardConfig::default(),
        },
        store_ctx: None,
        refs: Arc::new(RefRepoRegistry::default()),
        skills: Arc::new(crate::skills::SkillRegistry::default()),
        sandbox_cfg: None,
        project_defaults: ProjectRuntimeDefaults {
            base_sandbox_allow_commands: Vec::new(),
            ..Default::default()
        },
        config_path: None,
        boot_tx: boot_tx2,
        pipe_tx: pipe_tx2,
        sandbox_err_tx: sandbox_err_tx2,
    });

    let mut sandboxes = BTreeMap::new();
    sandboxes.insert(
        "local".to_string(),
        SandboxConfig {
            description: Some("Host build".to_string()),
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        },
    );

    app.view = AppView::Chat;
    app.session_id = "sess-1".to_string();
    switch_sandbox_preset(Some("local"), &mut app, &mut edit_mgr, &sandboxes).await;
    assert_eq!(app.sandbox_name.as_deref(), Some("local"));
    assert_eq!(
        edit_mgr.sandbox_cfg.as_ref().map(|(n, _)| n.as_str()),
        Some("local")
    );
    let notice = app
        .pending_sandbox_notice
        .take()
        .expect("queued swap notice");
    let expected = "to 'local' (driver: podman)";
    assert!(notice.contains(expected), "got:\n{notice}");
    assert!(boot_rx2.try_recv().is_err(), "hot-swap must not reboot ACP");

    // Disable sandbox via (none).
    switch_sandbox_preset(None, &mut app, &mut edit_mgr, &sandboxes).await;
    assert_eq!(app.sandbox_name, None);
    assert!(edit_mgr.sandbox_cfg.is_none());
    let disabled_notice = app
        .pending_sandbox_notice
        .take()
        .expect("queued disable notice");
    assert!(disabled_notice.contains("sandbox 'local' has been disabled"));
    assert!(boot_rx2.try_recv().is_err());

    // Keep unused helper variables quiet.
    runtime_mgr.set_active_agent("opencode".into(), runtime_mgr.presets["opencode"].clone());
    assert!(boot_rx.try_recv().is_err());
}

#[tokio::test]
async fn apply_project_for_repo_switches_sandbox_and_refs_between_repos() {
    use crate::config::ProjectConfig;
    use crate::refs::RefRepoConfig;
    use crate::sandbox::{SandboxConfig, SandboxDriverKind};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let repo_a_dir = tmp.path().join("repo-a");
    let repo_b_dir = tmp.path().join("repo-b");
    let ref_dir = tmp.path().join("ref-linux");
    std::fs::create_dir_all(&repo_a_dir).unwrap();
    std::fs::create_dir_all(&repo_b_dir).unwrap();
    std::fs::create_dir_all(&ref_dir).unwrap();
    let repo_a = RepoContext::discover(Some(&repo_a_dir)).unwrap();
    let repo_b = RepoContext::discover(Some(&repo_b_dir)).unwrap();

    let mut sandboxes = BTreeMap::new();
    sandboxes.insert(
        "fedora".to_string(),
        SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("fedora:41".into()),
            ..Default::default()
        },
    );
    sandboxes.insert(
        "base".to_string(),
        SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        },
    );

    let mut proj_refs = BTreeMap::new();
    proj_refs.insert(
        "linux".to_string(),
        RefRepoConfig {
            path: ref_dir,
            description: None,
            mount_in_sandbox: true,
        },
    );
    let mut projects = BTreeMap::new();
    projects.insert(
        "proj_a".to_string(),
        ProjectConfig {
            path: repo_a_dir,
            default_agent: None,
            mcp_access: None,
            message_format: None,
            sandbox: Some("fedora".into()),
            sandbox_shell: None,
            commit_changes: Some(false),
            prepare_timeout_sec: None,
            sandbox_prepare: vec![crate::sandbox::PrepareStep::new(
                crate::sandbox::SandboxExecUser::Root,
                "dnf install -y flex",
            )],
            sandbox_allow_commands: Vec::new(),
            skills_dir: None,
            refs: proj_refs,
        },
    );

    let (_tmp2, _store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    runtime_mgr.project_defaults = ProjectRuntimeDefaults {
        projects,
        sandboxes,
        default_sandbox: Some("base".into()),
        cli_sandbox: None,
        base_refs: BTreeMap::new(),
        cli_refs: Vec::new(),
        base_skills_dir: None,
        base_sandbox_allow_commands: Vec::new(),
    };

    runtime_mgr.apply_project_for_repo(&repo_a, &mut app).await;
    assert_eq!(app.sandbox_name.as_deref(), Some("fedora"));
    assert_eq!(app.refs_count, 1);
    let (_, sb_a) = runtime_mgr.sandbox_cfg.as_ref().unwrap();
    assert_eq!(
        sb_a.sandbox_prepare,
        vec![crate::sandbox::PrepareStep::new(
            crate::sandbox::SandboxExecUser::Root,
            "dnf install -y flex",
        )]
    );
    assert!(!sb_a.commit_changes);

    // Unmatched repo reverts cleanly to default_sandbox and empty refs.
    runtime_mgr.apply_project_for_repo(&repo_b, &mut app).await;
    assert_eq!(app.sandbox_name.as_deref(), Some("base"));
    assert_eq!(app.refs_count, 0);
    let (_, sb_b) = runtime_mgr.sandbox_cfg.as_ref().unwrap();
    assert!(sb_b.sandbox_prepare.is_empty());
}

#[tokio::test]
async fn mcp_permission_modal_auto_dismisses_when_client_disconnects_and_forwards_live_decisions() {
    use super::{build_mcp_permission_modal, dismiss_expired_permission_modal};
    use crate::acp::types::PermissionOutcome;
    use crate::mcp::gate::{
        McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, McpPermissionPolicy,
    };
    use crate::tui::app::ActiveModal;
    use std::sync::RwLock;
    use tokio::sync::oneshot;

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;

    let policy = Arc::new(RwLock::new(McpPermissionPolicy::default()));
    let (expired_tx, mut expired_rx) = mpsc::channel(64);
    let (mcp_tx, mcp_rx) = oneshot::channel();
    app.modal = Some(build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run make test".into(),
            preview: "make test".into(),
            target: McpApprovalTarget::Generic,
        },
        mcp_tx,
        Arc::clone(&policy),
        expired_tx.clone(),
    ));

    // Live modal is not dismissed.
    assert!(!dismiss_expired_permission_modal(&mut app));
    assert!(app.modal.is_some());

    // Simulate HTTP client timeout / request cancellation dropping `mcp_rx`.
    drop(mcp_rx);
    tokio::time::timeout(std::time::Duration::from_secs(1), expired_rx.recv())
        .await
        .expect("expiry notification arrived")
        .expect("expiry channel open");

    assert!(dismiss_expired_permission_modal(&mut app));
    assert!(app.modal.is_none());
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Permission request expired") && msg.contains("Run make test")
    )));

    // A live modal approved/denied before disconnect delivers its decision cleanly.
    let (mcp_tx2, mcp_rx2) = oneshot::channel();
    let modal2 = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "repo_edit".into(),
            title: "Edit src/main.rs".into(),
            preview: "diff".into(),
            target: McpApprovalTarget::Generic,
        },
        mcp_tx2,
        policy,
        expired_tx,
    );
    if let ActiveModal::Permission { mut reply, .. } = modal2 {
        reply
            .take()
            .unwrap()
            .send(PermissionOutcome::Selected("allow".into()))
            .unwrap();
    } else {
        panic!("expected permission modal");
    }
    let decision = tokio::time::timeout(std::time::Duration::from_secs(1), mcp_rx2)
        .await
        .expect("decision arrived")
        .unwrap();
    assert_eq!(decision, McpApprovalDecision::Approved);
}

#[tokio::test]
async fn mcp_permission_modal_builds_context_options_records_session_rules_and_handles_reason() {
    use super::build_mcp_permission_modal;
    use super::keys_modal::handle_modal_key;
    use crate::acp::types::PermissionOutcome;
    use crate::config::McpAccessMode;
    use crate::mcp::gate::{
        McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, McpPermissionPolicy,
    };
    use crate::sandbox::SandboxDriverKind;
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::RwLock;
    use tokio::sync::oneshot;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let policy = Arc::new(RwLock::new(McpPermissionPolicy::default()));
    let (expired_tx, _expired_rx) = mpsc::channel(64);

    // 1. Direct non-shell command in Podman offers once, exact, prefix, all-in-sandbox, deny, deny_reason.
    let (tx1, rx1) = oneshot::channel();
    let modal1 = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run cargo test".into(),
            preview: "cargo test --locked".into(),
            target: McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: crate::sandbox::SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["cargo".into(), "test".into(), "--locked".into()],
            },
        },
        tx1,
        Arc::clone(&policy),
        expired_tx.clone(),
    );
    let ActiveModal::Permission {
        req: req1,
        reply: Some(reply1),
        ..
    } = modal1
    else {
        panic!("expected permission modal");
    };
    let ids1: Vec<&str> = req1.options.iter().map(|o| o.option_id.as_str()).collect();
    assert_eq!(
        ids1,
        vec![
            "allow",
            "allow_exact",
            "allow_prefix",
            "allow_sandbox_all",
            "deny",
            "deny_reason",
        ]
    );
    // Select `allow_prefix` and confirm subsequent `cargo test foo` is pre-approved.
    reply1
        .send(PermissionOutcome::Selected("allow_prefix".into()))
        .unwrap();
    assert_eq!(rx1.await.unwrap(), McpApprovalDecision::Approved);
    assert!(
        policy
            .read()
            .unwrap()
            .check(&McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: crate::sandbox::SandboxExecUser::User,
                rel_cwd: "sub".into(),
                argv: vec!["cargo".into(), "test".into(), "foo".into()],
            })
            .is_some()
    );

    // 2. Shell command on Podman driver omits prefix but offers allow_sandbox_all.
    let (tx2, _rx2) = oneshot::channel();
    let modal2 = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run sh".into(),
            preview: "make".into(),
            target: McpApprovalTarget::SandboxExec {
                sandbox_name: "host".into(),
                driver: SandboxDriverKind::Podman,
                run_as: crate::sandbox::SandboxExecUser::User,
                rel_cwd: ".".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "make".into()],
            },
        },
        tx2,
        Arc::clone(&policy),
        expired_tx.clone(),
    );
    let ActiveModal::Permission { req: req2, .. } = modal2 else {
        panic!("expected permission modal");
    };
    let ids2: Vec<&str> = req2.options.iter().map(|o| o.option_id.as_str()).collect();
    assert_eq!(
        ids2,
        vec![
            "allow",
            "allow_exact",
            "allow_sandbox_all",
            "deny",
            "deny_reason"
        ]
    );

    // 3. Single-file RepoEdit offers per-file + all repo edits + reject-with-reason.
    let (tx3, _rx3) = oneshot::channel();
    let modal3 = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "repo_edit".into(),
            title: "Edit src/lib.rs".into(),
            preview: "diff".into(),
            target: McpApprovalTarget::RepoEdit {
                rel_paths: vec!["src/lib.rs".into()],
            },
        },
        tx3,
        Arc::clone(&policy),
        expired_tx.clone(),
    );
    let ActiveModal::Permission { req: req3, .. } = modal3 else {
        panic!("expected permission modal");
    };
    let ids3: Vec<&str> = req3.options.iter().map(|o| o.option_id.as_str()).collect();
    assert_eq!(
        ids3,
        vec![
            "allow",
            "allow_file",
            "allow_edit_all",
            "deny",
            "deny_reason",
        ]
    );

    // 4. Reject with reason via key handler (`r` -> Esc back -> `r` -> type -> Enter).
    let (tx4, rx4) = oneshot::channel();
    app.mcp_access = McpAccessMode::Edit;
    app.modal = Some(build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run gcc".into(),
            preview: "gcc".into(),
            target: McpApprovalTarget::Generic,
        },
        tx4,
        policy,
        expired_tx,
    ));
    use super::RunnerEnv;
    use std::collections::BTreeMap;
    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    let key = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Permission {
            reason_input: Some(_),
            ..
        })
    ));
    // Esc inside reason mode goes back to option list without closing modal.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        key(KeyCode::Esc),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Permission {
            reason_input: None,
            ..
        })
    ));

    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        key(KeyCode::Char('r')),
        &mut logger,
        env,
    )
    .await;
    for ch in "use clang".chars() {
        handle_modal_key(
            &mut app,
            &mut runtime_mgr,
            key(KeyCode::Char(ch)),
            &mut logger,
            env,
        )
        .await;
    }
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        key(KeyCode::Enter),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
    assert_eq!(
        rx4.await.unwrap(),
        McpApprovalDecision::Denied("use clang".into())
    );
}

#[test]
fn permissions_slash_command_lists_removes_and_resets_session_rules() {
    use super::keys_chat::apply_permissions_command;
    use crate::mcp::gate::{McpPermissionPolicy, SessionPermissionRule};
    use crate::sandbox::SandboxDriverKind;
    use crate::tui::app::PermissionsCommand;
    use std::sync::RwLock;

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);

    // Idle runtime displays configured sandbox_allow_commands when present.
    let fallback_cfg = vec![vec!["cargo".into(), "check".into()]];
    apply_permissions_command(&mut app, &fallback_cfg, None, PermissionsCommand::List);
    let idle_notice = match app.items.last().unwrap() {
        ChatItem::SystemNotice(s) => s.clone(),
        other => panic!("expected notice, got {other:?}"),
    };
    assert!(idle_notice.contains("cargo check *"));

    // Active McpPermissionPolicy lists configured + session rules, removes by 1-based index, and resets.
    let mut policy = McpPermissionPolicy::new(vec![vec!["cargo".into(), "check".into()]]);
    policy.add_session_rule(SessionPermissionRule::RepoEditPath {
        rel_path: "src/main.rs".into(),
    });
    policy.add_session_rule(SessionPermissionRule::SandboxPrefix {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: crate::sandbox::SandboxExecUser::User,
        prefix: vec!["make".into()],
    });
    let policy_arc = Arc::new(RwLock::new(policy));

    apply_permissions_command(&mut app, &[], Some(&policy_arc), PermissionsCommand::List);
    let listed = match app.items.last().unwrap() {
        ChatItem::SystemNotice(s) => s.clone(),
        other => panic!("expected notice, got {other:?}"),
    };
    assert!(listed.contains("[cfg] cargo check *"), "{listed}");
    assert!(
        listed.contains("[1] repo_edit/write file: src/main.rs"),
        "{listed}"
    );
    assert!(
        listed.contains("[2] sandbox_exec[user] prefix in 'fedora'"),
        "{listed}"
    );

    apply_permissions_command(
        &mut app,
        &[],
        Some(&policy_arc),
        PermissionsCommand::Remove(1),
    );
    assert_eq!(policy_arc.read().unwrap().session_rules().len(), 1);

    apply_permissions_command(&mut app, &[], Some(&policy_arc), PermissionsCommand::Reset);
    assert!(policy_arc.read().unwrap().session_rules().is_empty());
    assert_eq!(policy_arc.read().unwrap().configured_prefixes().len(), 1);
}

#[test]
fn handle_sandbox_start_error_filters_stale_errors_and_sanitizes_modal() {
    use crate::sandbox::SandboxStartError;
    use crate::tui::app::ActiveModal;

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.sandbox_name = Some("fedora".into());

    // Stale error from another sandbox emits notice but does not open modal.
    super::handle_sandbox_start_error(
        SandboxStartError {
            name: "old-vm".into(),
            message: "boot failed".into(),
        },
        &mut app,
    );
    assert!(app.modal.is_none());
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(s)) if s.contains("old-vm") && s.contains("boot failed")
    ));

    // Matching sandbox opens modal with multiline sanitized details and first-line summary notice.
    super::handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "\x1b[31mline 1:\nline 2\x1b[0m".into(),
        },
        &mut app,
    );
    assert!(matches!(
        app.items.last(),
        Some(ChatItem::SystemNotice(s))
            if !s.contains('\n') && s.contains("line 1") && !s.contains("line 2")
    ));
    match &app.modal {
        Some(ActiveModal::SandboxError {
            name,
            message,
            scroll,
        }) => {
            assert_eq!(name, "fedora");
            assert_eq!(message, "line 1:\nline 2");
            assert_eq!(*scroll, 0);
        }
        _ => panic!("expected SandboxError modal"),
    }

    // When another modal is open, matching error is queued and promoted once cleared.
    app.modal = Some(ActiveModal::Help);
    super::handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "queued line 1\nqueued line 2".into(),
        },
        &mut app,
    );
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert!(app.pending_sandbox_error.is_some());
    app.modal = None;
    assert!(app.promote_pending_sandbox_error());
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::SandboxError { name, message, scroll: 0 })
            if name == "fedora" && message == "queued line 1\nqueued line 2"
    ));

    // Queued error is discarded on promotion if the active sandbox changed.
    app.modal = Some(ActiveModal::Help);
    super::handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "stale queued".into(),
        },
        &mut app,
    );
    app.sandbox_name = Some("other".into());
    app.modal = None;
    assert!(!app.promote_pending_sandbox_error());
    assert!(app.modal.is_none());

    // Matching error also opens the modal immediately in Index view.
    app.view = AppView::Index;
    app.sandbox_name = Some("fedora".into());
    super::handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "index failure".into(),
        },
        &mut app,
    );
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::SandboxError { name, message, .. })
            if name == "fedora" && message == "index failure"
    ));
}

#[tokio::test]
async fn apply_project_for_repo_reports_config_error_via_notice_not_sandbox_modal() {
    use crate::config::ProjectConfig;
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();

    let mut projects = BTreeMap::new();
    projects.insert(
        "broken".to_string(),
        ProjectConfig {
            path: repo_dir,
            default_agent: None,
            mcp_access: None,
            message_format: None,
            sandbox: Some("missing-sandbox".into()),
            sandbox_shell: None,
            commit_changes: None,
            prepare_timeout_sec: None,
            sandbox_prepare: Vec::new(),
            sandbox_allow_commands: Vec::new(),
            skills_dir: None,
            refs: BTreeMap::new(),
        },
    );

    let (_tmp2, _store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    runtime_mgr.project_defaults = ProjectRuntimeDefaults {
        projects,
        ..Default::default()
    };

    runtime_mgr.apply_project_for_repo(&repo, &mut app).await;
    assert!(app.modal.is_none());
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(s) if s.contains("Project sandbox configuration error")
    )));
}

#[tokio::test]
async fn sandbox_error_modal_keys_and_retry_guards() {
    use super::RunnerEnv;
    use super::keys_modal::handle_modal_key;
    use crate::sandbox::{SandboxConfig, SandboxDriverKind};
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    runtime_mgr.sandbox_cfg = Some((
        "fedora".into(),
        Arc::new(SandboxConfig {
            driver: SandboxDriverKind::Podman,
            ..Default::default()
        }),
    ));
    // Non-ready runtime or mismatched name returns false without touching state.
    assert!(!runtime_mgr.retry_sandbox_start("fedora", &mut app).await);
    assert!(!runtime_mgr.retry_sandbox_start("other", &mut app).await);

    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    app.view = AppView::Chat;
    app.modal = Some(ActiveModal::SandboxError {
        name: "fedora".into(),
        message: "err".into(),
        scroll: 0,
    });

    // Modified Ctrl+R must not trigger retry or close modal.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::SandboxError { .. })));

    // Scroll keys adjust scroll offset cleanly.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::SandboxError { scroll: 1, .. })
    ));

    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::SandboxError {
            scroll: usize::MAX,
            ..
        })
    ));

    // Unmodified 'y' keeps modal open and reports copy attempt for sandbox error.
    let prev_items = app.items.len();
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(app.modal, Some(ActiveModal::SandboxError { .. })));
    assert!(app.items.len() > prev_items);
    assert!(app.items.iter().skip(prev_items).any(|item| matches!(
        item,
        ChatItem::SystemNotice(s) if s.contains("sandbox error")
    )));

    // Unmodified 'r' while generating refuses retry and pushes notice.
    app.is_generating = true;
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(s) if s.contains("Wait for generation to finish")
    )));
}

#[tokio::test]
async fn chat_up_down_navigate_multiline_prompt_before_history_and_paste_sanitizes() {
    use super::RunnerEnv;
    use super::handle_key_event;
    use super::handle_paste_event;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.input_history.push("previous prompt".into());
    app.input_viewport.text_width = 20;

    // Bracketed paste normalizes CRLF, strips ANSI sequences, and preserves newlines.
    handle_paste_event(&mut app, "\x1b[31mfirst line\x1b[0m\r\nsecond line");
    assert_eq!(app.input, "first line\nsecond line");
    assert_eq!(app.cursor_chars, app.input.chars().count());

    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // First Up moves from row 1 to row 0 without overwriting input with history.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "first line\nsecond line");
    assert!(app.cursor_chars <= "first line".chars().count());

    // Typing inserts on line 0 instead of jumping to history.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT),
        &mut logger,
        env,
    )
    .await;
    assert!(app.input.starts_with("first lineX\n"));

    // Second Up from line 0 falls back to input history.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.input, "previous prompt");
}

#[cfg(unix)]
fn spawn_mock_acp_client(
    dir: &std::path::Path,
    name: &str,
    script_body: &str,
) -> (
    Arc<crate::acp::client::AcpClient>,
    mpsc::Receiver<crate::acp::client::AcpEvent>,
) {
    let spec = crate::test_support::mock_acp_spec(dir, name, script_body);
    crate::acp::client::AcpClient::spawn_spec(&spec).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn mode_and_model_selection_use_custom_config_ids_and_apply_returned_options() {
    use super::actions::{apply_model_selection, switch_mode};
    use crate::acp::types::{
        AgentCapabilities, ConfigOptionType, ConfigOptionValue, InitializeResult,
        SessionConfigOption, SessionConfigOptionEntry, SessionConfigSelectOption, SessionInitState,
    };

    let (_tmp_store, _store, mut app, _runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let req_log = tmp.path().join("requests.jsonl");

    let script = format!(
        concat!(
            "IFS= read -r r1\n",
            "printf '%s\\n' \"$r1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"configOptions\":[",
            "{{\"id\":\"workflow_mode\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"plan\",\"options\":[{{\"value\":\"plan\",\"name\":\"Plan\"}}]}},",
            "{{\"id\":\"llm_model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m2\",\"options\":[{{\"value\":\"m2\",\"name\":\"M2\"}}]}}",
            "]}}}}'\n",
            "IFS= read -r r2\n",
            "printf '%s\\n' \"$r2\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"configOptions\":[",
            "{{\"id\":\"workflow_mode\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"architect\",\"options\":[{{\"value\":\"architect\",\"name\":\"Architect\"}}]}},",
            "{{\"id\":\"llm_model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m2\",\"options\":[{{\"value\":\"m2\",\"name\":\"M2\"}}]}}",
            "]}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
        req_log.display(),
        req_log.display(),
    );
    let (client, _rx) = spawn_mock_acp_client(tmp.path(), "mock-custom-ids.sh", &script);

    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let sess = SessionInitState {
        session_id: "sess-custom".into(),
        config_options: vec![
            SessionConfigOption {
                id: "workflow_mode".into(),
                name: "Mode".into(),
                category: Some("mode".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("plan".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "plan".into(),
                        name: "Plan".into(),
                        description: None,
                    },
                )],
            },
            SessionConfigOption {
                id: "llm_model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                description: None,
                option_type: ConfigOptionType::Select,
                current_value: Some(ConfigOptionValue::String("m1".into())),
                options: vec![SessionConfigOptionEntry::Option(
                    SessionConfigSelectOption {
                        value: "m1".into(),
                        name: "M1".into(),
                        description: None,
                    },
                )],
            },
        ],
        ..Default::default()
    };
    app.attach_agent_session(repo, &init, &sess, "http".into(), None);

    apply_model_selection(&mut app, &client, "m2".into(), &mut logger).await;
    assert_eq!(app.current_model, "m2");
    assert_eq!(
        app.available_models
            .iter()
            .map(|m| m.model_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m2"]
    );

    switch_mode(
        &mut app,
        &client,
        "architect".into(),
        "Architect",
        &mut logger,
    )
    .await;
    assert_eq!(app.current_mode, "architect");
    assert_eq!(
        app.available_modes
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["architect"]
    );
    // Modes are picked through the picker modal, so per-mode entries are not
    // listed in the agent slash autocomplete.
    assert_eq!(app.slash_matcher.len(), 0);

    client.shutdown().await;

    let logged = std::fs::read_to_string(&req_log).unwrap();
    let reqs: Vec<serde_json::Value> = logged
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs[0]["method"], "session/set_config_option");
    assert_eq!(reqs[0]["params"]["configId"], "llm_model");
    assert_eq!(reqs[0]["params"]["value"], "m2");
    assert_eq!(reqs[1]["method"], "session/set_config_option");
    assert_eq!(reqs[1]["params"]["configId"], "workflow_mode");
    assert_eq!(reqs[1]["params"]["value"], "architect");
}

#[cfg(unix)]
#[tokio::test]
async fn apply_model_selection_uses_set_model_directly_and_falls_back_on_32601() {
    use super::actions::apply_model_selection;
    use crate::acp::types::{
        AgentCapabilities, ConfigOptionType, ConfigOptionValue, InitializeResult, ModelInfo,
        SessionConfigOption, SessionInitState,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    // 1. Legacy `models` without any `model` configOption calls `session/set_model` directly.
    let (_tmp1, _store1, mut app_legacy, _rt1, mut logger1, _rx1) =
        test_runtime_and_app(MessageFormat::Markdown);
    let legacy_log = tmp.path().join("legacy.jsonl");
    let legacy_script = format!(
        concat!(
            "IFS= read -r r1\n",
            "printf '%s\\n' \"$r1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
        legacy_log.display(),
    );
    let (legacy_client, _rx) =
        spawn_mock_acp_client(tmp.path(), "mock-legacy-model.sh", &legacy_script);
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: vec![],
    };
    let legacy_sess = SessionInitState {
        session_id: "s-legacy".into(),
        current_model: "legacy-1".into(),
        available_models: vec![
            ModelInfo {
                model_id: "legacy-1".into(),
                name: "Legacy 1".into(),
                description: None,
            },
            ModelInfo {
                model_id: "legacy-2".into(),
                name: "Legacy 2".into(),
                description: None,
            },
        ],
        ..Default::default()
    };
    app_legacy.attach_agent_session(repo.clone(), &init, &legacy_sess, "http".into(), None);
    apply_model_selection(
        &mut app_legacy,
        &legacy_client,
        "legacy-2".into(),
        &mut logger1,
    )
    .await;
    assert_eq!(app_legacy.current_model, "legacy-2");
    legacy_client.shutdown().await;

    let legacy_req: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&legacy_log).unwrap().trim()).unwrap();
    assert_eq!(legacy_req["method"], "session/set_model");
    assert_eq!(legacy_req["params"]["modelId"], "legacy-2");

    // 2. When `session/set_config_option` returns -32601, falls back to `session/set_model`.
    let (_tmp2, _store2, mut app_fallback, _rt2, mut logger2, _rx2) =
        test_runtime_and_app(MessageFormat::Markdown);
    let fb_log = tmp.path().join("fallback.jsonl");
    let fb_script = format!(
        concat!(
            "IFS= read -r r1\n",
            "printf '%s\\n' \"$r1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":-32601,\"message\":\"Method not found\"}}}}'\n",
            "IFS= read -r r2\n",
            "printf '%s\\n' \"$r2\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
        fb_log.display(),
        fb_log.display(),
    );
    let (fb_client, _rx) = spawn_mock_acp_client(tmp.path(), "mock-fallback-model.sh", &fb_script);
    let fb_sess = SessionInitState {
        session_id: "s-fb".into(),
        config_options: vec![SessionConfigOption {
            id: "llm_model".into(),
            name: "Model".into(),
            category: Some("model".into()),
            description: None,
            option_type: ConfigOptionType::Select,
            current_value: Some(ConfigOptionValue::String("m1".into())),
            options: vec![],
        }],
        ..Default::default()
    };
    app_fallback.attach_agent_session(repo, &init, &fb_sess, "http".into(), None);
    apply_model_selection(&mut app_fallback, &fb_client, "m2".into(), &mut logger2).await;
    assert_eq!(app_fallback.current_model, "m2");
    fb_client.shutdown().await;

    let fb_reqs: Vec<serde_json::Value> = std::fs::read_to_string(&fb_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(fb_reqs[0]["method"], "session/set_config_option");
    assert_eq!(fb_reqs[0]["params"]["configId"], "llm_model");
    assert_eq!(fb_reqs[1]["method"], "session/set_model");
    assert_eq!(fb_reqs[1]["params"]["modelId"], "m2");
}

#[cfg(unix)]
#[tokio::test]
async fn rebuild_acp_session_restores_mode_and_model_using_custom_config_ids() {
    use super::actions::rebuild_acp_session_for_context;
    use super::runtime::{RepoRuntime, RuntimeState};
    use crate::acp::types::{AgentCapabilities, InitializeResult};
    use crate::checkpoint::CheckpointManager;
    use crate::mcp::gate::McpPermissionPolicy;
    use crate::sandbox::new_shared_sandbox;
    use tokio::sync::Mutex;

    let (_tmp, store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let req_log = tmp.path().join("rebuild.jsonl");

    let script = format!(
        concat!(
            "IFS= read -r r1\n",
            "printf '%s\\n' \"$r1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"sessionId\":\"s-rebuilt\",\"configOptions\":[",
            "{{\"id\":\"new_mode_cfg\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"default\",\"options\":[{{\"value\":\"default\",\"name\":\"Default\"}},{{\"value\":\"plan\",\"name\":\"Plan\"}}]}},",
            "{{\"id\":\"new_model_cfg\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m1\",\"options\":[{{\"value\":\"m1\",\"name\":\"M1\"}},{{\"value\":\"m2\",\"name\":\"M2\"}}]}}",
            "]}}}}'\n",
            "IFS= read -r r2\n",
            "printf '%s\\n' \"$r2\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"configOptions\":[",
            "{{\"id\":\"new_mode_cfg\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"plan\",\"options\":[{{\"value\":\"default\",\"name\":\"Default\"}},{{\"value\":\"plan\",\"name\":\"Plan\"}}]}},",
            "{{\"id\":\"new_model_cfg\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m1\",\"options\":[{{\"value\":\"m1\",\"name\":\"M1\"}},{{\"value\":\"m2\",\"name\":\"M2\"}}]}}",
            "]}}}}'\n",
            "IFS= read -r r3\n",
            "printf '%s\\n' \"$r3\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"configOptions\":[",
            "{{\"id\":\"new_mode_cfg\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"plan\",\"options\":[{{\"value\":\"default\",\"name\":\"Default\"}},{{\"value\":\"plan\",\"name\":\"Plan\"}}]}},",
            "{{\"id\":\"new_model_cfg\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m2\",\"options\":[{{\"value\":\"m1\",\"name\":\"M1\"}},{{\"value\":\"m2\",\"name\":\"M2\"}}]}}",
            "]}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
        req_log.display(),
        req_log.display(),
        req_log.display(),
    );
    let (client, event_rx) = spawn_mock_acp_client(tmp.path(), "mock-rebuild.sh", &script);

    let (approval_tx, mcp_approval_rx) = mpsc::channel(64);
    let (mcp_tool_tx, mcp_tool_rx) = mpsc::channel(64);
    runtime_mgr.state = RuntimeState::Ready(Box::new(RepoRuntime {
        repo: repo.clone(),
        agent_label: "opencode".into(),
        runtime_kind: AgentRuntime::Podman,
        client: Arc::clone(&client),
        event_rx,
        mcp_approval_rx,
        mcp_tool_rx,
        init: InitializeResult {
            protocol_version: 1,
            agent_info: None,
            agent_capabilities: AgentCapabilities::default(),
            auth_methods: vec![],
        },
        attached_servers: vec![],
        mcp_label: "http".into(),
        mcp_server: None,
        mcp_call_count: None,
        checkpoints: Arc::new(Mutex::new(CheckpointManager::new(Arc::new(repo)))),
        sandbox: new_shared_sandbox(None),
        sandbox_state: None,
        sandbox_platform: None,
        approval_tx,
        mcp_tool_tx,
        mcp_policy: Arc::new(std::sync::RwLock::new(McpPermissionPolicy::default())),
    }));

    app.current_mode = "plan".into();
    app.current_model = "m2".into();
    let sess_cfg = SessionsConfig::default();
    rebuild_acp_session_for_context(&mut app, &mut runtime_mgr, &store, &sess_cfg)
        .await
        .unwrap();

    assert_eq!(app.session_id, "s-rebuilt");
    assert_eq!(app.current_mode, "plan");
    assert_eq!(app.current_model, "m2");
    assert_eq!(app.config_option_id("mode"), Some("new_mode_cfg"));
    assert_eq!(app.config_option_id("model"), Some("new_model_cfg"));

    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&req_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs[0]["method"], "session/new");
    assert_eq!(reqs[1]["method"], "session/set_config_option");
    assert_eq!(reqs[1]["params"]["configId"], "new_mode_cfg");
    assert_eq!(reqs[1]["params"]["value"], "plan");
    assert_eq!(reqs[2]["method"], "session/set_config_option");
    assert_eq!(reqs[2]["params"]["configId"], "new_model_cfg");
    assert_eq!(reqs[2]["params"]["value"], "m2");
}

#[tokio::test]
async fn handle_acp_event_queues_permissions_filters_session_and_promotes_on_modal_close() {
    use super::RunnerEnv;
    use super::events::handle_acp_event;
    use super::keys_modal::handle_modal_key;
    use crate::acp::client::AcpEvent;
    use crate::acp::types::{
        PermissionOption, PermissionOutcome, PermissionRequest, PermissionToolCall,
    };
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;
    use tokio::sync::oneshot;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.session_id = "s-live".into();

    let make_req = |sid: Option<&str>, title: &str| PermissionRequest {
        session_id: sid.map(str::to_string),
        tool_call: PermissionToolCall {
            title: Some(title.to_string()),
            kind: Some("execute".to_string()),
            ..Default::default()
        },
        options: vec![PermissionOption {
            option_id: "allow".to_string(),
            name: "Allow".to_string(),
            kind: None,
        }],
    };

    // 1. Existing Help modal is preserved while incoming ACP request queues.
    app.modal = Some(ActiveModal::Help);
    let (tx1, mut rx1) = oneshot::channel();
    handle_acp_event(
        &mut app,
        AcpEvent::PermissionRequest {
            req: make_req(Some("s-live"), "Tool One"),
            reply: tx1,
        },
        &mut logger,
    );
    let (tx2, mut rx2) = oneshot::channel();
    handle_acp_event(
        &mut app,
        AcpEvent::PermissionRequest {
            req: make_req(Some("s-live"), "Tool Two"),
            reply: tx2,
        },
        &mut logger,
    );
    let (tx_stale, mut rx_stale) = oneshot::channel();
    handle_acp_event(
        &mut app,
        AcpEvent::PermissionRequest {
            req: make_req(Some("s-other"), "Wrong Session"),
            reply: tx_stale,
        },
        &mut logger,
    );
    assert!(matches!(
        rx_stale.try_recv(),
        Ok(PermissionOutcome::Cancelled)
    ));
    assert!(matches!(app.modal, Some(ActiveModal::Help)));
    assert_eq!(app.pending_acp_permissions.len(), 2);

    // 2. Closing Help with Esc promotes Tool One immediately.
    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    match &app.modal {
        Some(ActiveModal::Permission { req, .. }) => {
            assert_eq!(req.tool_call.title.as_deref(), Some("Tool One"));
        }
        _ => panic!("expected Tool One modal after closing Help"),
    }

    // 3. Approving Tool One with Enter sends Selected("allow") and promotes Tool Two.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx1.try_recv(),
        Ok(PermissionOutcome::Selected(ref id)) if id == "allow"
    ));
    match &app.modal {
        Some(ActiveModal::Permission { req, .. }) => {
            assert_eq!(req.tool_call.title.as_deref(), Some("Tool Two"));
        }
        _ => panic!("expected Tool Two modal after approving Tool One"),
    }

    // 4. Cancelling active turn dismisses Tool Two with PermissionOutcome::Cancelled.
    let (tx3, mut rx3) = oneshot::channel();
    handle_acp_event(
        &mut app,
        AcpEvent::PermissionRequest {
            req: make_req(Some("s-live"), "Tool Three"),
            reply: tx3,
        },
        &mut logger,
    );
    assert_eq!(app.pending_acp_permissions.len(), 1);
    super::cancel_active_turn(&mut app, &runtime_mgr, &mut logger, "Cancelled".into());
    assert!(app.modal.is_none());
    assert!(app.pending_acp_permissions.is_empty());
    assert!(matches!(rx2.try_recv(), Ok(PermissionOutcome::Cancelled)));
    assert!(matches!(rx3.try_recv(), Ok(PermissionOutcome::Cancelled)));
}

#[test]
fn dismiss_expired_permission_modal_skips_expired_and_promotes_next_live_acp_request() {
    use super::dismiss_expired_permission_modal;
    use crate::acp::types::{PermissionOption, PermissionRequest, PermissionToolCall};
    use crate::tui::app::ActiveModal;
    use tokio::sync::oneshot;

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.session_id = "s-live".into();

    let make_req = |title: &str| PermissionRequest {
        session_id: Some("s-live".into()),
        tool_call: PermissionToolCall {
            title: Some(title.to_string()),
            kind: Some("execute".to_string()),
            ..Default::default()
        },
        options: vec![PermissionOption {
            option_id: "allow".to_string(),
            name: "Allow".to_string(),
            kind: None,
        }],
    };

    let (tx1, rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();
    let (tx3, _rx3) = oneshot::channel();
    app.enqueue_acp_permission(make_req("Expired active"), tx1);
    app.enqueue_acp_permission(make_req("Expired queued"), tx2);
    app.enqueue_acp_permission(make_req("Live queued"), tx3);

    drop(rx1);
    drop(rx2);
    assert!(dismiss_expired_permission_modal(&mut app));
    match &app.modal {
        Some(ActiveModal::Permission { req, is_acp, .. }) => {
            assert!(*is_acp);
            assert_eq!(req.tool_call.title.as_deref(), Some("Live queued"));
        }
        _ => panic!("expected Live queued permission modal"),
    }
    assert!(app.pending_acp_permissions.is_empty());
}

#[tokio::test]
async fn auth_dialog_terminal_method_never_calls_rpc_authenticate() {
    use super::RunnerEnv;
    use super::keys_modal::handle_modal_key;
    use super::terminal::TerminalExternalAction;
    use crate::acp::types::{AuthMethod, AuthMethodKind};
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    let methods = vec![AuthMethod {
        id: "cli-login".into(),
        name: "CLI Login".into(),
        description: None,
        kind: AuthMethodKind::Terminal,
    }];

    // 1. Without login_args (`has_terminal_login = false`), selecting a terminal method shows
    //    instructions and never triggers RPC `authenticate` (`in_progress` stays None).
    app.open_auth_dialog(&methods, false, None);
    let ext = handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(ext.is_none());
    match &app.modal {
        Some(ActiveModal::AuthDialog {
            in_progress, error, ..
        }) => {
            assert!(in_progress.is_none());
            assert!(
                error.as_deref().is_some_and(
                    |e| e.contains("interactive terminal login") && e.contains("login_args")
                ),
                "unexpected error: {error:?}"
            );
        }
        _ => panic!("expected AuthDialog to remain open with instructions"),
    }

    // 2. With login_args (`has_terminal_login = true`), selecting a terminal method triggers
    //    TerminalExternalAction::AgentLogin instead of RPC `authenticate`.
    app.open_auth_dialog(&methods, true, None);
    let ext = handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        ext,
        Some(TerminalExternalAction::AgentLogin { ref agent_label, .. }) if agent_label == "opencode"
    ));
    match &app.modal {
        Some(ActiveModal::AuthDialog { in_progress, .. }) => {
            assert!(in_progress.is_none());
        }
        _ => panic!("expected AuthDialog to remain open across external login"),
    }
}

#[tokio::test]
async fn permission_modal_hotkeys_y_and_n_select_allow_once_and_reject_only() {
    use super::RunnerEnv;
    use super::keys_modal::handle_modal_key;
    use crate::acp::types::{
        PermissionOption, PermissionOptionKind, PermissionOutcome, PermissionRequest,
        PermissionToolCall,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;
    use tokio::sync::oneshot;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.session_id = "s-live".into();

    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // 1. Pressing 'y' when only AllowAlways is present must NOT select AllowAlways.
    let (tx_always_only, mut rx_always_only) = oneshot::channel();
    app.enqueue_acp_permission(
        PermissionRequest {
            session_id: Some("s-live".into()),
            tool_call: PermissionToolCall {
                title: Some("Only always".into()),
                ..Default::default()
            },
            options: vec![
                PermissionOption {
                    option_id: "always".into(),
                    name: "Allow always".into(),
                    kind: Some(PermissionOptionKind::AllowAlways),
                },
                PermissionOption {
                    option_id: "deny".into(),
                    name: "Reject".into(),
                    kind: Some(PermissionOptionKind::RejectOnce),
                },
            ],
        },
        tx_always_only,
    );
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_some());
    assert!(rx_always_only.try_recv().is_err());

    // Pressing 'n' selects RejectOnce ("deny").
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx_always_only.try_recv(),
        Ok(PermissionOutcome::Selected(ref id)) if id == "deny"
    ));

    // 2. Pressing 'y' when AllowOnce is present selects AllowOnce.
    let (tx_once, mut rx_once) = oneshot::channel();
    app.enqueue_acp_permission(
        PermissionRequest {
            session_id: Some("s-live".into()),
            tool_call: PermissionToolCall {
                title: Some("With allow_once".into()),
                ..Default::default()
            },
            options: vec![
                PermissionOption {
                    option_id: "always".into(),
                    name: "Allow always".into(),
                    kind: Some(PermissionOptionKind::AllowAlways),
                },
                PermissionOption {
                    option_id: "once".into(),
                    name: "Allow once".into(),
                    kind: Some(PermissionOptionKind::AllowOnce),
                },
            ],
        },
        tx_once,
    );
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        rx_once.try_recv(),
        Ok(PermissionOutcome::Selected(ref id)) if id == "once"
    ));
}

#[test]
fn prompt_blocks_respect_runtime_isolation_and_attach_guards() {
    use super::actions::{
        MAX_ATTACH_BYTES, build_attachment_from_path, build_prompt_blocks_for_submit,
    };
    use crate::acp::types::{PromptBlock, PromptCapabilities};

    let (tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.repo = crate::repo::RepoContext::discover(Some(tmp.path())).unwrap();

    // Create sample files inside the test repo (and a .git/config to verify containment).
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("lib.rs"), "pub fn hi() {}\n").unwrap();
    std::fs::write(tmp.path().join("img.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("config"), "secret=token").unwrap();

    // 1. `.git/config` and path traversal are rejected by /attach.
    let caps_all = PromptCapabilities {
        image: true,
        audio: true,
        embedded_context: true,
    };
    assert!(build_attachment_from_path(&app.repo, ".git/config", &caps_all).is_err());
    assert!(build_attachment_from_path(&app.repo, "../outside", &caps_all).is_err());

    // 2. Oversized file exceeds MAX_ATTACH_BYTES.
    let big_path = tmp.path().join("huge.bin");
    std::fs::write(&big_path, vec![b'x'; MAX_ATTACH_BYTES + 1]).unwrap();
    assert!(build_attachment_from_path(&app.repo, "huge.bin", &caps_all).is_err());

    // 3. Valid image attachment succeeds when prompt.image is enabled, fails otherwise.
    assert!(
        build_attachment_from_path(&app.repo, "img.png", &PromptCapabilities::default()).is_err()
    );
    let img_att = build_attachment_from_path(&app.repo, "img.png", &caps_all).unwrap();
    assert!(matches!(img_att.block, PromptBlock::Image { .. }));

    // 4. Staged image attachment is sent alongside MCP repo_read guidance for `@src/lib.rs`.
    app.pending_attachments.push(img_att);
    let (blocks, dropped) = build_prompt_blocks_for_submit(
        &mut app,
        "Check @src/lib.rs and @.git/config",
        "Check @src/lib.rs and @.git/config".into(),
        &caps_all,
    );
    assert!(dropped.is_empty());
    assert!(app.pending_attachments.is_empty());
    assert_eq!(blocks.len(), 2);
    match &blocks[0] {
        PromptBlock::Text { text, .. } => {
            assert!(
                text.ends_with(
                    "[Referenced repository files (read via MCP `repo_read`): src/lib.rs]"
                ),
                "{text}"
            );
        }
        other => panic!("Expected text block, got {other:?}"),
    }
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, PromptBlock::Image { .. }))
    );
}

#[test]
fn runtime_rc_commands_mutate_live_tui_state() {
    use super::commands::execute_runtime_rc_command;
    use crate::rc::commands::parse_command_seq;

    let (tmp, _store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let theme_file = tmp.path().join("live-theme.rc");
    std::fs::write(&theme_file, "color ui_accent \"#224466\"\n").unwrap();

    for raw in [
        "%set message_format = raw",
        "%toggle show_thoughts",
        r#"%bind chat "Ctrl+Y" "%copy code" "Copy code""#,
        r#"%command zap "%clear" "Quick clear""#,
        r##"%color ui_divider "#112233""##,
        &format!(r#"%source "{}""#, theme_file.display()),
    ] {
        let seq = parse_command_seq(raw, "test", 1).unwrap();
        execute_runtime_rc_command(&mut app, &mut runtime_mgr, &seq.0[0]);
    }

    assert_eq!(app.message_format, MessageFormat::Raw);
    assert!(!app.show_thoughts);
    assert!(
        app.keymap
            .entries_for(crate::keybindings::BindContext::Chat)
            .iter()
            .any(|b| b.chord.to_string() == "Ctrl+y")
    );
    assert!(app.commands.contains("zap"));
    assert_eq!(
        app.theme.ui_divider.color(),
        ratatui::style::Color::Rgb(0x11, 0x22, 0x33)
    );
    assert_eq!(
        app.theme.ui_accent.color(),
        ratatui::style::Color::Rgb(0x22, 0x44, 0x66)
    );
}

#[tokio::test]
async fn esc_stays_in_chat_when_idle_and_returns_from_index() {
    use super::{RunnerEnv, handle_key_event};
    use crate::tui::index::IndexMode;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    app.view = AppView::Chat;
    app.items.push(ChatItem::assistant("hello".into()));
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    app.view = AppView::Index;
    app.index.mode = IndexMode::Sessions;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    app.view = AppView::Index;
    app.index.mode = IndexMode::Memories;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);
}

#[tokio::test]
async fn command_minibuffer_ctrl_p_colon_esc_and_index_editing_work() {
    use super::{RunnerEnv, handle_key_event};
    use crate::tui::app::MinibufferKind;
    use crate::tui::index::IndexMode;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    app.view = AppView::Chat;
    app.items.push(ChatItem::assistant("hello".into()));
    app.input = "keep my draft".into();
    app.cursor_chars = app.input.chars().count();

    // Ctrl+x p opens command minibuffer while preserving unsent chat draft.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::Command)
    );
    assert_eq!(app.input, "keep my draft");

    // Esc closes command minibuffer and restores Chat with draft intact.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.minibuffer.is_none());
    assert_eq!(app.view, AppView::Chat);
    assert_eq!(app.input, "keep my draft");

    // Execute `:memories` via Ctrl+x p.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    for ch in "memories".chars() {
        handle_key_event(
            &mut app,
            &mut runtime_mgr,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut logger,
            env,
        )
        .await;
    }
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Memories);
    assert!(app.minibuffer.is_none());

    // `:` in Index opens command minibuffer; first Esc closes it, second returns to Chat.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::Command)
    );
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.minibuffer.is_none());
    assert_eq!(app.view, AppView::Index);

    // `l` opens Limit minibuffer with full cursor editing (Home/insert/Enter).
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::IndexLimit)
    );
    for ch in "foo".chars() {
        handle_key_event(
            &mut app,
            &mut runtime_mgr,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut logger,
            env,
        )
        .await;
    }
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('~'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.index.limit_query, "~k foo");

    // Second Esc in Index returns to Chat.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    // `:q` sets should_quit.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.should_quit);
}

#[tokio::test]
async fn f2_and_f3_toggle_sessions_and_memories_globally() {
    use super::{RunnerEnv, handle_key_event};
    use crate::tui::index::IndexMode;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // Standalone Index (no active chat): F2 stays safely in Sessions.
    app.view = AppView::Index;
    app.index.mode = IndexMode::Sessions;
    app.session_id.clear();
    app.items.clear();
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Sessions);

    // Removed legacy bindings (1, 2, M, Ctrl+B) no longer switch views in Index.
    for key in [
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT),
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
    ] {
        handle_key_event(&mut app, &mut runtime_mgr, key, &mut logger, env).await;
        assert_eq!(
            app.view,
            AppView::Index,
            "unexpected view change for {key:?}"
        );
        assert_eq!(
            app.index.mode,
            IndexMode::Sessions,
            "unexpected mode change for {key:?}"
        );
    }

    // With an active chat: F2/F3 toggle between Chat, Sessions, and Memories.
    app.view = AppView::Chat;
    app.items.push(ChatItem::assistant("hello".into()));

    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Sessions);

    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Memories);

    // Removed `1` binding must not switch back to Sessions from Memories.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Memories);

    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Sessions);

    // Re-pressing F2 in Sessions returns to Chat.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    // Chat -> F3 -> Memories -> F3 -> Chat.
    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Index);
    assert_eq!(app.index.mode, IndexMode::Memories);

    handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert_eq!(app.view, AppView::Chat);

    // Duplicate `memory` alias is removed while `memories` remains.
    assert!(!app.commands.contains("memory"));
    assert!(app.commands.contains("memories"));
}

#[test]
fn cancelled_permission_request_auto_dismisses_and_promotes_next_queued() {
    use crate::acp::types::{PermissionOption, PermissionRequest, PermissionToolCall};

    let mut app = AppState::new_standalone(
        None,
        None,
        "opencode".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        crate::theme::Theme::default(),
        crate::status_bar::StatusBarConfig::default(),
    );
    app.session_id = "s-v2".into();

    let (tx1, rx1) = tokio::sync::oneshot::channel();
    let (_tx2, _rx2) = tokio::sync::oneshot::channel();
    app.enqueue_acp_permission(
        PermissionRequest {
            session_id: Some("s-v2".into()),
            tool_call: PermissionToolCall {
                title: Some("first tool".into()),
                ..Default::default()
            },
            options: vec![PermissionOption {
                option_id: "allow".into(),
                name: "Allow".into(),
                kind: None,
            }],
        },
        tx1,
    );
    app.enqueue_acp_permission(
        PermissionRequest {
            session_id: Some("s-v2".into()),
            tool_call: PermissionToolCall {
                title: Some("second tool".into()),
                ..Default::default()
            },
            options: vec![PermissionOption {
                option_id: "allow".into(),
                name: "Allow".into(),
                kind: None,
            }],
        },
        _tx2,
    );

    // Simulate incoming $/cancel_request dropping reply_rx for the first permission.
    drop(rx1);
    assert!(super::dismiss_expired_permission_modal(&mut app));

    match &app.modal {
        Some(crate::tui::app::ActiveModal::Permission { req, .. }) => {
            assert_eq!(req.tool_call.title.as_deref(), Some("second tool"));
        }
        _ => panic!("expected promoted second Permission modal"),
    }
}

#[test]
fn initial_session_defaults_scope_saved_values_to_owning_agent() {
    use crate::sessions::SessionStartupDefaults;

    let saved = SessionStartupDefaults {
        agent: Some("opencode".into()),
        model: Some("ollama/qwen4:latest".into()),
        mode: Some("build".into()),
        sandbox: None,
    };

    // Matching agent retains saved model and mode only for that agent.
    let same = InitialSessionDefaults::from_startup(None, saved.clone(), Some("opencode"));
    assert_eq!(
        same.model_for_agent("opencode"),
        Some("ollama/qwen4:latest")
    );
    assert_eq!(same.mode_for_agent("opencode"), Some("build"));
    assert_eq!(same.model_for_agent("ollama"), None);
    assert_eq!(same.mode_for_agent("ollama"), None);

    // Explicit CLI --mode overrides saved mode for the owning agent.
    let with_cli =
        InitialSessionDefaults::from_startup(Some("plan".into()), saved.clone(), Some("opencode"));
    assert_eq!(with_cli.mode_for_agent("opencode"), Some("plan"));
    assert_eq!(with_cli.mode_for_agent("ollama"), Some("plan"));
    assert_eq!(
        with_cli.model_for_agent("opencode"),
        Some("ollama/qwen4:latest")
    );
    assert_eq!(with_cli.model_for_agent("ollama"), None);

    // Mismatched agent drops saved model/mode while preserving explicit CLI --mode.
    let different =
        InitialSessionDefaults::from_startup(Some("plan".into()), saved.clone(), Some("ollama"));
    assert_eq!(different.defaults_agent, None);
    assert_eq!(different.saved_mode, None);
    assert_eq!(different.saved_model, None);
    assert_eq!(different.mode_for_agent("ollama"), Some("plan"));
    assert_eq!(different.mode_for_agent("opencode"), Some("plan"));
    assert_eq!(different.model_for_agent("opencode"), None);
    assert_eq!(different.model_for_agent("ollama"), None);

    // No active agent drops saved model/mode while preserving explicit CLI --mode.
    let no_agent = InitialSessionDefaults::from_startup(Some("plan".into()), saved, None);
    assert_eq!(no_agent.defaults_agent, None);
    assert_eq!(no_agent.saved_mode, None);
    assert_eq!(no_agent.saved_model, None);
    assert_eq!(no_agent.mode_for_agent("ollama"), Some("plan"));
    assert_eq!(no_agent.model_for_agent("ollama"), None);
}

#[cfg(unix)]
fn attach_mock_ready_runtime(
    runtime_mgr: &mut RuntimeManager,
    dir: &std::path::Path,
    script_name: &str,
    script_body: &str,
    agent_label: &str,
) -> (RepoContext, Arc<crate::acp::client::AcpClient>) {
    use super::runtime::{RepoRuntime, RuntimeState};
    use crate::acp::types::{AgentCapabilities, InitializeResult};
    use crate::checkpoint::CheckpointManager;
    use crate::mcp::gate::McpPermissionPolicy;
    use crate::sandbox::new_shared_sandbox;
    use tokio::sync::Mutex;

    let repo = RepoContext::discover(Some(dir)).unwrap();
    let (client, event_rx) = spawn_mock_acp_client(dir, script_name, script_body);
    let (approval_tx, mcp_approval_rx) = mpsc::channel(64);
    let (mcp_tool_tx, mcp_tool_rx) = mpsc::channel(64);
    runtime_mgr.agent_label = agent_label.into();
    runtime_mgr.state = RuntimeState::Ready(Box::new(RepoRuntime {
        repo: repo.clone(),
        agent_label: agent_label.into(),
        runtime_kind: AgentRuntime::Ollama,
        client: Arc::clone(&client),
        event_rx,
        mcp_approval_rx,
        mcp_tool_rx,
        init: InitializeResult {
            protocol_version: 1,
            agent_info: None,
            agent_capabilities: AgentCapabilities::default(),
            auth_methods: vec![],
        },
        attached_servers: vec![],
        mcp_label: "http".into(),
        mcp_server: None,
        mcp_call_count: None,
        checkpoints: Arc::new(Mutex::new(CheckpointManager::new(Arc::new(repo.clone())))),
        sandbox: new_shared_sandbox(None),
        sandbox_state: None,
        sandbox_platform: None,
        approval_tx,
        mcp_tool_tx,
        mcp_policy: Arc::new(std::sync::RwLock::new(McpPermissionPolicy::default())),
    }));
    (repo, client)
}

#[cfg(unix)]
fn mock_session_new_ollama_script(req_log: &std::path::Path, extra: &str) -> String {
    format!(
        concat!(
            "IFS= read -r r1\n",
            "printf '%s\\n' \"$r1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"sessionId\":\"s-ollama\",\"configOptions\":[",
            "{{\"id\":\"model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"qwen4:latest\",\"options\":[{{\"value\":\"qwen4:latest\",\"name\":\"qwen4:latest\"}}]}}",
            "]}}}}'\n",
            "{}",
            "IFS= read -r _hold || true\n",
        ),
        req_log.display(),
        extra,
    )
}

#[cfg(unix)]
fn create_saved_session(
    store: &SessionStore,
    id: &str,
    repo: &RepoContext,
    agent: &str,
    model: &str,
    mode: &str,
) -> crate::sessions::LoadedSession {
    store
        .create_session(&crate::sessions::CreateSessionParams {
            id: id.into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: repo.repo_name(),
            git_branch: String::new(),
            agent: agent.into(),
            model: model.into(),
            mode: mode.into(),
            sandbox: String::new(),
            acp_session_id: "s-prev".into(),
            title: "Test".into(),
            ts: 1,
        })
        .unwrap();
    store.load_session(id).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn attach_existing_skips_model_and_mode_restore_across_agents() {
    use super::actions::run_pending_chat_action;
    use super::{PendingChatAction, RunnerEnv};

    let (_tmp_store, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let tmp = tempfile::tempdir().unwrap();
    let req_log = tmp.path().join("cross-agent.jsonl");
    let script = mock_session_new_ollama_script(&req_log, "");
    let (repo, client) = attach_mock_ready_runtime(
        &mut runtime_mgr,
        tmp.path(),
        "mock-cross.sh",
        &script,
        "ollama",
    );
    app.agent_label = "ollama".into();

    let loaded = create_saved_session(
        &store,
        "20260101-000001-cross",
        &repo,
        "opencode",
        "ollama/qwen4:latest",
        "build",
    );
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    run_pending_chat_action(
        PendingChatAction::AttachExisting {
            loaded: Box::new(loaded),
        },
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        env,
    )
    .await;
    client.shutdown().await;

    assert_eq!(app.current_model, "qwen4:latest");
    assert!(!app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Failed to restore model")
    )));
    let reloaded = store.load_session("20260101-000001-cross").unwrap();
    assert_eq!(reloaded.last_agent.as_deref(), Some("ollama"));
    assert_eq!(reloaded.last_model.as_deref(), Some("qwen4:latest"));

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&req_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["method"], "session/new");
}

#[cfg(unix)]
#[tokio::test]
async fn new_and_continue_session_skip_other_agent_defaults() {
    use super::actions::run_pending_chat_action;
    use super::{PendingChatAction, RunnerEnv};

    let opencode_defaults = InitialSessionDefaults {
        cli_mode: None,
        defaults_agent: Some("opencode".into()),
        saved_mode: Some("build".into()),
        saved_model: Some("ollama/qwen4:latest".into()),
    };
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();

    for is_continue in [false, true] {
        let (_tmp_store, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
            test_runtime_and_app(MessageFormat::Markdown);
        let tmp = tempfile::tempdir().unwrap();
        let req_log = tmp.path().join("defaults.jsonl");
        let script = mock_session_new_ollama_script(&req_log, "");
        let (_repo, client) = attach_mock_ready_runtime(
            &mut runtime_mgr,
            tmp.path(),
            "mock-defaults.sh",
            &script,
            "ollama",
        );
        app.agent_label = "ollama".into();
        let env = RunnerEnv {
            store: &store,
            sess_cfg: &sess_cfg,
            mem_cfg: &mem_cfg,
            initial_defaults: &opencode_defaults,
            interactive_shell: None,
            sandboxes: &sandboxes,
        };
        let action = if is_continue {
            PendingChatAction::ContinueCurrentSession(Box::new(
                crate::tui::runner::ContinueSessionParams {
                    was_persisted: false,
                    deferred_tags: vec![],
                    handoff_from_agent: Some("opencode".into()),
                    restore_mode: None,
                    restore_model: None,
                    resume_acp_session_id: None,
                    auto_send_prompt: None,
                },
            ))
        } else {
            PendingChatAction::NewSession {
                parent_session_id: None,
                replay_context: None,
                title: String::new(),
            }
        };

        run_pending_chat_action(action, &mut app, &mut runtime_mgr, &mut logger, env).await;
        client.shutdown().await;

        assert_eq!(app.current_model, "qwen4:latest");
        assert!(!app.items.iter().any(|item| matches!(
            item,
            ChatItem::SystemNotice(msg) if msg.contains("Failed to restore model")
        )));
        let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&req_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["method"], "session/new");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn attach_existing_preserves_active_model_on_restore_failure_and_skips_matching() {
    use super::actions::run_pending_chat_action;
    use super::{PendingChatAction, RunnerEnv};

    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();

    // 1. Failing restore keeps the active model and heals the persisted metadata.
    let (_tmp_store, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let tmp = tempfile::tempdir().unwrap();
    let req_log = tmp.path().join("restore-fail.jsonl");
    let extra = format!(
        concat!(
            "IFS= read -r r2\n",
            "printf '%s\\n' \"$r2\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{{\"code\":-32603,\"message\":\"model not found\"}}}}'\n",
            "IFS= read -r r3\n",
            "printf '%s\\n' \"$r3\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":-32603,\"message\":\"model not found\"}}}}'\n",
        ),
        req_log.display(),
        req_log.display(),
    );
    let script = mock_session_new_ollama_script(&req_log, &extra);
    let (repo, client) = attach_mock_ready_runtime(
        &mut runtime_mgr,
        tmp.path(),
        "mock-fail.sh",
        &script,
        "ollama",
    );
    app.agent_label = "ollama".into();

    let loaded = create_saved_session(
        &store,
        "20260101-000002-fail",
        &repo,
        "ollama",
        "ollama/qwen4:latest",
        "",
    );
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    run_pending_chat_action(
        PendingChatAction::AttachExisting {
            loaded: Box::new(loaded),
        },
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        env,
    )
    .await;
    client.shutdown().await;

    assert_eq!(app.current_model, "qwen4:latest");
    assert!(app.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Failed to restore model 'ollama/qwen4:latest'")
    )));
    let reloaded = store.load_session("20260101-000002-fail").unwrap();
    assert_eq!(reloaded.last_model.as_deref(), Some("qwen4:latest"));

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&req_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0]["method"], "session/new");
    assert_eq!(reqs[1]["method"], "session/set_config_option");
    assert_eq!(reqs[2]["method"], "session/set_model");

    // 2. Same-agent resume with matching active model skips redundant RPCs.
    let (_tmp_store2, store2, mut app2, mut runtime_mgr2, mut logger2, _boot_rx2) =
        test_runtime_and_app(MessageFormat::Markdown);
    let tmp2 = tempfile::tempdir().unwrap();
    let req_log2 = tmp2.path().join("restore-match.jsonl");
    let script2 = mock_session_new_ollama_script(&req_log2, "");
    let (repo2, client2) = attach_mock_ready_runtime(
        &mut runtime_mgr2,
        tmp2.path(),
        "mock-match.sh",
        &script2,
        "ollama",
    );
    app2.agent_label = "ollama".into();

    let loaded2 = create_saved_session(
        &store2,
        "20260101-000003-match",
        &repo2,
        "ollama",
        "qwen4:latest",
        "",
    );
    let env2 = RunnerEnv {
        store: &store2,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    run_pending_chat_action(
        PendingChatAction::AttachExisting {
            loaded: Box::new(loaded2),
        },
        &mut app2,
        &mut runtime_mgr2,
        &mut logger2,
        env2,
    )
    .await;
    client2.shutdown().await;

    assert_eq!(app2.current_model, "qwen4:latest");
    assert!(!app2.items.iter().any(|item| matches!(
        item,
        ChatItem::SystemNotice(msg) if msg.contains("Failed to restore model")
    )));
    let reqs2: Vec<serde_json::Value> = std::fs::read_to_string(&req_log2)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs2.len(), 1);
    assert_eq!(reqs2[0]["method"], "session/new");
}

#[test]
fn handle_mouse_event_isolates_scroll_inside_open_modals() {
    use crate::acp::types::{PermissionRequest, PermissionToolCall};
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    let (_tmp, store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.max_scroll = 20;
    app.scroll_offset = 20;
    app.auto_scroll = true;

    let scroll_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };

    // Permission modal swallows wheel scroll so background chat stays pinned.
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall {
                tool_call_id: None,
                title: Some("sandbox_exec".into()),
                kind: None,
                status: None,
                raw_input: None,
                locations: Vec::new(),
                text_content: None,
                diffs: Vec::new(),
            },
            options: Vec::new(),
        },
        reply: None,
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    super::handle_mouse_event(&mut app, scroll_up, &store);
    assert_eq!(app.scroll_offset, 20);
    assert!(app.auto_scroll);

    // Help modal scrolls help_scroll without touching the chat transcript.
    app.modal = Some(ActiveModal::Help);
    app.help_scroll.offset = 0;
    super::handle_mouse_event(&mut app, scroll_down, &store);
    assert_eq!(app.help_scroll.offset, 3);
    super::handle_mouse_event(&mut app, scroll_up, &store);
    assert_eq!(app.help_scroll.offset, 0);
    assert_eq!(app.scroll_offset, 20);
    assert!(app.auto_scroll);

    // DetailViewer scrolls its own offset without touching the chat transcript.
    app.modal = Some(ActiveModal::DetailViewer {
        title: "Details".into(),
        subtitle: String::new(),
        body: "line".into(),
        scroll: 0,
    });
    super::handle_mouse_event(&mut app, scroll_down, &store);
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::DetailViewer { scroll: 3, .. })
    ));
    super::handle_mouse_event(&mut app, scroll_up, &store);
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::DetailViewer { scroll: 0, .. })
    ));
    assert_eq!(app.scroll_offset, 20);
    assert!(app.auto_scroll);

    // With no modal open, scrolling up scrolls the chat transcript and disables auto_scroll.
    app.modal = None;
    super::handle_mouse_event(&mut app, scroll_up, &store);
    assert_eq!(app.scroll_offset, 17);
    assert!(!app.auto_scroll);
}

#[tokio::test]
async fn plan_viewer_keys_mouse_isolation_and_event_persistence() {
    use crate::acp::client::AcpEvent;
    use crate::acp::types::{PlanContent, PlanEntry, PlanUpdate, SessionUpdate};
    use crate::sessions::{CreateSessionParams, SessionLogger};
    use crate::tui::app::ActiveModal;
    use crate::tui::runner::RunnerEnv;
    use crate::tui::runner::keys_modal::handle_modal_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use std::collections::BTreeMap;

    let (tmp, store, mut app, mut runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let mut logger = Some(
        SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: "s-plan".into(),
                parent_session_id: None,
                repo_root: tmp.path().to_string_lossy().into_owned(),
                repo_name: "repo".into(),
                git_branch: "main".into(),
                agent: "mock".into(),
                model: "m1".into(),
                mode: "plan".into(),
                sandbox: String::new(),
                acp_session_id: "acp-1".into(),
                title: "Plan test".into(),
                ts: 1000,
            },
        )
        .unwrap(),
    );
    app.session_id = "acp-1".into();

    // Events persist PlanUpdate and PlanRemoved into SQLite while updating app.plans.
    super::events::handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-1".into()),
            update: SessionUpdate::PlanUpdate(PlanUpdate {
                plan_id: "p1".into(),
                content: PlanContent::Items {
                    entries: vec![PlanEntry {
                        content: "Step A".into(),
                        status: Some("in_progress".into()),
                        priority: None,
                    }],
                },
            }),
        },
        &mut logger,
    );
    super::events::handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-1".into()),
            update: SessionUpdate::PlanUpdate(PlanUpdate {
                plan_id: "p2".into(),
                content: PlanContent::Markdown {
                    path: Some("PLAN.md".into()),
                    content: "- [ ] One".into(),
                },
            }),
        },
        &mut logger,
    );
    super::events::handle_acp_event(
        &mut app,
        AcpEvent::SessionUpdate {
            session_id: Some("acp-1".into()),
            update: SessionUpdate::PlanRemoved {
                plan_id: "p1".into(),
            },
        },
        &mut logger,
    );
    let loaded = store.load_session("s-plan").unwrap();
    assert_eq!(loaded.plans.len(), 2);
    assert!(loaded.plans[0].completed);
    assert!(!loaded.plans[1].completed);

    // PlanViewer key handling: Tab / BackTab / digit jump / q close.
    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };
    app.open_plan_viewer();
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 1,
            scroll: 0
        })
    ));
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 0,
            scroll: 0
        })
    ));
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 1,
            scroll: 0
        })
    ));
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 0,
            scroll: 0
        })
    ));

    // Mouse wheel scrolls PlanViewer without touching transcript scroll_offset.
    app.scroll_offset = 10;
    app.auto_scroll = true;
    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 10,
        modifiers: KeyModifiers::NONE,
    };
    super::handle_mouse_event(&mut app, scroll_down, &store);
    assert!(matches!(
        app.modal,
        Some(ActiveModal::PlanViewer {
            selected_plan: 0,
            scroll: 3
        })
    ));
    assert_eq!(app.scroll_offset, 10);
    assert!(app.auto_scroll);

    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn elicitation_form_and_url_modal_keys_paste_and_expiration() {
    use crate::acp::elicitation::{
        ElicitationField, ElicitationFieldKind, ElicitationMode, ElicitationOption,
        ElicitationOutcome, ElicitationRequest, ElicitationStringFormat, ElicitationValue,
    };
    use crate::tui::app::{ActiveModal, ElicitationModalKind, FormFocus};
    use crate::tui::runner::RunnerEnv;
    use crate::tui::runner::keys_modal::handle_modal_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.session_id = "s-elicit".into();
    let sess_cfg = crate::config::SessionsConfig::default();
    let mem_cfg = crate::config::MemoryConfig::default();
    let defaults = crate::tui::runner::InitialSessionDefaults::default();
    let sandboxes = BTreeMap::new();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &defaults,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // Form modal: validation jump, paste, toggle boolean, multi-select, Ctrl+S submit.
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.enqueue_acp_elicitation(
        ElicitationRequest {
            session_id: Some("s-elicit".into()),
            tool_call_id: None,
            request_id: None,
            message: "Configure".into(),
            mode: ElicitationMode::Form {
                fields: vec![
                    ElicitationField {
                        name: "email".into(),
                        title: "Email".into(),
                        description: None,
                        required: true,
                        kind: ElicitationFieldKind::Text {
                            format: Some(ElicitationStringFormat::Email),
                            min_length: None,
                            max_length: None,
                            default: None,
                        },
                    },
                    ElicitationField {
                        name: "ok".into(),
                        title: "OK".into(),
                        description: None,
                        required: false,
                        kind: ElicitationFieldKind::Boolean {
                            default: Some(false),
                        },
                    },
                    ElicitationField {
                        name: "tags".into(),
                        title: "Tags".into(),
                        description: None,
                        required: false,
                        kind: ElicitationFieldKind::MultiSelect {
                            options: vec![ElicitationOption {
                                value: "a".into(),
                                label: "A".into(),
                            }],
                            min_items: None,
                            max_items: None,
                            default: vec![],
                        },
                    },
                ],
            },
        },
        tx,
    );

    // Ctrl+S while empty stays open and reports error on field 0.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(s)) if s.error.is_some()
    ));

    // Paste valid email into focused text buffer.
    super::handle_paste_event(&mut app, "user@example.com");
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(s)) if s.error.is_none()
    ));

    // Tab to boolean, Space to toggle true.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;

    // Tab to multi-select, Space to check option "a".
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;

    // Ctrl+S submits and closes modal.
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
    let ElicitationOutcome::Accept {
        content: Some(content),
    } = rx.try_recv().unwrap()
    else {
        panic!("expected Accept with content");
    };
    assert_eq!(
        content.get("email"),
        Some(&ElicitationValue::String("user@example.com".into()))
    );
    assert_eq!(content.get("ok"), Some(&ElicitationValue::Bool(true)));
    assert_eq!(
        content.get("tags"),
        Some(&ElicitationValue::StringArray(vec!["a".into()]))
    );

    // URL modal: Decline sends Decline; expired modal auto-dismisses.
    let (tx_u, mut rx_u) = tokio::sync::oneshot::channel();
    app.enqueue_acp_elicitation(
        ElicitationRequest {
            session_id: Some("s-elicit".into()),
            tool_call_id: None,
            request_id: None,
            message: "Open link".into(),
            mode: ElicitationMode::Url {
                elicitation_id: "el-u".into(),
                url: "https://example.com/auth".into(),
                host_display: "example.com".into(),
            },
        },
        tx_u,
    );
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(s)) if matches!(&s.kind, ElicitationModalKind::Url(_))
    ));
    handle_modal_key(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    assert!(app.modal.is_none());
    assert_eq!(rx_u.try_recv().unwrap(), ElicitationOutcome::Decline);

    // Expired elicitation modal is dismissed by dismiss_expired_permission_modal.
    let (tx_exp, rx_exp) = tokio::sync::oneshot::channel();
    app.enqueue_acp_elicitation(
        ElicitationRequest {
            session_id: Some("s-elicit".into()),
            tool_call_id: None,
            request_id: None,
            message: "Cancelled".into(),
            mode: ElicitationMode::Form { fields: vec![] },
        },
        tx_exp,
    );
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::Elicitation(s))
            if matches!(&s.kind, ElicitationModalKind::Form(f) if f.focus == FormFocus::Action(crate::tui::app::ElicitationAction::Accept))
    ));
    drop(rx_exp);
    assert!(super::dismiss_expired_permission_modal(&mut app));
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn root_sandbox_exec_permission_modal_only_offers_allow_once() {
    use super::build_mcp_permission_modal;
    use crate::mcp::gate::{McpApprovalRequest, McpApprovalTarget, McpPermissionPolicy};
    use crate::sandbox::{SandboxDriverKind, SandboxExecUser};
    use crate::tui::ui::ActiveModal;
    use std::sync::RwLock;
    use tokio::sync::oneshot;

    let policy = Arc::new(RwLock::new(McpPermissionPolicy::default()));
    let (tx, _rx) = oneshot::channel();
    let (expired_tx, _expired_rx) = mpsc::channel(64);
    let modal = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "sandbox_exec".into(),
            title: "Run as ROOT".into(),
            preview: "apt-get update".into(),
            target: McpApprovalTarget::SandboxExec {
                sandbox_name: "fedora".into(),
                driver: SandboxDriverKind::Podman,
                run_as: SandboxExecUser::Root,
                rel_cwd: ".".into(),
                argv: vec!["apt-get".into(), "update".into()],
            },
        },
        tx,
        policy,
        expired_tx,
    );
    let ActiveModal::Permission { req, .. } = modal else {
        panic!("expected permission modal");
    };
    let ids: Vec<&str> = req.options.iter().map(|o| o.option_id.as_str()).collect();
    assert_eq!(ids, vec!["allow", "deny", "deny_reason"]);
}

#[tokio::test]
async fn empty_pickers_and_auth_dialog_ignore_other_keys_and_close_cleanly() {
    use super::RunnerEnv;
    use super::keys_modal::handle_modal_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.available_modes.clear();
    app.available_models.clear();
    app.config_options.clear();
    app.available_agents.clear();
    app.available_sandboxes.clear();
    app.ref_options.clear();

    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    let openers: [fn(&mut AppState); 7] = [
        AppState::open_mode_picker,
        AppState::open_model_picker,
        AppState::open_config_picker,
        AppState::open_agent_picker,
        AppState::open_sandbox_picker,
        AppState::open_refs_picker,
        |a| a.open_empty_auth_dialog("ACP agent is not connected."),
    ];

    for close_key in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
        for open in openers {
            app.items.clear();
            open(&mut app);
            assert!(app.modal.is_some());

            // Non-close keys leave empty modal open without activating filter or emitting notices.
            for ignored in [KeyCode::Char('j'), KeyCode::Char('/'), KeyCode::Char('x')] {
                handle_modal_key(
                    &mut app,
                    &mut runtime_mgr,
                    KeyEvent::new(ignored, KeyModifiers::NONE),
                    &mut logger,
                    env,
                )
                .await;
                assert!(app.modal.is_some(), "modal closed on {ignored:?}");
                assert!(app.items.is_empty(), "unexpected notice on {ignored:?}");
            }

            handle_modal_key(
                &mut app,
                &mut runtime_mgr,
                KeyEvent::new(close_key, KeyModifiers::NONE),
                &mut logger,
                env,
            )
            .await;
            assert!(app.modal.is_none(), "modal stayed open on {close_key:?}");
            assert!(app.items.is_empty(), "unexpected notice on {close_key:?}");
        }
    }
}

#[tokio::test]
async fn plan_popup_plan_toggle_and_set_plan_banner_mode_execute_live() {
    use super::RunnerEnv;
    use super::commands::execute_command_seq;
    use crate::config::PlanBannerMode;
    use crate::rc::commands::{CommandLineAction, parse_command_line};
    use crate::tui::app::ActiveModal;
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.view = AppView::Chat;
    app.commands = crate::config::AppConfig::default().commands;

    let sandboxes = BTreeMap::new();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    // :plan-popup opens the PlanViewer modal.
    let CommandLineAction::RunCommands(seq) =
        parse_command_line("plan-popup", &app.commands).unwrap()
    else {
        panic!("expected RunCommands");
    };
    execute_command_seq(&mut app, &mut runtime_mgr, &seq, &mut logger, env).await;
    assert!(matches!(app.modal, Some(ActiveModal::PlanViewer { .. })));
    app.modal = None;

    // :plan-toggle cycles Compact -> Expanded -> Hidden -> Compact.
    assert_eq!(app.plan_banner_mode, PlanBannerMode::Compact);
    let CommandLineAction::RunCommands(toggle_seq) =
        parse_command_line("plan-toggle", &app.commands).unwrap()
    else {
        panic!("expected RunCommands");
    };
    execute_command_seq(&mut app, &mut runtime_mgr, &toggle_seq, &mut logger, env).await;
    assert_eq!(app.plan_banner_mode, PlanBannerMode::Expanded);

    // :set plan_banner_mode = hidden applies live.
    let CommandLineAction::EvalRc(rc_line) =
        parse_command_line("set plan_banner_mode = hidden", &app.commands).unwrap()
    else {
        panic!("expected EvalRc");
    };
    super::commands::eval_runtime_rc_line(&mut app, &mut runtime_mgr, &rc_line, None);
    assert_eq!(app.plan_banner_mode, PlanBannerMode::Hidden);
    assert!(
        !app.items.iter().any(|i| matches!(
            i,
            ChatItem::SystemNotice(msg) if msg.contains("Startup-only")
        )),
        "plan_banner_mode should apply live"
    );

    // :login when disconnected opens empty AuthDialog with explanation.
    let CommandLineAction::RunCommands(login_seq) =
        parse_command_line("login", &app.commands).unwrap()
    else {
        panic!("expected RunCommands");
    };
    execute_command_seq(&mut app, &mut runtime_mgr, &login_seq, &mut logger, env).await;
    assert!(matches!(
        &app.modal,
        Some(ActiveModal::AuthDialog {
            methods,
            has_terminal_login: false,
            empty_message: Some(msg),
            ..
        }) if methods.is_empty() && msg.contains("not connected")
    ));
}

#[tokio::test]
async fn runner_mouse_key_paste_permission_and_expiry_handlers() {
    use super::{
        build_mcp_permission_modal, build_mcp_permission_options, cancel_active_turn,
        dismiss_expired_permission_modal, handle_key_event, handle_mouse_event, handle_paste_event,
        handle_sandbox_start_error, refresh_agent_picker_catalog,
    };
    use crate::acp::types::{PermissionOptionKind, PermissionRequest, PermissionToolCall};
    use crate::mcp::gate::{
        McpApprovalDecision, McpApprovalRequest, McpApprovalTarget, McpPermissionPolicy,
    };
    use crate::sandbox::{SandboxDriverKind, SandboxExecUser, SandboxStartError};
    use crate::tui::app::{ActiveModal, AgentBuildModalState, AgentBuildPhase, MemoryEditorState};
    use crate::tui::picker_filter::PickerFilter;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use tokio::sync::{mpsc, oneshot};

    let (_tmp, store, mut app, mut mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = std::collections::BTreeMap::new();
    let env = super::RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    let scroll = |kind| MouseEvent {
        kind,
        column: 5,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };

    // Mouse scrolling inside modals
    app.modal = Some(ActiveModal::Help);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollDown), &store);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollUp), &store);
    app.modal = Some(ActiveModal::DetailViewer {
        title: "t".into(),
        subtitle: "s".into(),
        body: "b".into(),
        scroll: 0,
    });
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollDown), &store);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollUp), &store);
    app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
        recipe_id: "opencode",
        preset_name: "oc".into(),
        image: "img".into(),
        containerfile_source: "gen".into(),
        upgrade: false,
        phase: AgentBuildPhase::Building,
        log_path: _tmp.path().join("b.log"),
        output_lines: Vec::new(),
        scroll: 0,
    }));
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollDown), &store);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollUp), &store);
    app.modal = None;

    // Mouse scrolling in chat & index views
    app.view = AppView::Chat;
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollUp), &store);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollDown), &store);
    app.view = AppView::Index;
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollUp), &store);
    handle_mouse_event(&mut app, scroll(MouseEventKind::ScrollDown), &store);

    // handle_paste_event in MemoryEditor, minibuffer, and chat input
    app.modal = Some(ActiveModal::MemoryEditor(MemoryEditorState::new_blank(
        _tmp.path().to_path_buf(),
        "demo".into(),
    )));
    handle_paste_event(&mut app, "hello\x1b[31m\r\nworld");
    app.modal = None;
    app.open_command_minibuffer();
    handle_paste_event(&mut app, "hel");
    app.close_minibuffer();
    app.view = AppView::Chat;
    handle_paste_event(&mut app, "pasted text");
    assert!(app.input.contains("pasted text"));

    // handle_key_event: plain text, minibuffer, modal, QuitOrCancel
    handle_key_event(
        &mut app,
        &mut mgr,
        KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE),
        &mut logger,
        env,
    )
    .await;
    app.start_turn();
    handle_key_event(
        &mut app,
        &mut mgr,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;
    assert!(!app.is_generating);
    cancel_active_turn(&mut app, &mgr, &mut logger, "cancelled".into());

    // handle_sandbox_start_error both without and with open modal
    app.sandbox_name = Some("fedora".into());
    app.modal = None;
    handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "podman missing:\ninstall it".into(),
        },
        &mut app,
    );
    assert!(matches!(app.modal, Some(ActiveModal::SandboxError { .. })));
    handle_sandbox_start_error(
        SandboxStartError {
            name: "fedora".into(),
            message: "queued".into(),
        },
        &mut app,
    );
    assert!(app.pending_sandbox_error.is_some());
    app.modal = None;

    // dismiss_expired_permission_modal on dropped reply sender
    let (tx, rx) = oneshot::channel();
    drop(rx);
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall {
                tool_call_id: None,
                title: Some("t".into()),
                kind: None,
                status: None,
                raw_input: None,
                locations: Vec::new(),
                text_content: None,
                diffs: Vec::new(),
            },
            options: Vec::new(),
        },
        reply: Some(tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    assert!(dismiss_expired_permission_modal(&mut app));
    assert!(app.modal.is_none());

    // build_mcp_permission_options across all targets
    let (opts_local, rules_local) = build_mcp_permission_options(&McpApprovalTarget::SandboxExec {
        sandbox_name: "local".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        rel_cwd: String::new(),
        argv: vec!["cargo".into(), "test".into()],
    });
    assert!(opts_local.len() >= 4);
    assert!(!rules_local.is_empty());

    let (opts_root, rules_root) = build_mcp_permission_options(&McpApprovalTarget::SandboxExec {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::Root,
        rel_cwd: String::new(),
        argv: vec!["id".into()],
    });
    assert_eq!(opts_root.len(), 3);
    assert!(rules_root.is_empty());

    let (opts_podman, _) = build_mcp_permission_options(&McpApprovalTarget::SandboxExec {
        sandbox_name: "fedora".into(),
        driver: SandboxDriverKind::Podman,
        run_as: SandboxExecUser::User,
        rel_cwd: String::new(),
        argv: vec!["make".into(), "-j4".into()],
    });
    assert!(
        opts_podman
            .iter()
            .any(|o| o.option_id == "allow_sandbox_all")
    );

    let (opts_edit, _) = build_mcp_permission_options(&McpApprovalTarget::RepoEdit {
        rel_paths: vec!["src/main.rs".into()],
    });
    assert!(opts_edit.iter().any(|o| o.option_id == "allow_file"));
    let _ = build_mcp_permission_options(&McpApprovalTarget::Generic);

    // build_mcp_permission_modal resolves allow decision
    let (mcp_tx, mcp_rx) = oneshot::channel::<McpApprovalDecision>();
    let (exp_tx, _exp_rx) = mpsc::channel(64);
    let policy = Arc::new(std::sync::RwLock::new(McpPermissionPolicy::default()));
    let modal = build_mcp_permission_modal(
        McpApprovalRequest {
            tool_name: "repo_edit".into(),
            title: "Edit file".into(),
            preview: "diff".into(),
            target: McpApprovalTarget::RepoEdit {
                rel_paths: vec!["a.rs".into()],
            },
        },
        mcp_tx,
        policy,
        exp_tx,
    );
    if let ActiveModal::Permission { reply, .. } = modal {
        reply
            .unwrap()
            .send(crate::acp::types::PermissionOutcome::Selected(
                "allow".into(),
            ))
            .unwrap();
    }
    assert!(matches!(
        mcp_rx.await.unwrap(),
        McpApprovalDecision::Approved
    ));
    let _ = PermissionOptionKind::AllowOnce;

    // refresh_agent_picker_catalog with filter query
    app.modal = Some(ActiveModal::AgentPicker {
        filter: PickerFilter::new(0),
    });
    refresh_agent_picker_catalog(&mut app, &mgr);
    if let Some(ActiveModal::AgentPicker { filter }) = &mut app.modal {
        filter.query = "open".into();
    }
    refresh_agent_picker_catalog(&mut app, &mgr);
}

#[test]
fn prepare_resumed_app_covers_existing_missing_repo_and_agent_resolution() {
    use super::{ResumeSpec, TuiUiConfig, prepare_resumed_app};
    use crate::sessions::{CreateSessionParams, SessionLogger, SessionRecord};

    let (repo_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "")]);
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path().join("sessions.db")).unwrap();

    let mut agents = std::collections::BTreeMap::new();
    agents.insert(
        "opencode".into(),
        AgentPreset::podman(
            "ghcr.io/anomalyco/opencode:latest",
            "opencode",
            vec!["acp".into()],
        ),
    );
    agents.insert(
        "agy".into(),
        AgentPreset::podman("localhost/agy:latest", "agy", vec!["acp".into()]),
    );
    let ui_cfg = TuiUiConfig {
        keymap: crate::config::AppConfig::default().keymap,
        commands: crate::config::AppConfig::default().commands,
        theme: Theme::default(),
        status_bar: StatusBarConfig::default(),
        show_thoughts: true,
        collapse_tools: false,
        notify_mode: crate::config::NotifyMode::Off,
        window_title: true,
        mouse: true,
        plan_banner_mode: crate::config::PlanBannerMode::Compact,
        default_message_format: MessageFormat::Markdown,
        edit_preview_lines: 10,
        search_preview_lines: 10,
        clipboard_command: None,
        interactive_shell: None,
        agents,
        container_build: crate::agents::build_config::AgentBuildConfig::default(),
        sourced_globs: Vec::new(),
        sandboxes: std::collections::BTreeMap::new(),
        loop_guard: crate::loop_guard::LoopGuardConfig::default(),
    };

    let sid_ok = "1700000000-prep0001";
    let mut l1 = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: sid_ok.into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: "demo".into(),
            git_branch: "master".into(),
            agent: "agy".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-1".into(),
            title: "Saved".into(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    l1.append(&SessionRecord::UserMessage {
        ts: 1_700_000_001,
        text: "hello".into(),
    })
    .unwrap();

    let mut agent_label = "opencode".to_string();
    let mut preset = ui_cfg.agents.get("opencode").cloned();
    let (app, _loaded, target) = prepare_resumed_app(
        &store,
        ResumeSpec {
            session_id: sid_ok,
            fallback_repo: Some(&repo),
            cwd_repo: Some(&repo),
            explicit_agent_override: false,
        },
        &mut agent_label,
        &mut preset,
        "http".into(),
        &ui_cfg,
    )
    .unwrap();
    assert_eq!(agent_label, "agy");
    assert!(!app.read_only);
    assert!(target.is_some());

    // Missing repo -> read-only
    let sid_gone = "1700000000-prep0002";
    let mut l2 = SessionLogger::create_new(
        &store,
        &CreateSessionParams {
            id: sid_gone.into(),
            parent_session_id: None,
            repo_root: "/nonexistent/devacp-prep-missing".into(),
            repo_name: "gone".into(),
            git_branch: "main".into(),
            agent: "deleted".into(),
            model: "m1".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp-2".into(),
            title: String::new(),
            ts: 1_700_000_000,
        },
    )
    .unwrap();
    l2.append(&SessionRecord::UserMessage {
        ts: 1_700_000_001,
        text: "old".into(),
    })
    .unwrap();
    let (app_ro, _, target_ro) = prepare_resumed_app(
        &store,
        ResumeSpec {
            session_id: sid_gone,
            fallback_repo: None,
            cwd_repo: None,
            explicit_agent_override: false,
        },
        &mut agent_label,
        &mut preset,
        "off".into(),
        &ui_cfg,
    )
    .unwrap();
    assert!(app_ro.read_only);
    assert!(target_ro.is_none());
    let _ = repo_dir;
}

#[tokio::test]
async fn chat_readline_keys_ctrl_x_chords_and_custom_rebinds_work_end_to_end() {
    use super::{RunnerEnv, handle_key_event};
    use crate::config::{AppConfig, MemoryConfig, SessionsConfig};
    use crate::tui::app::{ChatFocus, MinibufferKind};
    use crate::tui::runner::terminal::TerminalExternalAction;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr) = crate::test_support::setup_runner_harness();
    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let mut logger = None;
    let env = RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &crate::test_support::EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    async fn send(
        app: &mut AppState,
        rm: &mut RuntimeManager,
        lg: &mut Option<SessionLogger>,
        k: KeyEvent,
        env: RunnerEnv<'_>,
    ) -> Option<TerminalExternalAction> {
        handle_key_event(app, rm, k, lg, env).await
    }

    app.view = AppView::Chat;
    app.chat_focus = ChatFocus::Input;
    app.input_history = vec!["prev prompt".into()];
    app.input = "foo bar @src/a.rs".into();
    app.cursor_chars = app.input.chars().count();

    // Ctrl+Backspace kills subword segment; Ctrl+w kills whitespace word.
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.input, "foo bar @src/a.");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('w'), env).await;
    assert_eq!(app.input, "foo bar ");

    // Ctrl+a, Ctrl+e, Ctrl+b, Ctrl+f, Ctrl+Left, Ctrl+Right, Ctrl+Home, Ctrl+End.
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('a'), env).await;
    assert_eq!(app.cursor_chars, 0);
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('f'), env).await;
    assert_eq!(app.cursor_chars, 1);
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('b'), env).await;
    assert_eq!(app.cursor_chars, 0);
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.cursor_chars, 3);
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.cursor_chars, 0);
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('e'), env).await;
    assert_eq!(app.cursor_chars, 8);
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.cursor_chars, 0);
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.cursor_chars, 8);

    // Ctrl+Delete kills forward word; Ctrl+h backspaces; Ctrl+d deletes char; Ctrl+t transposes.
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('a'), env).await;
    send(
        &mut app,
        &mut runtime_mgr,
        &mut logger,
        KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
        env,
    )
    .await;
    assert_eq!(app.input, " bar ");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('d'), env).await;
    assert_eq!(app.input, "bar ");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('e'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('h'), env).await;
    assert_eq!(app.input, "bar");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('t'), env).await;
    assert_eq!(app.input, "bra");

    // Ctrl+k, Ctrl+u, Ctrl+y.
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('b'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('k'), env).await;
    assert_eq!(app.input, "br");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('u'), env).await;
    assert_eq!(app.input, "");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('y'), env).await;
    assert_eq!(app.input, "bra");

    // Ctrl+p / Ctrl+n navigate input history.
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('p'), env).await;
    assert_eq!(app.input, "prev prompt");
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('n'), env).await;
    assert_eq!(app.input, "");

    let plain = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    // Ctrl+x chords trigger moved actions.
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    let ext = send(&mut app, &mut runtime_mgr, &mut logger, plain('e'), env).await;
    assert_eq!(ext, Some(TerminalExternalAction::EditChatInput));

    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    let diff = send(&mut app, &mut runtime_mgr, &mut logger, plain('d'), env).await;
    assert_eq!(diff, None);
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::DiffViewer(_))
    ));
    app.modal = None;

    let thoughts_before = app.show_thoughts;
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, plain('t'), env).await;
    assert_ne!(app.show_thoughts, thoughts_before);

    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, plain('z'), env).await;
    assert!(matches!(
        app.modal,
        Some(crate::tui::app::ActiveModal::RewindPicker(_))
    ));
    app.modal = None;

    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, plain('n'), env).await;

    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('x'), env).await;
    send(&mut app, &mut runtime_mgr, &mut logger, plain('p'), env).await;
    assert_eq!(
        app.minibuffer.as_ref().map(|m| m.kind),
        Some(MinibufferKind::Command)
    );
    app.close_minibuffer();

    // Custom user rebind/chain works via keymap.
    let custom_cfg = AppConfig::from_rc_str(
        r#"bind chat "Ctrl+l" "%clear-input; %yank" "Clear and yank""#,
        None,
    )
    .unwrap();
    app.keymap = custom_cfg.keymap;
    app.input = "rebound text".into();
    app.cursor_chars = app.input.chars().count();
    send(&mut app, &mut runtime_mgr, &mut logger, ctrl('l'), env).await;
    assert_eq!(app.input, "rebound text");
}

#[test]
fn detect_dropped_repo_file_path_validates_formats_and_containment() {
    use crate::tui::runner::detect_dropped_repo_file_path;
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
    std::fs::write(repo_dir.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(repo_dir.join("README.md"), "# hi\n").unwrap();
    std::fs::write(repo_dir.join("my file.txt"), "data\n").unwrap();
    let outside = dir.path().join("secret.txt");
    std::fs::write(&outside, "secret\n").unwrap();

    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let readme = repo.root.join("README.md");
    let spaced = repo.root.join("my file.txt");

    // Plain absolute, quoted, escaped-space, and file:// URI forms resolve inside repo.
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &readme.display().to_string()),
        Some("README.md".into())
    );
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &format!("'{}'", readme.display())),
        Some("README.md".into())
    );
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &format!("\"{}\"", readme.display())),
        Some("README.md".into())
    );
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &spaced.display().to_string().replace(' ', "\\ ")),
        Some("my file.txt".into())
    );
    assert_eq!(
        detect_dropped_repo_file_path(
            &repo,
            &format!(
                "file://{}",
                spaced.display().to_string().replace(' ', "%20")
            )
        ),
        Some("my file.txt".into())
    );

    // Bare relative filenames, multiline pastes, .git/ internals, and outside paths are ignored.
    assert_eq!(detect_dropped_repo_file_path(&repo, "README.md"), None);
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &format!("{}\nextra", readme.display())),
        None
    );
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &repo.root.join(".git/config").display().to_string()),
        None
    );
    assert_eq!(
        detect_dropped_repo_file_path(&repo, &outside.display().to_string()),
        None
    );
}

#[test]
fn terminal_notification_and_window_title_formatting_and_states() {
    use crate::acp::types::{PermissionRequest, PermissionToolCall};
    use crate::config::NotifyMode;
    use crate::tui::app::ActiveModal;
    use crate::tui::runner::terminal::{
        compute_window_title, format_terminal_notification, format_window_title_sequence,
    };
    use tokio::sync::oneshot;

    assert_eq!(
        format_terminal_notification(NotifyMode::Off, "t", "b"),
        None
    );
    assert_eq!(
        format_terminal_notification(NotifyMode::Bel, "t", "b"),
        Some("\x07".into())
    );
    assert_eq!(
        format_terminal_notification(NotifyMode::Osc9, "devacp", "Done"),
        Some("\x1b]9;devacp: Done\x07".into())
    );
    assert_eq!(
        format_terminal_notification(NotifyMode::Osc9, "devacp", ""),
        Some("\x1b]9;devacp\x07".into())
    );
    // Semicolons, BEL, and ANSI escapes are stripped to prevent injection.
    let osc777 =
        format_terminal_notification(NotifyMode::Osc777, "dev;acp\x07", "hi\x1b[31m;there")
            .unwrap();
    assert_eq!(osc777, "\x1b]777;notify;devacp;hithere\x07");

    let title_seq = format_window_title_sequence("devacp (repo)\x07\x1b]0;evil");
    assert!(!title_seq.contains("]0;"));
    assert!(title_seq.starts_with("\x1b]2;devacp (repo)"));
    assert!(title_seq.ends_with('\x07'));

    let mut app = AppState::new_standalone(
        None,
        None,
        "test".into(),
        "http".into(),
        crate::config::AppConfig::default().keymap,
        Theme::default(),
        StatusBarConfig::default(),
    );
    let repo_name = app.repo.repo_name();
    assert_eq!(compute_window_title(&app), format!("devacp ({repo_name})"));
    app.is_generating = true;
    assert_eq!(
        compute_window_title(&app),
        format!("● devacp ({repo_name}) — working")
    );
    let (tx, _rx) = oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: Some("s1".into()),
            tool_call: PermissionToolCall {
                tool_call_id: None,
                title: Some("run".into()),
                kind: None,
                status: None,
                raw_input: None,
                locations: Vec::new(),
                text_content: None,
                diffs: Vec::new(),
            },
            options: Vec::new(),
        },
        reply: Some(tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: true,
    });
    assert_eq!(
        compute_window_title(&app),
        format!("⚠ devacp ({repo_name}) — attention needed")
    );
}

#[test]
fn mouse_left_clicks_navigate_chat_and_index_and_respect_option() {
    use crate::config::PlanBannerMode;
    use crate::sessions::{CreateSessionParams, SessionLogger};
    use crate::test_support::setup_runner_harness;
    use crate::tui::app::{ActiveModal, ChatFocus, ChatItem, cursor_char_at_click};
    use crate::tui::index::{AppView, IndexMode};
    use crate::tui::runner::handle_mouse_event;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;

    let (_tmp, store, mut app, _mgr) = setup_runner_harness();
    let click = |column: u16, row: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // Pure cursor mapping across lines with scroll offset and clamping.
    assert_eq!(cursor_char_at_click("ab\ncdef\ng", 80, 0, 1, 2), 5);
    assert_eq!(cursor_char_at_click("ab\ncdef\ng", 80, 1, 0, 99), 7);

    app.view = AppView::Chat;
    app.plan_banner_mode = PlanBannerMode::Compact;
    app.mouse_layout.plan_banner_area = Some(Rect::new(0, 8, 80, 1));
    app.mouse_layout.input_area = Some(Rect::new(0, 10, 80, 2));
    app.mouse_layout.transcript_area = Some(Rect::new(0, 0, 80, 8));
    app.mouse_layout.transcript_row_items = vec![(2, 0), (4, 1)];
    app.items = vec![
        ChatItem::user("first".into()),
        ChatItem::ToolCallBlock {
            seq: None,
            id: "t1".into(),
            title: "read src/a.rs".into(),
            kind: Some("read".into()),
            status: "completed".into(),
            input_preview: None,
            output_preview: Some("ok".into()),
            display: None,
            location: None,
            mime_type: None,
            job_id: None,
        },
    ];

    // Disabled mouse option ignores clicks.
    app.mouse = false;
    handle_mouse_event(&mut app, click(5, 8), &store);
    assert_eq!(app.plan_banner_mode, PlanBannerMode::Compact);

    // Enabled: click on plan banner cycles mode.
    app.mouse = true;
    handle_mouse_event(&mut app, click(5, 8), &store);
    assert_eq!(app.plan_banner_mode, PlanBannerMode::Expanded);

    // Click on transcript row focuses and selects item; second click opens DetailViewer.
    handle_mouse_event(&mut app, click(10, 4), &store);
    assert_eq!(app.chat_focus, ChatFocus::Transcript);
    assert_eq!(app.selected_message_index(), Some(1));
    assert!(app.modal.is_none());
    handle_mouse_event(&mut app, click(10, 4), &store);
    assert!(matches!(app.modal, Some(ActiveModal::DetailViewer { .. })));
    app.modal = None;

    // Click on input focuses input and positions cursor.
    app.input = "hello\nworld".into();
    app.input_viewport.scroll = 0;
    handle_mouse_event(&mut app, click(5, 11), &store);
    assert_eq!(app.chat_focus, ChatFocus::Input);
    assert_eq!(app.cursor_chars, 9);

    // Index click selects row (skipping header row 0).
    for (id, title, ts) in [
        ("m-s1", "one", 1_700_000_001),
        ("m-s2", "two", 1_700_000_002),
    ] {
        let _ = SessionLogger::create_new(
            &store,
            &CreateSessionParams {
                id: id.into(),
                parent_session_id: None,
                repo_root: "/r".into(),
                repo_name: "r".into(),
                git_branch: String::new(),
                agent: "a".into(),
                model: "m".into(),
                mode: String::new(),
                sandbox: String::new(),
                acp_session_id: String::new(),
                title: title.into(),
                ts,
            },
        )
        .unwrap();
    }
    app.index.refresh(&store).unwrap();
    app.view = AppView::Index;
    app.index.mode = IndexMode::Sessions;
    app.index.selected_row = 0;
    app.mouse_layout.index_table_area = Some(Rect::new(0, 0, 80, 10));
    app.mouse_layout.index_scroll_offset = 0;
    handle_mouse_event(&mut app, click(4, 0), &store);
    assert_eq!(app.index.selected_row, 0);
    handle_mouse_event(&mut app, click(4, 2), &store);
    assert_eq!(app.index.selected_row, 1);
}

#[test]
fn help_modal_paste_and_mouse_scroll_interact_with_search() {
    use crate::tui::app::ActiveModal;
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    let (_tmp, store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.modal = Some(ActiveModal::Help);

    // Paste is ignored while not editing help search.
    super::handle_paste_event(&mut app, "quit");
    assert_eq!(app.help_search.input.text, "");
    assert_eq!(app.help_search.total_matches, 0);

    // Paste while editing strips ANSI, turns newlines into spaces, and refreshes matches.
    app.help_search.start_editing();
    super::handle_paste_event(&mut app, "\x1b[31mqu\r\nit\x1b[0m");
    assert_eq!(app.help_search.input.text, "qu it");
    assert_eq!(app.help_search.total_matches, 0);

    app.help_search.start_editing();
    super::handle_paste_event(&mut app, "\x1b[31mquit\x1b[0m");
    assert_eq!(app.help_search.input.text, "quit");
    assert!(app.help_search.total_matches > 0);
    assert_eq!(app.help_search.current_match, 0);
    assert!(app.help_search.scroll_to_match);

    // Mouse wheel scroll in Help clears scroll_to_match.
    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    let scroll_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    super::handle_mouse_event(&mut app, scroll_down, &store);
    assert!(!app.help_search.scroll_to_match);

    app.help_search.scroll_to_match = true;
    super::handle_mouse_event(&mut app, scroll_up, &store);
    assert!(!app.help_search.scroll_to_match);
}

#[tokio::test]
async fn quit_or_cancel_cancels_active_agent_build_instead_of_quitting() {
    use crate::config::{MemoryConfig, SessionsConfig};
    use crate::tui::app::{ActiveModal, AgentBuildModalState, AgentBuildPhase};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (_tmp, store, mut app, mut runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
        recipe_id: "opencode",
        preset_name: "opencode".into(),
        image: "localhost/devacp-opencode:latest".into(),
        containerfile_source: "generated".into(),
        upgrade: false,
        phase: AgentBuildPhase::Building,
        log_path: std::path::PathBuf::from("/tmp/build.log"),
        output_lines: Vec::new(),
        scroll: 0,
    }));

    let sess_cfg = SessionsConfig::default();
    let mem_cfg = MemoryConfig::default();
    let sandboxes = BTreeMap::new();
    let env = super::RunnerEnv {
        store: &store,
        sess_cfg: &sess_cfg,
        mem_cfg: &mem_cfg,
        initial_defaults: &crate::test_support::EMPTY_INITIAL_DEFAULTS,
        interactive_shell: None,
        sandboxes: &sandboxes,
    };

    super::handle_key_event(
        &mut app,
        &mut runtime_mgr,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut logger,
        env,
    )
    .await;

    assert!(app.cancel_agent_build);
    assert!(!app.should_quit);
}

#[test]
fn terminal_guard_restore_and_drop_are_idempotent_when_inactive() {
    let mut guard = super::terminal::TerminalGuard::inactive();
    guard.restore().unwrap();
    guard.restore().unwrap();
    drop(guard);
}

#[test]
fn cancel_active_turn_dismisses_mcp_permission_modal_and_clears_deferred_dispatch() {
    use crate::acp::types::{PermissionOutcome, PermissionRequest, PermissionToolCall};
    use crate::tui::app::ActiveModal;

    let (_tmp, _store, mut app, runtime_mgr, mut logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);
    let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel::<PermissionOutcome>();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall {
                tool_call_id: Some("mcp-1".into()),
                title: Some("repo_edit".into()),
                ..Default::default()
            },
            options: Vec::new(),
        },
        reply: Some(reply_tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    app.is_generating = true;
    app.deferred_queued_prompt_dispatch = true;

    super::cancel_active_turn(&mut app, &runtime_mgr, &mut logger, "Cancelled.".into());

    assert!(app.modal.is_none());
    assert!(matches!(
        reply_rx.try_recv(),
        Ok(PermissionOutcome::Cancelled)
    ));
    assert!(!app.is_generating);
    assert!(!app.deferred_queued_prompt_dispatch);
}

#[test]
fn deferred_queued_prompt_dispatch_clears_on_queue_clear_metadata_and_detach() {
    use crate::acp::types::{AgentCapabilities, InitializeResult, SessionInitState};

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);

    app.deferred_queued_prompt_dispatch = true;
    app.clear_queued_prompts();
    assert!(!app.deferred_queued_prompt_dispatch);

    app.deferred_queued_prompt_dispatch = true;
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: Vec::new(),
    };
    let sess = SessionInitState {
        session_id: "s-meta".into(),
        ..Default::default()
    };
    app.apply_session_metadata(&init, &sess);
    assert!(!app.deferred_queued_prompt_dispatch);

    app.deferred_queued_prompt_dispatch = true;
    app.detach_agent_runtime("idle".into());
    assert!(!app.deferred_queued_prompt_dispatch);

    app.deferred_queued_prompt_dispatch = true;
    app.clear_active_session_state();
    assert!(!app.deferred_queued_prompt_dispatch);
}

#[test]
fn accept_agent_probe_accepts_only_active_generation_once() {
    let mut active = None;
    assert!(!super::accept_agent_probe(&mut active, 1));

    active = Some(2);
    assert!(!super::accept_agent_probe(&mut active, 1));
    assert_eq!(active, Some(2));
    assert!(super::accept_agent_probe(&mut active, 2));
    assert_eq!(active, None);
    assert!(!super::accept_agent_probe(&mut active, 2));
}

#[test]
fn cursor_char_at_click_accounts_for_soft_wrap_wide_chars_and_tabs() {
    use crate::tui::app::cursor_char_at_click;

    // Soft-wrapped line at width 6: "hello world" -> ["hello ", "world"].
    assert_eq!(cursor_char_at_click("hello world", 6, 0, 1, 2), 8);
    // Wide emoji (width 2): clicking at col 4 lands after "⚠️" (char index 2+2=4).
    assert_eq!(cursor_char_at_click("ab⚠️cd", 10, 0, 0, 4), 4);
    // Tab (width 4): clicking at col 5 lands on 'b' (char index 2).
    assert_eq!(cursor_char_at_click("\tabc", 10, 0, 0, 5), 2);
}

#[test]
fn needs_animation_tick_activates_only_for_live_animations() {
    use crate::acp::types::{PermissionRequest, PermissionToolCall};
    use crate::tui::app::{ActiveModal, AgentBuildModalState, AgentBuildPhase};

    let (_tmp, _store, mut app, _runtime_mgr, _logger, _boot_rx) =
        test_runtime_and_app(MessageFormat::Markdown);

    assert!(!super::needs_animation_tick(&app));

    app.is_generating = true;
    assert!(super::needs_animation_tick(&app));
    app.is_generating = false;

    app.modal = Some(ActiveModal::AuthDialog {
        methods: Vec::new(),
        selected: 0,
        has_terminal_login: false,
        in_progress: None,
        auth_url: None,
        output_lines: Vec::new(),
        error: None,
        empty_message: None,
        scroll: 0,
    });
    assert!(!super::needs_animation_tick(&app));

    app.modal = Some(ActiveModal::AuthDialog {
        methods: Vec::new(),
        selected: 0,
        has_terminal_login: false,
        in_progress: Some("oauth".into()),
        auth_url: None,
        output_lines: Vec::new(),
        error: None,
        empty_message: None,
        scroll: 0,
    });
    assert!(super::needs_animation_tick(&app));

    app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
        recipe_id: "test",
        preset_name: "test".into(),
        image: "localhost/test:latest".into(),
        containerfile_source: "Containerfile".into(),
        upgrade: false,
        phase: AgentBuildPhase::Building,
        log_path: std::path::PathBuf::from("/tmp/build.log"),
        output_lines: Vec::new(),
        scroll: 0,
    }));
    assert!(super::needs_animation_tick(&app));

    app.modal = Some(ActiveModal::AgentBuild(AgentBuildModalState {
        recipe_id: "test",
        preset_name: "test".into(),
        image: "localhost/test:latest".into(),
        containerfile_source: "Containerfile".into(),
        upgrade: false,
        phase: AgentBuildPhase::Failed("boom".into()),
        log_path: std::path::PathBuf::from("/tmp/build.log"),
        output_lines: Vec::new(),
        scroll: 0,
    }));
    assert!(!super::needs_animation_tick(&app));

    let (perm_tx, _perm_rx) = tokio::sync::oneshot::channel();
    app.modal = Some(ActiveModal::Permission {
        req: PermissionRequest {
            session_id: None,
            tool_call: PermissionToolCall::default(),
            options: Vec::new(),
        },
        reply: Some(perm_tx),
        selected: 0,
        scroll: 0,
        reason_input: None,
        is_acp: false,
    });
    assert!(super::needs_animation_tick(&app));

    let (el_tx, _el_rx) = tokio::sync::oneshot::channel();
    app.modal = Some(ActiveModal::Elicitation(Box::new(
        crate::tui::app::ElicitationModalState::from_request(
            crate::acp::elicitation::ElicitationRequest {
                session_id: Some("s-1".into()),
                tool_call_id: None,
                request_id: None,
                message: "Open link".into(),
                mode: crate::acp::elicitation::ElicitationMode::Url {
                    elicitation_id: "el-1".into(),
                    url: "https://example.com".into(),
                    host_display: "example.com".into(),
                },
            },
            el_tx,
        ),
    )));
    assert!(super::needs_animation_tick(&app));

    app.modal = Some(ActiveModal::Help);
    assert!(!super::needs_animation_tick(&app));
}

#[test]
fn is_streaming_acp_event_classifies_streaming_vs_immediate_events() {
    use crate::acp::types::{AcpEvent, QuotaSnapshot, SessionUpdate};

    assert!(super::is_streaming_acp_event(&AcpEvent::SessionUpdate {
        session_id: None,
        update: SessionUpdate::AgentMessageChunk("hi".into()),
    }));
    assert!(super::is_streaming_acp_event(&AcpEvent::StderrLine(
        "log line".into()
    )));
    assert!(super::is_streaming_acp_event(&AcpEvent::RateLimitUpdate(
        Vec::new()
    )));
    assert!(super::is_streaming_acp_event(&AcpEvent::QuotaStatusUpdate(
        QuotaSnapshot { pools: Vec::new() }
    )));

    assert!(!super::is_streaming_acp_event(&AcpEvent::TurnFinished {
        session_id: "s-1".into(),
        result: Err("err".into()),
    }));
    assert!(!super::is_streaming_acp_event(&AcpEvent::AgentExited {
        reason: None,
    }));
    assert!(!super::is_streaming_acp_event(&AcpEvent::AuthFinished {
        attempt_id: 1,
        method_id: "m".into(),
        result: Ok(()),
    }));
}

#[test]
fn try_recv_runtime_helpers_return_none_when_not_ready() {
    let mut state = super::RuntimeState::Idle;
    assert!(super::runtime::try_recv_acp_event(&mut state).is_none());
    assert!(super::runtime::try_recv_mcp_tool_event(&mut state).is_none());
}

#[tokio::test]
async fn build_attachment_from_path_async_encodes_file_and_blocks_git_and_oversized() {
    use crate::acp::types::PromptCapabilities;

    let tmp = tempfile::tempdir().unwrap();
    crate::test_support::run_git(tmp.path(), &["init", "-q"]);
    let file_path = tmp.path().join("note.txt");
    std::fs::write(&file_path, "hello async attach").unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let caps = PromptCapabilities {
        embedded_context: true,
        ..Default::default()
    };

    let att = super::actions::build_attachment_from_path_async(
        repo.clone(),
        "note.txt".into(),
        caps.clone(),
    )
    .await
    .unwrap();
    assert!(att.label.contains("note.txt"));

    // Reject .git/ internals.
    assert!(
        super::actions::build_attachment_from_path_async(
            repo.clone(),
            ".git/config".into(),
            caps.clone()
        )
        .await
        .is_err()
    );

    // Reject oversized file (> MAX_ATTACH_BYTES).
    let big = tmp.path().join("big.txt");
    std::fs::write(&big, vec![b'x'; super::actions::MAX_ATTACH_BYTES + 1]).unwrap();
    assert!(
        super::actions::build_attachment_from_path_async(repo, "big.txt".into(), caps)
            .await
            .is_err()
    );
}
