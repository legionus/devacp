// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn default_config_resolves_agy() {
    let cfg = AppConfig::default();
    let (name, preset) = cfg.resolve_agent(None, None).unwrap();
    assert_eq!(name, "agy");
    assert_eq!(preset.command, "agy");
    assert_eq!(preset.args, vec!["acp"]);
}

#[test]
fn resolve_agent_cmd_with_quotes() {
    let cfg = AppConfig::default();
    let (name, preset) = cfg
        .resolve_agent(None, Some(r#"my-agent --flag "hello world" 'x y'"#))
        .unwrap();
    assert_eq!(name, "my-agent");
    assert_eq!(preset.command, "my-agent");
    assert_eq!(preset.args, vec!["--flag", "hello world", "x y"]);
}

#[test]
fn parse_toml_and_merge_defaults() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
default_agent = "custom"

[mcp]
enabled = false
transport = "http"
bind = "0.0.0.0:9090"
advertise_url = "http://host.containers.internal:{port}/mcp"
max_search_matches = 25

[agents.custom]
command = "custom-acp"
args = ["--stdio"]
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(cfg.default_agent, "custom");
    assert!(!cfg.mcp.enabled);
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.bind, "0.0.0.0:9090");
    assert_eq!(
        cfg.mcp.advertise_url.as_deref(),
        Some("http://host.containers.internal:{port}/mcp")
    );
    assert_eq!(cfg.mcp.max_search_matches, 25);
    assert_eq!(cfg.mcp.max_tree_entries, 200);
    assert!(cfg.agents.contains_key("agy"));
    let (_, preset) = cfg.resolve_agent(None, None).unwrap();
    assert_eq!(preset.command, "custom-acp");
    assert_eq!(preset.args, vec!["--stdio"]);
}

#[test]
fn parses_and_validates_keybindings_in_config() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
[keybindings]
help = "F2"
cancel = ["Esc", "Ctrl+Q"]
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(cfg.keybindings.help.display_joined(), "F2");
    assert_eq!(cfg.keybindings.cancel.display_joined(), "Esc / Ctrl+Q");
    assert_eq!(cfg.keybindings.mode_picker.display_joined(), "Ctrl+M");
    assert_eq!(cfg.keybindings.agent_picker.display_joined(), "Ctrl+G");

    // Invalid key string in TOML fails cleanly
    let bad_key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        bad_key.path(),
        r#"
[keybindings]
help = "Ctrl+NotAKey"
"#,
    )
    .unwrap();
    assert!(AppConfig::from_file(bad_key.path()).is_err());

    // Conflicting keybindings fail validation
    let conflict = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        conflict.path(),
        r#"
[keybindings]
help = "Ctrl+T"
"#,
    )
    .unwrap();
    let err = AppConfig::from_file(conflict.path()).unwrap_err();
    assert!(format!("{err:#}").contains("Invalid keybindings"));
}

#[test]
fn parses_and_validates_theme_in_config() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r##"
[theme]
prompt_gutter = "#123456"
agent_gutter = "magenta"
thinking_gutter = 240
"##,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(
        cfg.theme.prompt_gutter.color(),
        ratatui::style::Color::Rgb(0x12, 0x34, 0x56)
    );
    assert_eq!(cfg.theme.agent_gutter.color(), ratatui::style::Color::Magenta);
    assert_eq!(
        cfg.theme.thinking_gutter.color(),
        ratatui::style::Color::Indexed(240)
    );
    assert_eq!(
        cfg.theme.divider.color(),
        ratatui::style::Color::Rgb(0x45, 0x47, 0x5a)
    );

    let bad = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        bad.path(),
        r#"
[theme]
prompt_gutter = "not_a_color"
"#,
    )
    .unwrap();
    assert!(AppConfig::from_file(bad.path()).is_err());
}

#[test]
fn theme_file_overrides_inline_theme_and_resolves_relative_paths() {
    let dir = tempfile::tempdir().unwrap();
    let theme_path = dir.path().join("theme.toml");
    std::fs::write(
        &theme_path,
        r##"
prompt_gutter = "#abcdef"
agent_text = "red"
"##,
    )
    .unwrap();

    // Explicit absolute theme_file path wins over inline [theme].
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r##"
theme_file = "{}"

[theme]
prompt_gutter = "#123456"
"##,
            theme_path.display()
        ),
    )
    .unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.theme.prompt_gutter.color(),
        ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)
    );
    assert_eq!(cfg.theme.agent_text.color(), ratatui::style::Color::Red);

    // Relative theme_file resolves against the config file directory.
    let cfg_path2 = dir.path().join("config2.toml");
    std::fs::write(
        &cfg_path2,
        r#"
theme_file = "theme.toml"
"#,
    )
    .unwrap();
    let cfg2 = AppConfig::from_file(&cfg_path2).unwrap();
    assert_eq!(
        cfg2.theme.prompt_gutter.color(),
        ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)
    );

    // Missing theme file is a hard error.
    let cfg_path3 = dir.path().join("config3.toml");
    std::fs::write(&cfg_path3, "theme_file = \"missing.toml\"\n").unwrap();
    assert!(AppConfig::from_file(&cfg_path3).is_err());

    // Invalid theme file TOML is a hard error.
    let bad_theme = dir.path().join("bad_theme.toml");
    std::fs::write(&bad_theme, "prompt_gutter = \"not_a_color\"\n").unwrap();
    let cfg_path4 = dir.path().join("config4.toml");
    std::fs::write(
        &cfg_path4,
        format!("theme_file = \"{}\"\n", bad_theme.display()),
    )
    .unwrap();
    assert!(AppConfig::from_file(&cfg_path4).is_err());
}

#[test]
fn theme_toml_auto_discovered_next_to_config_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("theme.toml"),
        r##"
prompt_gutter = "#654321"
"##,
    )
    .unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "default_agent = \"opencode\"\n").unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.theme.prompt_gutter.color(),
        ratatui::style::Color::Rgb(0x65, 0x43, 0x21)
    );

    // Without a theme.toml next to the config, built-in defaults apply.
    let dir2 = tempfile::tempdir().unwrap();
    let cfg_path2 = dir2.path().join("config.toml");
    std::fs::write(&cfg_path2, "default_agent = \"opencode\"\n").unwrap();
    let cfg2 = AppConfig::from_file(&cfg_path2).unwrap();
    assert_eq!(
        cfg2.theme.prompt_gutter.color(),
        ratatui::style::Color::Rgb(0xa6, 0xe3, 0xa1)
    );
}

#[test]
fn parses_and_validates_status_bar_in_config() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
[status_bar]
chat_format = " #{agent} [#{mode}]%=#{help}"
index_format = " #{mode} | #{messages}%=#{help}"
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(
        cfg.status_bar.chat_format,
        crate::status_bar::ChatStatusBarFormat::parse(" #{agent} [#{mode}]%=#{help}").unwrap()
    );
    assert_eq!(
        cfg.status_bar.index_format,
        crate::status_bar::IndexStatusBarFormat::parse(" #{mode} | #{messages}%=#{help}").unwrap()
    );

    for bad_toml in [
        "[status_bar]\nchat_format = \"#{unknown_var}\"\n",
        "[status_bar]\nindex_format = \"#{ctx}\"\n",
    ] {
        let bad = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(bad.path(), bad_toml).unwrap();
        assert!(AppConfig::from_file(bad.path()).is_err());
    }
}

#[test]
fn parses_sessions_config_with_delete_on_exit_default_true() {
    let defaults = AppConfig::default();
    assert!(defaults.sessions.enabled);
    assert!(defaults.sessions.delete_agent_session_on_exit);
    assert_eq!(defaults.sessions.max_replay_bytes, 16 * 1024);
    assert!(defaults.sessions.db_path.is_none());

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
[sessions]
enabled = true
db_path = "/tmp/devacp-custom-sessions.db"
delete_agent_session_on_exit = false
max_replay_bytes = 4096
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert!(cfg.sessions.enabled);
    assert_eq!(
        cfg.sessions.db_path.as_deref(),
        Some(std::path::Path::new("/tmp/devacp-custom-sessions.db"))
    );
    assert!(!cfg.sessions.delete_agent_session_on_exit);
    assert_eq!(cfg.sessions.max_replay_bytes, 4096);
}

#[test]
fn parses_memory_config_with_allow_agent_write_default_true() {
    let defaults = AppConfig::default();
    assert!(defaults.memory.enabled);
    assert!(defaults.memory.allow_agent_write);
    assert_eq!(defaults.memory.max_memories_per_repo, 500);
    assert_eq!(defaults.memory.max_memory_bytes, 16 * 1024);

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
[memory]
enabled = true
allow_agent_write = false
max_memories_per_repo = 100
max_memory_bytes = 4096
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert!(cfg.memory.enabled);
    assert!(!cfg.memory.allow_agent_write);
    assert_eq!(cfg.memory.max_memories_per_repo, 100);
    assert_eq!(cfg.memory.max_memory_bytes, 4096);
}

#[test]
fn parses_global_and_per_agent_message_format_and_rejects_invalid() {
    let defaults = AppConfig::default();
    assert_eq!(defaults.message_format, MessageFormat::Markdown);

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
default_agent = "opencode"
message_format = "raw"

[agents.opencode]
command = "opencode"
args = ["acp"]
message_format = "markdown"

[agents.custom]
command = "custom-acp"
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(cfg.message_format, MessageFormat::Raw);
    let (_, opencode_preset) = cfg.resolve_agent(Some("opencode"), None).unwrap();
    let (_, custom_preset) = cfg.resolve_agent(Some("custom"), None).unwrap();
    assert_eq!(
        cfg.effective_message_format(&opencode_preset),
        MessageFormat::Markdown
    );
    assert_eq!(
        cfg.effective_message_format(&custom_preset),
        MessageFormat::Raw
    );

    let bad = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(bad.path(), "message_format = \"html\"\n").unwrap();
    assert!(AppConfig::from_file(bad.path()).is_err());
}

#[test]
fn parses_clipboard_command_as_string_or_array_and_rejects_invalid() {
    let defaults = AppConfig::default();
    assert!(defaults.clipboard_command.is_none());

    let as_str = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        as_str.path(),
        "clipboard_command = \"xclip -selection clipboard\"\n",
    )
    .unwrap();
    let cfg_str = AppConfig::from_file(as_str.path()).unwrap();
    assert_eq!(
        cfg_str.clipboard_command,
        Some(ClipboardCommand {
            program: "xclip".into(),
            args: vec!["-selection".into(), "clipboard".into()],
        })
    );

    let as_arr = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        as_arr.path(),
        "clipboard_command = [\"wl-copy\", \"--trim-newline\"]\n",
    )
    .unwrap();
    let cfg_arr = AppConfig::from_file(as_arr.path()).unwrap();
    assert_eq!(
        cfg_arr.clipboard_command,
        Some(ClipboardCommand {
            program: "wl-copy".into(),
            args: vec!["--trim-newline".into()],
        })
    );

    for bad_toml in [
        "clipboard_command = \"\"\n",
        "clipboard_command = []\n",
        "clipboard_command = [\"   \"]\n",
        "clipboard_command = \"wl-copy 'unclosed\"\n",
        "clipboard_command = [\"wl-copy\\n\"]\n",
    ] {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), bad_toml).unwrap();
        assert!(
            AppConfig::from_file(f.path()).is_err(),
            "expected error for {bad_toml:?}"
        );
    }
}

#[test]
fn layers_global_and_project_configs_with_relative_theme_files() {
    let global_dir = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();

    let global_theme = global_dir.path().join("global-theme.toml");
    std::fs::write(&global_theme, "prompt_gutter = \"#112233\"\n").unwrap();

    let global_cfg = global_dir.path().join("config.toml");
    std::fs::write(
        &global_cfg,
        r#"
default_agent = "agy"
theme_file = "global-theme.toml"

[mcp]
max_search_matches = 25
max_tree_entries = 150

[keybindings]
help = "F2"

[agents.global_custom]
command = "global-agent"
args = ["--acp"]
"#,
    )
    .unwrap();

    let dot_devacp = project_dir.path().join(".devacp.toml");
    std::fs::write(
        &dot_devacp,
        r#"
default_agent = "opencode"

[mcp]
max_search_matches = 40
"#,
    )
    .unwrap();

    let devacp_toml = project_dir.path().join("devacp.toml");
    std::fs::write(
        &devacp_toml,
        r#"
[mcp]
max_search_matches = 12
"#,
    )
    .unwrap();

    // Global theme_file remains resolved against global_dir even when project layers merge on top.
    let merged = AppConfig::load_with_layers(&[&global_cfg, &dot_devacp, &devacp_toml]).unwrap();
    assert_eq!(merged.default_agent, "opencode");
    assert_eq!(merged.mcp.max_search_matches, 12);
    assert_eq!(merged.mcp.max_tree_entries, 150);
    assert_eq!(merged.keybindings.help.display_joined(), "F2");
    assert!(merged.agents.contains_key("global_custom"));
    assert!(merged.agents.contains_key("agy"));
    assert_eq!(
        merged.theme.prompt_gutter,
        crate::theme::ThemeColor(ratatui::style::Color::Rgb(0x11, 0x22, 0x33))
    );

    // Project theme_file overrides global theme_file and resolves relative to project_dir.
    let project_theme = project_dir.path().join("proj-theme.toml");
    std::fs::write(&project_theme, "prompt_gutter = \"#445566\"\n").unwrap();
    std::fs::write(
        &devacp_toml,
        r#"
theme_file = "proj-theme.toml"
"#,
    )
    .unwrap();

    let merged_proj_theme =
        AppConfig::load_with_layers(&[&global_cfg, &dot_devacp, &devacp_toml]).unwrap();
    assert_eq!(
        merged_proj_theme.theme.prompt_gutter,
        crate::theme::ThemeColor(ratatui::style::Color::Rgb(0x44, 0x55, 0x66))
    );
}

#[test]
fn parses_and_validates_podman_agent_presets() {
    let ok = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        ok.path(),
        r#"
[agents.opencode_box]
runtime = "podman"
image = "localhost/devacp-opencode:latest"
command = "opencode"
args = ["acp"]
network = "bridge"
auth_dirs = [
    ".config/opencode",
    { path = ".local/share/opencode", read_only = true },
]
env = { LOG_LEVEL = "warn" }
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(ok.path()).unwrap();
    let preset = &cfg.agents["opencode_box"];
    assert_eq!(preset.runtime, AgentRuntime::Podman);
    assert_eq!(
        preset.image.as_deref(),
        Some("localhost/devacp-opencode:latest")
    );
    assert_eq!(preset.network.as_deref(), Some("bridge"));
    assert_eq!(
        preset.auth_dirs,
        vec![
            AuthDirMount {
                path: PathBuf::from(".config/opencode"),
                read_only: false,
            },
            AuthDirMount {
                path: PathBuf::from(".local/share/opencode"),
                read_only: true,
            },
        ]
    );

    let invalid_cases = [
        // Missing image with runtime = "podman"
        "[agents.bad]\nruntime = \"podman\"\ncommand = \"agy\"\n",
        // Podman fields set with default host runtime
        "[agents.bad]\ncommand = \"agy\"\nimage = \"localhost/agy:1\"\n",
        "[agents.bad]\ncommand = \"agy\"\nauth_dirs = [\".gemini\"]\n",
        // Leading '-' injection in image / network
        "[agents.bad]\nruntime = \"podman\"\nimage = \"-v/etc:/etc\"\ncommand = \"agy\"\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\nnetwork = \"--privileged\"\ncommand = \"agy\"\n",
        // Forbidden sensitive host directories and traversal
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".ssh\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".gnupg\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".ssh/keys\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".aws\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".config/containers\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\"../foo\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\"/etc/passwd\"]\n",
        "[agents.bad]\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".gemini:ro,privileged\"]\n",
    ];

    for bad_toml in invalid_cases {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), bad_toml).unwrap();
        assert!(
            AppConfig::from_file(f.path()).is_err(),
            "expected error for:\n{bad_toml}"
        );
    }
}

#[test]
fn parses_and_resolves_layered_reference_repos() {
    let global_dir = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();

    let global_cfg = global_dir.path().join("config.toml");
    std::fs::write(
        &global_cfg,
        r#"
[refs.linux]
path = "trees/linux"
description = "Linux kernel source"
mount_in_env = true
"#,
    )
    .unwrap();

    let project_cfg = project_dir.path().join(".devacp.toml");
    std::fs::write(
        &project_cfg,
        r#"
[refs.xkbcommon]
path = "../xkbcommon"
description = "libxkbcommon"
"#,
    )
    .unwrap();

    let cfg = AppConfig::load_with_layers(&[&global_cfg, &project_cfg]).unwrap();
    assert_eq!(
        cfg.refs["linux"].path,
        global_dir.path().join("trees/linux")
    );
    assert!(cfg.refs["linux"].mount_in_env);
    assert_eq!(
        cfg.refs["xkbcommon"].path,
        project_dir.path().join("../xkbcommon")
    );
    assert!(!cfg.refs["xkbcommon"].mount_in_env);

    for bad_name in ["primary", "main", "-bad", "foo/bar"] {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            f.path(),
            format!("[refs.\"{bad_name}\"]\npath = \"/tmp\"\n"),
        )
        .unwrap();
        assert!(
            AppConfig::from_file(f.path()).is_err(),
            "expected error for ref name {bad_name:?}"
        );
    }
}

#[test]
fn parses_and_resolves_layered_environments() {
    let global_dir = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();

    let global_cfg = global_dir.path().join("config.toml");
    std::fs::write(
        &global_cfg,
        r#"
[envs.host]
driver = "local"

[envs.vm]
driver = "ssh"
host = "kernel-devbox"
workdir = "/src/linux"
"#,
    )
    .unwrap();

    let project_cfg = project_dir.path().join(".devacp.toml");
    std::fs::write(
        &project_cfg,
        r#"
default_env = "linux-clang"

[envs.linux-clang]
driver = "podman"
image = "localhost/linux-dev:clang-19"
mount = "rw"
build_dir = "build-clang"
network = "none"
cache_dirs = [{ host = ".ccache", container = "/ccache" }]
"#,
    )
    .unwrap();

    let cfg = AppConfig::load_with_layers(&[&global_cfg, &project_cfg]).unwrap();
    let (resolved_name, resolved_env) = cfg.resolve_env(None).unwrap().unwrap();
    assert_eq!(resolved_name, "linux-clang");
    assert_eq!(
        resolved_env.build_dir.as_deref(),
        Some(project_dir.path().join("build-clang").as_path())
    );
    assert_eq!(
        resolved_env.cache_dirs[0].host,
        project_dir.path().join(".ccache")
    );
    assert!(cfg.resolve_env(Some("vm")).unwrap().is_some());
    assert!(cfg.resolve_env(Some("missing")).is_err());

    // Unknown default_env fails config load cleanly.
    let bad_default = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(bad_default.path(), "default_env = \"nonexistent\"\n").unwrap();
    assert!(AppConfig::from_file(bad_default.path()).is_err());
}

#[test]
fn parses_http_mcp_transport_and_edit_access_mode() {
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), "[mcp]\ntransport = \"http\"\naccess = \"edit\"\n").unwrap();
    let cfg = AppConfig::from_file(f.path()).unwrap();
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.access, McpAccessMode::Edit);
}

#[test]
fn parses_and_validates_ssh_and_podman_agent_presets() {
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        f.path(),
        r#"
[agents.remote_opencode]
runtime = "ssh"
host = "build-box.internal"
command = "opencode"
args = ["acp"]

[agents.podman_default_entrypoint]
runtime = "podman"
image = "ghcr.io/anomalyco/opencode:latest"
args = ["acp"]
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(f.path()).unwrap();
    assert_eq!(cfg.agents["remote_opencode"].runtime, AgentRuntime::Ssh);
    assert_eq!(
        cfg.agents["remote_opencode"].host.as_deref(),
        Some("build-box.internal")
    );
    assert_eq!(
        cfg.agents["podman_default_entrypoint"].runtime,
        AgentRuntime::Podman
    );
    assert!(cfg.agents["podman_default_entrypoint"].command.is_empty());

    for invalid in [
        // Missing host on ssh runtime
        "[agents.bad]\nruntime = \"ssh\"\ncommand = \"opencode\"\n",
        // Empty command on host or ssh runtime
        "[agents.bad]\ncommand = \"\"\n",
        "[agents.bad]\nruntime = \"ssh\"\nhost = \"box\"\ncommand = \"\"\n",
        // Podman fields on ssh runtime
        "[agents.bad]\nruntime = \"ssh\"\nhost = \"box\"\nimage = \"img:1\"\ncommand = \"opencode\"\n",
        // Host runtime with ssh host
        "[agents.bad]\nhost = \"box\"\ncommand = \"opencode\"\n",
        // Invalid host token on ssh
        "[agents.bad]\nruntime = \"ssh\"\nhost = \"-oProxyCommand=evil\"\ncommand = \"opencode\"\n",
    ] {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), invalid).unwrap();
        assert!(
            AppConfig::from_file(tmp.path()).is_err(),
            "Expected invalid config to fail:\n{invalid}"
        );
    }
}

#[test]
fn example_config_parses_and_validates() {
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), include_str!("../../devacp.toml.example")).unwrap();
    let cfg = AppConfig::from_file(f.path()).unwrap();
    assert_eq!(cfg.default_agent, "agy");
    assert_eq!(cfg.keybindings, KeyBindings::default());
    assert_eq!(cfg.status_bar, StatusBarConfig::default());
    assert!(cfg.agents.contains_key("opencode"));
    assert!(cfg.agents.contains_key("agy"));
    cfg.keybindings.validate().unwrap();
}
