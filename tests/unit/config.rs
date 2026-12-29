// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::SandboxDriverKind;

#[test]
fn default_config_resolves_agent() {
    let cfg = AppConfig::from_rc_str(
        r#"
agent opencode {
    set image = "ghcr.io/anomalyco/opencode:latest"
    set command = "opencode"
    args "acp"
}
"#,
        None,
    )
    .unwrap();
    let (name, preset) = cfg.resolve_agent(None).unwrap();
    assert_eq!(name, "opencode");
    assert_eq!(preset.runtime, AgentRuntime::Podman);
    assert_eq!(preset.command, "opencode");
    assert_eq!(preset.args, vec!["acp"]);
}

#[test]
fn rejects_removed_host_agent_runtime() {
    let err = AppConfig::from_rc_str(
        r#"
agent legacy {
    set runtime = "host"
    set command = "opencode"
    args "acp"
}
"#,
        None,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Invalid runtime 'host'"),
        "got: {err}"
    );
}

#[test]
fn parse_devacprc_and_merge_defaults() {
    let cfg = AppConfig::from_rc_str(
        r#"
set default_agent = "custom"
set mcp_enabled = false
set mcp_transport = "http"
set mcp_bind = "0.0.0.0:9090"
set mcp_advertise_url = "http://host.containers.internal:{port}/mcp"
set mcp_max_search_matches = 25
agent custom {
    set image = "localhost/custom-acp:latest"
    set command = "custom-acp"
    args "--stdio"
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(cfg.default_agent.as_deref(), Some("custom"));
    assert!(!cfg.mcp.enabled);
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.bind, "0.0.0.0:9090");
    assert_eq!(
        cfg.mcp.advertise_url.as_deref(),
        Some("http://host.containers.internal:{port}/mcp")
    );
    assert_eq!(cfg.mcp.max_search_matches, 25);
    assert_eq!(cfg.mcp.max_tree_entries, 200);
    let (_, preset) = cfg.resolve_agent(None).unwrap();
    assert_eq!(preset.command, "custom-acp");
    assert_eq!(preset.args, vec!["--stdio"]);
}

#[test]
fn parses_and_validates_keybindings_in_config() {
    let cfg = AppConfig::from_rc_str(
        r#"
bind global "F2" "%help" "Open help"
bind chat "Ctrl+Q" "%cancel" "Cancel turn"
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        cfg.keymap
            .primary_key_for(
                crate::keybindings::BindContext::Global,
                crate::rc::commands::CommandId::Help
            )
            .as_deref(),
        Some("F2")
    );
    assert_eq!(
        cfg.keymap.display_keys_for(
            crate::keybindings::BindContext::Chat,
            crate::rc::commands::CommandId::Cancel
        ),
        "Esc / Ctrl+q"
    );

    assert!(AppConfig::from_rc_str("bind global \"Ctrl+NotAKey\" \"%help\"\n", None).is_err());
    assert!(AppConfig::from_rc_str("bind global \"F2\" \"%nope\"\n", None).is_err());
}

#[test]
fn parses_and_validates_theme_and_sourced_theme_rc() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("theme.rc"),
        "color chat_user_gutter \"#abcdef\"\ncolor chat_agent_text \"red\"\n",
    )
    .unwrap();
    let cfg_path = dir.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        r##"
color chat_user_gutter "#123456"
color chat_agent_gutter "magenta"
color chat_thinking_gutter 240
source "theme.rc"
"##,
    )
    .unwrap();

    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.theme.chat_user_gutter.color(),
        ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)
    );
    assert_eq!(
        cfg.theme.chat_agent_gutter.color(),
        ratatui::style::Color::Magenta
    );
    assert_eq!(
        cfg.theme.chat_agent_text.color(),
        ratatui::style::Color::Red
    );
    assert_eq!(
        cfg.theme.chat_thinking_gutter.color(),
        ratatui::style::Color::Indexed(240)
    );
    assert!(AppConfig::from_rc_str("color chat_user_gutter \"not_a_color\"\n", None).is_err());
    assert!(AppConfig::from_rc_str("source \"missing.rc\"\n", Some(dir.path())).is_err());
}

#[test]
fn parses_and_validates_status_bar_in_config() {
    let cfg = AppConfig::from_rc_str(
        r#"
set chat_format = " #{agent} [#{mode}]%=#{help}"
set index_format = " #{mode} | #{messages}%=#{help}"
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        cfg.status_bar.chat_format,
        crate::status_bar::ChatStatusBarFormat::parse(" #{agent} [#{mode}]%=#{help}").unwrap()
    );
    assert_eq!(
        cfg.status_bar.index_format,
        crate::status_bar::IndexStatusBarFormat::parse(" #{mode} | #{messages}%=#{help}").unwrap()
    );
    assert!(AppConfig::from_rc_str("set chat_format = \"#{unknown_var}\"\n", None).is_err());
    assert!(AppConfig::from_rc_str("set index_format = \"#{ctx}\"\n", None).is_err());
}

#[test]
fn parses_sessions_memory_shell_clipboard_and_message_format() {
    let cfg = AppConfig::from_rc_str(
        r#"
set default_agent = "opencode"
set message_format = "raw"
set interactive_shell = "/bin/bash"
set clipboard_command = "xclip -selection clipboard"
set edit_preview_lines = 0
set search_preview_lines = 0
set sessions_enabled = true
set sessions_db_path = "/tmp/devacp-custom-sessions.db"
set sessions_delete_agent_session_on_exit = false
set sessions_max_replay_bytes = 4096
set memory_enabled = true
set memory_allow_agent_write = false
set memory_max_memories_per_repo = 100
set memory_max_memory_bytes = 4096
set mcp_transport = "http"
set mcp_access = "edit"
agent opencode {
    set image = "ghcr.io/anomalyco/opencode:latest"
    set command = "opencode"
    args "acp"
    set message_format = "markdown"
}
agent custom {
    set image = "localhost/custom-acp:latest"
    set command = "custom-acp"
}
"#,
        None,
    )
    .unwrap();

    assert_eq!(cfg.message_format, MessageFormat::Raw);
    assert_eq!(cfg.interactive_shell.as_deref(), Some("/bin/bash"));
    assert_eq!(
        cfg.clipboard_command,
        Some(ClipboardCommand {
            program: "xclip".into(),
            args: vec!["-selection".into(), "clipboard".into()],
        })
    );
    assert_eq!(cfg.edit_preview_lines, 0);
    assert_eq!(cfg.search_preview_lines, 0);
    assert_eq!(
        cfg.sessions.db_path.as_deref(),
        Some(std::path::Path::new("/tmp/devacp-custom-sessions.db"))
    );
    assert!(!cfg.sessions.delete_agent_session_on_exit);
    assert_eq!(cfg.sessions.max_replay_bytes, 4096);
    assert!(!cfg.memory.allow_agent_write);
    assert_eq!(cfg.memory.max_memories_per_repo, 100);
    assert_eq!(cfg.memory.max_memory_bytes, 4096);
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.access, McpAccessMode::Edit);

    let (_, opencode_preset) = cfg.resolve_agent(Some("opencode")).unwrap();
    let (_, custom_preset) = cfg.resolve_agent(Some("custom")).unwrap();
    assert_eq!(
        cfg.effective_message_format(&opencode_preset),
        MessageFormat::Markdown
    );
    assert_eq!(
        cfg.effective_message_format(&custom_preset),
        MessageFormat::Raw
    );

    assert!(AppConfig::from_rc_str("set message_format = \"html\"\n", None).is_err());
    assert!(AppConfig::from_rc_str("set interactive_shell = \"/bin/ba\\nsh\"\n", None).is_err());
    assert!(
        AppConfig::from_rc_str("set clipboard_command = \"wl-copy 'unclosed\"\n", None).is_err()
    );
}

#[test]
fn parses_and_validates_podman_and_ssh_agent_blocks() {
    let cfg = AppConfig::from_rc_str(
        r#"
agent opencode_box {
    set runtime = "podman"
    set image = "localhost/devacp-opencode:latest"
    set command = "opencode"
    args "acp"
    login-args "auth" "login"
    set network = "bridge"
    dir ".config/opencode"
    dir ".local/share/opencode" --ro
    env LOG_LEVEL = "warn"
}
agent remote_opencode {
    set runtime = "ssh"
    set host = "build-box.internal"
    set command = "opencode"
    args "acp"
}
agent podman_default_entrypoint {
    set runtime = "podman"
    set image = "ghcr.io/anomalyco/opencode:latest"
    args "acp"
}
"#,
        None,
    )
    .unwrap();

    let preset = &cfg.agents["opencode_box"];
    assert_eq!(preset.runtime, AgentRuntime::Podman);
    assert_eq!(preset.network.as_deref(), Some("bridge"));
    assert_eq!(preset.login_args, vec!["auth", "login"]);
    assert_eq!(
        preset.dirs,
        vec![
            AgentDirMount {
                path: PathBuf::from(".config/opencode"),
                read_only: false,
            },
            AgentDirMount {
                path: PathBuf::from(".local/share/opencode"),
                read_only: true,
            },
        ]
    );
    assert_eq!(cfg.agents["remote_opencode"].runtime, AgentRuntime::Ssh);
    assert!(cfg.agents["podman_default_entrypoint"].command.is_empty());

    for bad in [
        "agent bad { set runtime = \"podman\"\n set command = \"agy\"\n }\n",
        "agent bad { set runtime = \"podman\"\n set image = \"-v/etc:/etc\"\n set command = \"agy\"\n }\n",
        "agent bad { set runtime = \"podman\"\n set image = \"localhost/agy:1\"\n set command = \"agy\"\n dir \".ssh\"\n }\n",
        "agent bad { set runtime = \"podman\"\n set image = \"localhost/agy:1\"\n set command = \"agy\"\n dir \"../foo\"\n }\n",
        "agent bad { set runtime = \"host\"\n set command = \"agy\"\n }\n",
        "agent bad { set runtime = \"ssh\"\n set command = \"opencode\"\n }\n",
        "agent bad { set runtime = \"ssh\"\n set host = \"-oProxyCommand=evil\"\n set command = \"opencode\"\n }\n",
        "agent bad { set image = \"localhost/agy:1\"\n set command = \"agy\"\n login-args \"acp\\n--login\"\n }\n",
        "agent bad { set runtime = \"ollama\"\n set url = \"ftp://127.0.0.1:11434\"\n }\n",
        "agent bad { set runtime = \"ollama\"\n set num_ctx = 0\n }\n",
        "agent bad { set runtime = \"ollama\"\n set max_steps = 0\n }\n",
        "agent bad { set runtime = \"ollama\"\n set thinking = \"turbo\"\n }\n",
        "agent bad { set runtime = \"ollama\"\n set temperature = \"3.0\"\n }\n",
        "agent bad { set runtime = \"ollama\"\n set api_key_env = \"BAD-NAME\"\n }\n",
    ] {
        assert!(
            AppConfig::from_rc_str(bad, None).is_err(),
            "expected error for:\n{bad}"
        );
    }

    let ollama_cfg = AppConfig::from_rc_str(
        r#"
agent local_ollama {
    set description = "Local Ollama"
    set runtime = "ollama"
    set url = "http://127.0.0.1:11434"
    set model = "qwen4:35b-a3b"
    set num_ctx = 65536
    set thinking = "high"
    set keep_alive = "10m"
    set temperature = "0.2"
    set max_steps = 30
    set api_key_env = "OLLAMA_API_KEY"
}
"#,
        None,
    )
    .unwrap();
    let ol = &ollama_cfg.agents["local_ollama"];
    assert_eq!(ol.runtime, AgentRuntime::Ollama);
    assert_eq!(ol.ollama.url.as_deref(), Some("http://127.0.0.1:11434"));
    assert_eq!(ol.ollama.model.as_deref(), Some("qwen4:35b-a3b"));
    assert_eq!(ol.ollama.num_ctx, Some(65_536));
    assert_eq!(ol.ollama.thinking.as_deref(), Some("high"));
    assert_eq!(ol.ollama.keep_alive.as_deref(), Some("10m"));
    assert_eq!(ol.ollama.temperature.as_deref(), Some("0.2"));
    assert_eq!(ol.ollama.max_steps, Some(30));
    assert_eq!(ol.ollama.api_key_env.as_deref(), Some("OLLAMA_API_KEY"));
}

#[test]
fn parses_and_resolves_reference_repos_and_unknown_default_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        r#"
ref add linux trees/linux --mount-in-sandbox --desc "Linux kernel source"
ref add xkbcommon ../xkbcommon --desc "libxkbcommon"
"#,
    )
    .unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(cfg.refs["linux"].path, dir.path().join("trees/linux"));
    assert!(cfg.refs["linux"].mount_in_sandbox);
    assert_eq!(cfg.refs["xkbcommon"].path, dir.path().join("../xkbcommon"));
    assert!(!cfg.refs["xkbcommon"].mount_in_sandbox);

    for bad_name in ["primary", "main", "-bad", "foo/bar"] {
        assert!(AppConfig::from_rc_str(&format!("ref add \"{bad_name}\" /tmp\n"), None).is_err());
    }
    assert!(AppConfig::from_rc_str("set default_sandbox = \"nonexistent\"\n", None).is_err());
}

#[test]
fn try_resolve_effective_agent_follows_precedence_and_handles_missing_default() {
    let cfg = AppConfig::from_rc_str(
        r#"
set default_agent = "deleted_preset"
agent alpha { set image = "localhost/alpha:latest"; set command = "alpha" }
agent beta { set image = "localhost/beta:latest"; set command = "beta" }
"#,
        None,
    )
    .unwrap();
    // Stale default_agent with multiple presets returns None for TUI picker.
    assert!(
        cfg.try_resolve_effective_agent(None, None, None)
            .unwrap()
            .is_none()
    );
    // Saved session agent wins when it still exists.
    let (name, _) = cfg
        .try_resolve_effective_agent(None, Some("beta"), None)
        .unwrap()
        .unwrap();
    assert_eq!(name, "beta");
    // Explicit --agent must exist.
    assert!(
        cfg.try_resolve_effective_agent(Some("missing"), None, None)
            .is_err()
    );

    // Single configured preset acts as automatic fallback even if default_agent is unset.
    let single = AppConfig::from_rc_str(
        "agent only { set image = \"localhost/only:latest\"; set command = \"only\" }\n",
        None,
    )
    .unwrap();
    let (name, _) = single
        .try_resolve_effective_agent(None, None, None)
        .unwrap()
        .unwrap();
    assert_eq!(name, "only");
    assert_eq!(single.resolve_agent(None).unwrap().0, "only");

    // Empty config returns None from try_resolve and a helpful error from resolve_agent.
    let empty = AppConfig::default();
    assert!(
        empty
            .try_resolve_effective_agent(None, None, None)
            .unwrap()
            .is_none()
    );
    let err = empty.resolve_agent(None).unwrap_err();
    assert!(err.to_string().contains("devacp agent build"), "got: {err}");
}

#[test]
fn resolves_projects_worktrees_allowlists_and_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repos/kbd");
    let wt_dir = tmp.path().join("worktrees/kbd-fix");
    let ref_xkb = tmp.path().join("refs/xkb");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&ref_xkb).unwrap();

    let git = crate::test_support::run_git;
    crate::test_support::populate_git_repo(&repo_dir, &[("README", "hi\n")], "init");
    git(
        &repo_dir,
        &["worktree", "add", &wt_dir.to_string_lossy(), "-b", "fix"],
    );

    let cfg = AppConfig::from_rc_str(
        r#"
sandbox-allow cargo check
sandbox-allow make

agent agy { set image = "localhost/agy:latest"; set command = "agy"; args "acp" }
agent opencode { set image = "localhost/opencode:latest"; set command = "opencode"; args "acp" }

sandbox fedora {
    set driver = "podman"
    set image = "fedora:41"
    prepare root "dnf install -y gcc"
}
sandbox local {
    set driver = "local"
}

project kbd {
    set path = "repos/kbd"
    set default_agent = "opencode"
    set mcp_access = "edit"
    set message_format = "raw"
    set sandbox = "fedora"
    set sandbox_shell = "/bin/bash"
    set commit_changes = false
    prepare user "dnf install -y flex bison"
    sandbox-allow cargo check
    sandbox-allow cargo test
    ref add xkb "refs/xkb" --mount-in-sandbox
}
"#,
        Some(tmp.path()),
    )
    .unwrap();

    let main_ctx = RepoContext::discover(Some(&repo_dir)).unwrap();
    let wt_ctx = RepoContext::discover(Some(&wt_dir)).unwrap();
    assert_eq!(cfg.match_project(&main_ctx).unwrap().0, "kbd");
    assert_eq!(cfg.match_project(&wt_ctx).unwrap().0, "kbd");

    let (sb_name, sb_cfg) = cfg
        .resolve_effective_sandbox(None, Some(&wt_ctx))
        .unwrap()
        .unwrap();
    assert_eq!(sb_name, "fedora");
    assert_eq!(sb_cfg.driver, SandboxDriverKind::Podman);
    assert_eq!(
        sb_cfg.sandbox_prepare,
        vec![
            crate::sandbox::PrepareStep::new(
                crate::sandbox::SandboxExecUser::Root,
                "dnf install -y gcc"
            ),
            crate::sandbox::PrepareStep::new(
                crate::sandbox::SandboxExecUser::User,
                "dnf install -y flex bison"
            ),
        ]
    );
    assert_eq!(sb_cfg.effective_shell().program, "/bin/bash");
    assert!(!sb_cfg.commit_changes);
    assert!(
        cfg.resolve_effective_sandbox(Some("local"), Some(&wt_ctx))
            .is_ok()
    );

    let refs = cfg.resolve_effective_refs(Some(&wt_ctx), &[]).unwrap();
    assert!(refs.get("xkb").is_some());

    assert_eq!(
        cfg.resolve_effective_sandbox_allow_commands(Some(&main_ctx)),
        vec![
            vec!["cargo".to_string(), "check".to_string()],
            vec!["make".to_string()],
            vec!["cargo".to_string(), "test".to_string()],
        ]
    );

    let (agent_name, _) = cfg.resolve_effective_agent(None, Some(&main_ctx)).unwrap();
    assert_eq!(agent_name, "opencode");
    assert_eq!(
        cfg.resolve_effective_mcp_access(None, Some(&main_ctx)),
        McpAccessMode::Edit
    );
    assert_eq!(
        cfg.resolve_effective_message_format(Some(&main_ctx)),
        MessageFormat::Raw
    );
    let (cli_agent, _) = cfg
        .resolve_effective_agent(Some("agy"), Some(&main_ctx))
        .unwrap();
    assert_eq!(cli_agent, "agy");
    assert_eq!(
        cfg.resolve_effective_mcp_access(Some(McpAccessMode::ReadOnly), Some(&main_ctx)),
        McpAccessMode::ReadOnly
    );

    assert!(AppConfig::from_rc_str("sandbox-allow bash -c\n", None).is_err());
    assert!(
        AppConfig::from_rc_str(
            "project bad { set path = \"/tmp\"\n set default_agent = \"bad agent!\"\n }\n",
            None
        )
        .is_err()
    );
}

#[test]
fn parses_and_validates_loop_guard_in_config() {
    use crate::loop_guard::{LoopGuardConfig, LoopGuardMode};

    let cfg = AppConfig::from_rc_str(
        r#"
set loop_guard_mode = "cancel"
set loop_guard_window_size = 20
set loop_guard_mcp_warn_after = 2
set loop_guard_mcp_error_after = 3
set loop_guard_tui_trigger_after = 4
"#,
        None,
    )
    .unwrap();
    assert_eq!(cfg.loop_guard.mode, LoopGuardMode::Cancel);
    assert_eq!(cfg.loop_guard.window_size, 20);
    assert_eq!(cfg.loop_guard.mcp_warn_after, 2);
    assert_eq!(cfg.loop_guard.mcp_error_after, 3);
    assert_eq!(cfg.loop_guard.tui_trigger_after, 4);
    assert_eq!(AppConfig::default().loop_guard, LoopGuardConfig::default());

    for bad_rc in [
        "set loop_guard_mcp_error_after = 2\nset loop_guard_mcp_warn_after = 3\n",
        "set loop_guard_window_size = 3\nset loop_guard_tui_trigger_after = 5\n",
    ] {
        assert!(AppConfig::from_rc_str(bad_rc, None).is_err());
    }
}

#[test]
fn stock_config_devacprc_loads_all_agents_sandboxes_and_theme() {
    use crate::sandbox::SandboxMountMode;

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/devacprc");
    let cfg = AppConfig::from_file(&path).unwrap();
    assert!(cfg.default_agent.is_none());
    assert_eq!(cfg.edit_preview_lines, DEFAULT_EDIT_PREVIEW_LINES);
    assert_eq!(cfg.search_preview_lines, DEFAULT_SEARCH_PREVIEW_LINES);
    assert_eq!(cfg.status_bar, StatusBarConfig::default());
    assert_eq!(cfg.theme, Theme::catppuccin_muted());

    for name in ["agy", "claude", "codex", "opencode"] {
        assert!(
            cfg.agents.contains_key(name),
            "missing stock agent '{name}'"
        );
    }
    for name in [
        "host",
        "fedora",
        "ubuntu-latest",
        "ubuntu-vm",
        "ubuntu-vm-arm64",
        "ubuntu-vm-riscv64",
        "freebsd-vm",
        "freebsd-vm-arm64",
    ] {
        assert!(
            cfg.sandboxes.contains_key(name),
            "missing stock sandbox '{name}'"
        );
    }
    assert_eq!(cfg.sandboxes["host"].driver, SandboxDriverKind::Local);
    assert_eq!(
        cfg.sandboxes["host"].effective_os(),
        Some(crate::sandbox::host_os())
    );
    assert_eq!(
        cfg.sandboxes["host"].effective_arch(),
        Some(crate::sandbox::host_arch())
    );
    assert_eq!(cfg.sandboxes["fedora"].driver, SandboxDriverKind::Podman);
    assert_eq!(cfg.sandboxes["fedora"].mount, SandboxMountMode::Rw);
    assert_eq!(
        cfg.sandboxes["ubuntu-latest"].driver,
        SandboxDriverKind::Podman
    );
    assert_eq!(cfg.sandboxes["ubuntu-vm"].driver, SandboxDriverKind::Qemu);
    assert_eq!(cfg.sandboxes["ubuntu-vm"].os.as_deref(), Some("linux"));
    assert_eq!(cfg.sandboxes["ubuntu-vm"].arch.as_deref(), Some("amd64"));
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-arm64"].driver,
        SandboxDriverKind::Qemu
    );
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-arm64"].os.as_deref(),
        Some("linux")
    );
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-arm64"].arch.as_deref(),
        Some("arm64")
    );
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-riscv64"].driver,
        SandboxDriverKind::Qemu
    );
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-riscv64"].os.as_deref(),
        Some("linux")
    );
    assert_eq!(
        cfg.sandboxes["ubuntu-vm-riscv64"].arch.as_deref(),
        Some("riscv64")
    );
    assert_eq!(cfg.sandboxes["freebsd-vm"].driver, SandboxDriverKind::Qemu);
    assert_eq!(cfg.sandboxes["freebsd-vm"].os.as_deref(), Some("freebsd"));
    assert_eq!(cfg.sandboxes["freebsd-vm"].arch.as_deref(), Some("amd64"));
    assert_eq!(
        cfg.sandboxes["freebsd-vm-arm64"].driver,
        SandboxDriverKind::Qemu
    );
    assert_eq!(
        cfg.sandboxes["freebsd-vm-arm64"].os.as_deref(),
        Some("freebsd")
    );
    assert_eq!(
        cfg.sandboxes["freebsd-vm-arm64"].arch.as_deref(),
        Some("arm64")
    );
}

#[test]
fn agent_preset_validates_acp_version() {
    let mut preset = AgentPreset::podman(
        "ghcr.io/anomalyco/opencode:latest",
        "opencode",
        vec!["acp".to_string()],
    );
    preset.acp_version = Some(1);
    assert!(preset.validate("opencode").is_ok());
    preset.acp_version = Some(2);
    assert!(preset.validate("opencode").is_ok());
    preset.acp_version = Some(3);
    let err = preset.validate("opencode").unwrap_err().to_string();
    assert!(err.contains("Invalid acp_version '3'"), "got: {err}");
}

#[test]
fn clipboard_command_parses_serializes_deserializes_and_rejects_invalid() {
    let from_str = ClipboardCommand::parse_str("wl-copy --type text/plain").unwrap();
    assert_eq!(from_str.program, "wl-copy");
    assert_eq!(from_str.args, vec!["--type", "text/plain"]);

    let single = ClipboardCommand::parse_str("pbcopy").unwrap();
    let json_single = serde_json::to_string(&single).unwrap();
    assert_eq!(json_single, "\"pbcopy\"");
    let round_single: ClipboardCommand = serde_json::from_str(&json_single).unwrap();
    assert_eq!(round_single, single);

    let json_vec = serde_json::to_string(&from_str).unwrap();
    let round_vec: ClipboardCommand = serde_json::from_str(&json_vec).unwrap();
    assert_eq!(round_vec, from_str);

    assert!(ClipboardCommand::from_parts(Vec::new()).is_err());
    assert!(ClipboardCommand::from_parts(vec!["   ".into()]).is_err());
    assert!(ClipboardCommand::from_parts(vec!["xclip".into(), "bad\narg".into()]).is_err());
    assert!(serde_json::from_str::<ClipboardCommand>("42").is_err());
    assert!(serde_json::from_str::<ClipboardCommand>("[]").is_err());
}
