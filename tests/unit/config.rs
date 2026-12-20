// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sandbox::SandboxDriverKind;

#[test]
fn default_config_resolves_agy() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("agy.toml"),
        "name = \"agy\"\ncommand = \"agy\"\nargs = [\"acp\"]\n",
    )
    .unwrap();
    let cfg = AppConfig::load_with_presets(None, None, Some(dir.path()), None, None).unwrap();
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
"#,
    )
    .unwrap();

    let agents_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        agents_dir.path().join("custom.toml"),
        "name = \"custom\"\ncommand = \"custom-acp\"\nargs = [\"--stdio\"]\n",
    )
    .unwrap();

    let cfg =
        AppConfig::load_with_presets(Some(tmp.path()), None, Some(agents_dir.path()), None, None)
            .unwrap();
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
chat_user_gutter = "#123456"
chat_agent_gutter = "magenta"
chat_thinking_gutter = 240
"##,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(
        cfg.theme.chat_user_gutter.color(),
        ratatui::style::Color::Rgb(0x12, 0x34, 0x56)
    );
    assert_eq!(
        cfg.theme.chat_agent_gutter.color(),
        ratatui::style::Color::Magenta
    );
    assert_eq!(
        cfg.theme.chat_thinking_gutter.color(),
        ratatui::style::Color::Indexed(240)
    );
    assert_eq!(
        cfg.theme.ui_divider.color(),
        ratatui::style::Color::Rgb(0x45, 0x47, 0x5a)
    );

    let bad = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        bad.path(),
        r#"
[theme]
chat_user_gutter = "not_a_color"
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
chat_user_gutter = "#abcdef"
chat_agent_text = "red"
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
chat_user_gutter = "#123456"
"##,
            theme_path.display()
        ),
    )
    .unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.theme.chat_user_gutter.color(),
        ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)
    );
    assert_eq!(
        cfg.theme.chat_agent_text.color(),
        ratatui::style::Color::Red
    );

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
        cfg2.theme.chat_user_gutter.color(),
        ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)
    );

    // Missing theme file is a hard error.
    let cfg_path3 = dir.path().join("config3.toml");
    std::fs::write(&cfg_path3, "theme_file = \"missing.toml\"\n").unwrap();
    assert!(AppConfig::from_file(&cfg_path3).is_err());

    // Invalid theme file TOML is a hard error.
    let bad_theme = dir.path().join("bad_theme.toml");
    std::fs::write(&bad_theme, "chat_user_gutter = \"not_a_color\"\n").unwrap();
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
chat_user_gutter = "#654321"
"##,
    )
    .unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "default_agent = \"opencode\"\n").unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.theme.chat_user_gutter.color(),
        ratatui::style::Color::Rgb(0x65, 0x43, 0x21)
    );

    // Without a theme.toml next to the config, built-in defaults apply.
    let dir2 = tempfile::tempdir().unwrap();
    let cfg_path2 = dir2.path().join("config.toml");
    std::fs::write(&cfg_path2, "default_agent = \"opencode\"\n").unwrap();
    let cfg2 = AppConfig::from_file(&cfg_path2).unwrap();
    assert_eq!(
        cfg2.theme.chat_user_gutter.color(),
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
fn parses_interactive_shell_with_default_none_and_validation() {
    let defaults = AppConfig::default();
    assert!(defaults.interactive_shell.is_none());

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
interactive_shell = "/bin/bash"
"#,
    )
    .unwrap();
    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(cfg.interactive_shell.as_deref(), Some("/bin/bash"));

    // Control characters in the shell string must be rejected.
    let bad = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(bad.path(), "interactive_shell = \"/bin/ba\nsh\"\n").unwrap();
    assert!(AppConfig::from_file(bad.path()).is_err());

    // An empty shell string must be rejected.
    let empty = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(empty.path(), "interactive_shell = \"   \"\n").unwrap();
    assert!(AppConfig::from_file(empty.path()).is_err());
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
"#,
    )
    .unwrap();

    let agents_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        agents_dir.path().join("opencode.toml"),
        "name = \"opencode\"\ncommand = \"opencode\"\nargs = [\"acp\"]\nmessage_format = \"markdown\"\n",
    )
    .unwrap();
    std::fs::write(
        agents_dir.path().join("custom.toml"),
        "name = \"custom\"\ncommand = \"custom-acp\"\n",
    )
    .unwrap();

    let cfg =
        AppConfig::load_with_presets(Some(tmp.path()), None, Some(agents_dir.path()), None, None)
            .unwrap();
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
    std::fs::write(&global_theme, "chat_user_gutter = \"#112233\"\n").unwrap();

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
    assert_eq!(
        merged.theme.chat_user_gutter,
        crate::theme::ThemeColor(ratatui::style::Color::Rgb(0x11, 0x22, 0x33))
    );

    // Project theme_file overrides global theme_file and resolves relative to project_dir.
    let project_theme = project_dir.path().join("proj-theme.toml");
    std::fs::write(&project_theme, "chat_user_gutter = \"#445566\"\n").unwrap();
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
        merged_proj_theme.theme.chat_user_gutter,
        crate::theme::ThemeColor(ratatui::style::Color::Rgb(0x44, 0x55, 0x66))
    );
}

#[test]
fn parses_and_validates_podman_agent_presets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("opencode_box.toml"),
        r#"
name = "opencode_box"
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

    let cfg = AppConfig::load_with_presets(None, None, Some(dir.path()), None, None).unwrap();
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
        "name = \"bad\"\nruntime = \"podman\"\ncommand = \"agy\"\n",
        // Leading '-' injection in image / network
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"-v/etc:/etc\"\ncommand = \"agy\"\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\nnetwork = \"--privileged\"\ncommand = \"agy\"\n",
        // Forbidden sensitive host directories and traversal
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".ssh\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".gnupg\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".ssh/keys\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".aws\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".config/containers\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\"../foo\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\"/etc/passwd\"]\n",
        "name = \"bad\"\nruntime = \"podman\"\nimage = \"localhost/agy:1\"\ncommand = \"agy\"\nauth_dirs = [\".gemini:ro,privileged\"]\n",
    ];

    for bad_toml in invalid_cases {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("bad.toml"), bad_toml).unwrap();
        assert!(
            AppConfig::load_with_presets(None, None, Some(d.path()), None, None).is_err(),
            "expected error for:\n{bad_toml}"
        );
    }

    // Podman/ssh fields set with default host runtime are ignored with a warning.
    let ignored_cases = [
        "name = \"ignored\"\ncommand = \"agy\"\nimage = \"localhost/agy:1\"\n",
        "name = \"ignored\"\ncommand = \"agy\"\nauth_dirs = [\".gemini\"]\n",
        "name = \"ignored\"\ncommand = \"agy\"\nnetwork = \"bridge\"\n",
        "name = \"ignored\"\ncommand = \"agy\"\nhost = \"box\"\n",
    ];

    for ignored_toml in ignored_cases {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("ignored.toml"), ignored_toml).unwrap();
        let cfg = AppConfig::load_with_presets(None, None, Some(d.path()), None, None).unwrap();
        assert_eq!(cfg.agents["ignored"].runtime, AgentRuntime::Host);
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
mount_in_sandbox = true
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
    assert!(cfg.refs["linux"].mount_in_sandbox);
    assert_eq!(
        cfg.refs["xkbcommon"].path,
        project_dir.path().join("../xkbcommon")
    );
    assert!(!cfg.refs["xkbcommon"].mount_in_sandbox);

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
fn discovers_sandbox_presets_with_precedence_and_resolves_default() {
    let low = tempfile::tempdir().unwrap();
    let high = tempfile::tempdir().unwrap();
    std::fs::write(
        low.path().join("shared.toml"),
        r#"
name = "shared"
driver = "local"
build_dir = "/tmp/low-build"
"#,
    )
    .unwrap();
    std::fs::write(
        low.path().join("only_low.toml"),
        r#"
name = "only_low"
driver = "ssh"
host = "kernel-devbox"
workdir = "/src/linux"
"#,
    )
    .unwrap();
    std::fs::write(
        high.path().join("shared.toml"),
        r#"
name = "shared"
driver = "podman"
image = "localhost/linux-dev:clang-19"
mount = "rw"
network = "none"
"#,
    )
    .unwrap();

    // The extra directory has the highest precedence and replaces the
    // same-named preset wholesale; presets from lower directories remain.
    let cfg = AppConfig::load_with_presets(None, None, None, Some(high.path()), None).unwrap();
    assert_eq!(cfg.sandboxes["shared"].driver, SandboxDriverKind::Podman);

    let (name, resolved) = cfg.resolve_sandbox(Some("shared")).unwrap().unwrap();
    assert_eq!(name, "shared");
    assert_eq!(resolved.driver, SandboxDriverKind::Podman);
    assert!(cfg.resolve_sandbox(Some("missing")).is_err());

    // Duplicate name within one directory is a parse error.
    let dup = tempfile::tempdir().unwrap();
    std::fs::write(
        dup.path().join("a.toml"),
        "name = \"dup\"\ndriver = \"local\"\n",
    )
    .unwrap();
    std::fs::write(
        dup.path().join("b.toml"),
        "name = \"dup\"\ndriver = \"ssh\"\nhost = \"box\"\n",
    )
    .unwrap();
    let err = discover_sandbox_presets(&[dup.path().to_path_buf()]).unwrap_err();
    assert!(format!("{err:#}").contains("Duplicate sandbox preset name 'dup'"));

    // Missing `name` field fails to parse.
    let no_name = tempfile::tempdir().unwrap();
    std::fs::write(no_name.path().join("x.toml"), "driver = \"local\"\n").unwrap();
    assert!(discover_sandbox_presets(&[no_name.path().to_path_buf()]).is_err());

    // Invalid preset name is rejected.
    let bad_name = tempfile::tempdir().unwrap();
    std::fs::write(
        bad_name.path().join("x.toml"),
        "name = \"-bad\"\ndriver = \"local\"\n",
    )
    .unwrap();
    assert!(discover_sandbox_presets(&[bad_name.path().to_path_buf()]).is_err());

    // Non-TOML files are ignored.
    let mixed = tempfile::tempdir().unwrap();
    std::fs::write(mixed.path().join("notes.txt"), "name = \"ignored\"\n").unwrap();
    std::fs::write(
        mixed.path().join("ok.toml"),
        "name = \"ok\"\ndriver = \"local\"\n",
    )
    .unwrap();
    let catalog = discover_sandbox_presets(&[mixed.path().to_path_buf()]).unwrap();
    assert_eq!(catalog.len(), 1);
    assert!(catalog.contains_key("ok"));

    // Unknown default_sandbox fails config load cleanly.
    let bad_default = tempfile::tempdir().unwrap();
    std::fs::write(
        bad_default.path().join("config.toml"),
        "default_sandbox = \"nonexistent\"\n",
    )
    .unwrap();
    assert!(AppConfig::load_with_presets(
        Some(&bad_default.path().join("config.toml")),
        None,
        None,
        None,
        None
    )
    .is_err());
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
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("remote_opencode.toml"),
        r#"
name = "remote_opencode"
runtime = "ssh"
host = "build-box.internal"
command = "opencode"
args = ["acp"]
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("podman_default_entrypoint.toml"),
        r#"
name = "podman_default_entrypoint"
runtime = "podman"
image = "ghcr.io/anomalyco/opencode:latest"
args = ["acp"]
"#,
    )
    .unwrap();

    let cfg = AppConfig::load_with_presets(None, None, Some(dir.path()), None, None).unwrap();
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
        "name = \"bad\"\nruntime = \"ssh\"\ncommand = \"opencode\"\n",
        // Empty command on host or ssh runtime
        "name = \"bad\"\ncommand = \"\"\n",
        "name = \"bad\"\nruntime = \"ssh\"\nhost = \"box\"\ncommand = \"\"\n",
        // Invalid host token on ssh
        "name = \"bad\"\nruntime = \"ssh\"\nhost = \"-oProxyCommand=evil\"\ncommand = \"opencode\"\n",
    ] {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("bad.toml"), invalid).unwrap();
        assert!(
            AppConfig::load_with_presets(None, None, Some(d.path()), None, None).is_err(),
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
    assert_eq!(cfg.edit_preview_lines, DEFAULT_EDIT_PREVIEW_LINES);
    assert_eq!(cfg.search_preview_lines, DEFAULT_SEARCH_PREVIEW_LINES);
    assert_eq!(cfg.keybindings, KeyBindings::default());
    assert_eq!(cfg.status_bar, StatusBarConfig::default());
    cfg.keybindings.validate().unwrap();

    // Custom edit_preview_lines / search_preview_lines = 0 disables inline truncation.
    let f2 = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        f2.path(),
        "edit_preview_lines = 0\nsearch_preview_lines = 0\n",
    )
    .unwrap();
    let cfg2 = AppConfig::from_file(f2.path()).unwrap();
    assert_eq!(cfg2.edit_preview_lines, 0);
    assert_eq!(cfg2.search_preview_lines, 0);
}

#[test]
fn discovers_presets_with_precedence_and_rejects_duplicates() {
    let low = tempfile::tempdir().unwrap();
    let high = tempfile::tempdir().unwrap();
    std::fs::write(
        low.path().join("shared.toml"),
        "name = \"shared\"\ncommand = \"low-agent\"\n",
    )
    .unwrap();
    std::fs::write(
        low.path().join("only_low.toml"),
        "name = \"only_low\"\ncommand = \"low-only\"\n",
    )
    .unwrap();
    std::fs::write(
        high.path().join("shared.toml"),
        "name = \"shared\"\ncommand = \"high-agent\"\n",
    )
    .unwrap();

    let catalog = discover_agent_presets(&[low.path().to_path_buf(), high.path().to_path_buf()])
        .unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog["shared"].command, "high-agent");
    assert_eq!(catalog["only_low"].command, "low-only");

    // Duplicate name within one directory is a parse error.
    let dup = tempfile::tempdir().unwrap();
    std::fs::write(
        dup.path().join("a.toml"),
        "name = \"dup\"\ncommand = \"one\"\n",
    )
    .unwrap();
    std::fs::write(
        dup.path().join("b.toml"),
        "name = \"dup\"\ncommand = \"two\"\n",
    )
    .unwrap();
    let err = discover_agent_presets(&[dup.path().to_path_buf()]).unwrap_err();
    assert!(format!("{err:#}").contains("Duplicate agent preset name 'dup'"));

    // Missing `name` field fails to parse.
    let no_name = tempfile::tempdir().unwrap();
    std::fs::write(no_name.path().join("x.toml"), "command = \"x\"\n").unwrap();
    assert!(discover_agent_presets(&[no_name.path().to_path_buf()]).is_err());

    // Invalid preset name is rejected.
    let bad_name = tempfile::tempdir().unwrap();
    std::fs::write(
        bad_name.path().join("x.toml"),
        "name = \"-bad\"\ncommand = \"x\"\n",
    )
    .unwrap();
    assert!(discover_agent_presets(&[bad_name.path().to_path_buf()]).is_err());

    // Non-TOML files are ignored.
    let mixed = tempfile::tempdir().unwrap();
    std::fs::write(mixed.path().join("notes.txt"), "name = \"ignored\"\n").unwrap();
    std::fs::write(
        mixed.path().join("ok.toml"),
        "name = \"ok\"\ncommand = \"ok-agent\"\n",
    )
    .unwrap();
    let catalog = discover_agent_presets(&[mixed.path().to_path_buf()]).unwrap();
    assert_eq!(catalog.len(), 1);
    assert!(catalog.contains_key("ok"));
}

#[test]
fn discovers_and_resolves_trusted_projects_including_worktrees_and_rejects_local_repo_projects() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repos/kbd");
    let wt_dir = tmp.path().join("worktrees/kbd-fix");
    let ref_linux = tmp.path().join("refs/linux");
    let ref_xkb = tmp.path().join("refs/xkb");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&ref_linux).unwrap();
    std::fs::create_dir_all(&ref_xkb).unwrap();

    let git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(cwd).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    };
    git(&repo_dir, &["init"]);
    git(&repo_dir, &["config", "user.name", "Test"]);
    git(&repo_dir, &["config", "user.email", "t@example.com"]);
    std::fs::write(repo_dir.join("README"), "hi\n").unwrap();
    git(&repo_dir, &["add", "README"]);
    git(&repo_dir, &["commit", "-m", "init"]);
    git(
        &repo_dir,
        &["worktree", "add", &wt_dir.to_string_lossy(), "-b", "fix"],
    );

    let sandboxes_dir = tmp.path().join("sandboxes");
    std::fs::create_dir_all(&sandboxes_dir).unwrap();
    std::fs::write(
        sandboxes_dir.join("fedora.toml"),
        r#"
name = "fedora"
driver = "podman"
image = "fedora:41"
sandbox_prepare = ["dnf install -y gcc"]
"#,
    )
    .unwrap();
    std::fs::write(
        sandboxes_dir.join("local.toml"),
        "name = \"local\"\ndriver = \"local\"\n",
    )
    .unwrap();

    let projects_dir = tmp.path().join("projects");
    std::fs::create_dir_all(&projects_dir).unwrap();
    let user_cfg = tmp.path().join("config.toml");
    std::fs::write(
        &user_cfg,
        format!(
            r#"
[projects.kbd]
path = "{}"
sandbox = "fedora"
sandbox_prepare = ["dnf install -y flex"]

[projects.kbd.refs.linux]
path = "{}"
"#,
            repo_dir.display(),
            ref_linux.display(),
        ),
    )
    .unwrap();

    // Standalone file overrides `[projects.kbd]` wholesale.
    std::fs::write(
        projects_dir.join("kbd.toml"),
        r#"
name = "kbd"
path = "../repos/kbd"
sandbox = "fedora"
sandbox_shell = "/bin/bash"
commit_changes = false
sandbox_prepare = ["dnf install -y flex bison"]

[refs.xkb]
path = "../refs/xkb"
mount_in_sandbox = true
"#,
    )
    .unwrap();

    let cfg = AppConfig::load_with_presets(
        Some(&user_cfg),
        None,
        None,
        Some(&sandboxes_dir),
        Some(&projects_dir),
    )
    .unwrap();
    assert_eq!(cfg.projects.len(), 1);
    assert_eq!(
        cfg.projects["kbd"].sandbox_prepare,
        vec!["dnf install -y flex bison"]
    );
    assert!(!cfg.projects["kbd"].refs.contains_key("linux"));
    assert!(cfg.projects["kbd"].refs["xkb"].mount_in_sandbox);

    // Matches both the main repo AND its linked git worktree via common_root.
    let main_ctx = RepoContext::discover(Some(&repo_dir)).unwrap();
    let wt_ctx = RepoContext::discover(Some(&wt_dir)).unwrap();
    assert_eq!(cfg.match_project(&main_ctx).unwrap().0, "kbd");
    assert_eq!(cfg.match_project(&wt_ctx).unwrap().0, "kbd");

    let (sb_name, sb_cfg) = cfg.resolve_effective_sandbox(None, Some(&wt_ctx)).unwrap().unwrap();
    assert_eq!(sb_name, "fedora");
    assert_eq!(
        sb_cfg.sandbox_prepare,
        vec!["dnf install -y gcc", "dnf install -y flex bison"]
    );
    assert_eq!(sb_cfg.effective_shell().program, "/bin/bash");
    assert!(!sb_cfg.commit_changes);

    let refs = cfg.resolve_effective_refs(Some(&wt_ctx), &[]).unwrap();
    assert!(refs.get("xkb").is_some());

    // CLI `--sandbox local` ignores sandbox_prepare (warns instead of failing).
    assert!(cfg.resolve_effective_sandbox(Some("local"), Some(&wt_ctx)).is_ok());

    // Repo-local `.devacp.toml` defining `[projects]` must be rejected as untrusted.
    let bad_repo = tmp.path().join("untrusted");
    std::fs::create_dir_all(&bad_repo).unwrap();
    std::fs::write(
        bad_repo.join(".devacp.toml"),
        "[projects.evil]\npath = \"/tmp\"\nsandbox_prepare = [\"id\"]\n",
    )
    .unwrap();
    let err = AppConfig::load_with_presets(
        None,
        Some(&bad_repo),
        None,
        Some(&sandboxes_dir),
        Some(&projects_dir),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("cannot define [projects]"));
}

#[test]
fn stock_sandbox_presets_in_repo_parse_and_validate() {
    use crate::sandbox::{SandboxDriverKind, SandboxMountMode};

    let stock_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/sandboxes");
    let presets = discover_sandbox_presets(&[stock_dir]).unwrap();
    assert!(presets.contains_key("host"));
    assert!(presets.contains_key("fedora"));
    assert!(presets.contains_key("ubuntu"));
    assert!(presets.contains_key("ubuntu-vm"));

    assert_eq!(presets["host"].driver, SandboxDriverKind::Local);

    for (name, image) in [
        ("fedora", "registry.fedoraproject.org/fedora:latest"),
        ("ubuntu", "docker.io/library/ubuntu:24.04"),
    ] {
        let cfg = &presets[name];
        assert_eq!(cfg.driver, SandboxDriverKind::Podman);
        assert_eq!(cfg.image.as_deref(), Some(image));
        assert_eq!(cfg.mount, SandboxMountMode::Rw);
        assert_eq!(cfg.network.as_deref(), Some("none"));
        assert!(cfg.commit_changes);
        assert!(cfg.auto_pull);
        assert!(cfg.sandbox_prepare.is_empty());
    }

    let vm = &presets["ubuntu-vm"];
    assert_eq!(vm.driver, SandboxDriverKind::Qemu);
    assert_eq!(
        vm.image_url.as_deref(),
        Some(
            "https://cloud-images.ubuntu.com/releases/resolute/release/ubuntu-26.04-server-cloudimg-amd64.img"
        )
    );
    assert!(vm.image_sha256.is_none());
    assert_eq!(vm.memory_mb, Some(2048));
    assert_eq!(vm.cpus, Some(2));
    assert_eq!(vm.disk_size_gb, Some(20));
    assert_eq!(vm.mount, SandboxMountMode::Rw);
    assert_eq!(vm.network.as_deref(), Some("none"));
    assert!(vm.commit_changes);
    assert!(vm.auto_pull);
    assert!(!vm.allow_sudo);
    assert!(vm.sandbox_prepare.is_empty());
}

#[test]
fn parses_merges_and_validates_trusted_sandbox_allow_commands() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    assert!(Command::new("git").arg("-C").arg(&repo_dir).arg("init").output().unwrap().status.success());

    let global_cfg = tmp.path().join("config.toml");
    let projects_dir = tmp.path().join("projects");
    let sandboxes_dir = tmp.path().join("sandboxes");
    std::fs::create_dir_all(&projects_dir).unwrap();
    std::fs::create_dir_all(&sandboxes_dir).unwrap();

    std::fs::write(
        &global_cfg,
        r#"
sandbox_allow_commands = [["cargo", "check"], ["make"]]
"#,
    )
    .unwrap();
    std::fs::write(
        projects_dir.join("repo.toml"),
        format!(
            "name = \"repo\"\npath = \"{}\"\nsandbox_allow_commands = [[\"cargo\", \"check\"], [\"cargo\", \"test\"]]\n",
            repo_dir.display()
        ),
    )
    .unwrap();

    let cfg = AppConfig::load_with_presets(
        Some(&global_cfg),
        Some(&repo_dir),
        None,
        Some(&sandboxes_dir),
        Some(&projects_dir),
    )
    .unwrap();
    let repo_ctx = RepoContext::discover(Some(&repo_dir)).unwrap();
    let merged = cfg.resolve_effective_sandbox_allow_commands(Some(&repo_ctx));
    assert_eq!(
        merged,
        vec![
            vec!["cargo".to_string(), "check".to_string()],
            vec!["make".to_string()],
            vec!["cargo".to_string(), "test".to_string()],
        ]
    );

    // Reject shell/interpreter wrapper in global config and project profile.
    let bad_global = tmp.path().join("bad.toml");
    std::fs::write(&bad_global, "sandbox_allow_commands = [[\"bash\", \"-c\"]]\n").unwrap();
    assert!(AppConfig::from_file(&bad_global).is_err());

    let bad_proj_dir = tmp.path().join("bad_projects");
    std::fs::create_dir_all(&bad_proj_dir).unwrap();
    std::fs::write(
        bad_proj_dir.join("bad.toml"),
        "name = \"bad\"\npath = \"/tmp\"\nsandbox_allow_commands = [[\"python3\"]]\n",
    )
    .unwrap();
    assert!(
        AppConfig::load_with_presets(
            None,
            Some(&repo_dir),
            None,
            Some(&sandboxes_dir),
            Some(&bad_proj_dir),
        )
        .is_err()
    );

    // Reject sandbox_allow_commands inside repo-local .devacp.toml.
    let untrusted_repo = tmp.path().join("untrusted");
    std::fs::create_dir_all(&untrusted_repo).unwrap();
    std::fs::write(
        untrusted_repo.join(".devacp.toml"),
        "sandbox_allow_commands = [[\"cargo\", \"test\"]]\n",
    )
    .unwrap();
    let err = AppConfig::load_with_presets(
        None,
        Some(&untrusted_repo),
        None,
        Some(&sandboxes_dir),
        Some(&projects_dir),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("cannot define sandbox_allow_commands"));
}

#[test]
fn parses_layers_and_validates_loop_guard_in_config() {
    use crate::loop_guard::{LoopGuardConfig, LoopGuardMode};

    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.toml");
    std::fs::write(
        &global,
        r#"
[loop_guard]
mode = "cancel"
window_size = 20
mcp_warn_after = 2
mcp_error_after = 3
tui_trigger_after = 6
"#,
    )
    .unwrap();

    let project = tmp.path().join("project.toml");
    std::fs::write(
        &project,
        r#"
[loop_guard]
tui_trigger_after = 4
"#,
    )
    .unwrap();

    let merged = AppConfig::load_with_layers(&[&global, &project]).unwrap();
    assert_eq!(merged.loop_guard.mode, LoopGuardMode::Cancel);
    assert_eq!(merged.loop_guard.window_size, 20);
    assert_eq!(merged.loop_guard.mcp_warn_after, 2);
    assert_eq!(merged.loop_guard.mcp_error_after, 3);
    assert_eq!(merged.loop_guard.tui_trigger_after, 4);

    assert_eq!(AppConfig::default().loop_guard, LoopGuardConfig::default());

    for bad_toml in [
        "[loop_guard]\nmcp_error_after = 2\nmcp_warn_after = 3\n",
        "[loop_guard]\nwindow_size = 3\ntui_trigger_after = 5\n",
    ] {
        let bad = tmp.path().join("bad_loop.toml");
        std::fs::write(&bad, bad_toml).unwrap();
        assert!(AppConfig::from_file(&bad).is_err(), "expected validation failure for:\n{bad_toml}");
    }
}

#[test]
fn parses_and_validates_login_args_in_agent_preset() {
    let valid: AgentPreset = toml::from_str(
        r#"
runtime = "podman"
image = "localhost/agy:latest"
command = "agy"
args = ["acp"]
login_args = ["acp", "--login"]
auth_dirs = [".gemini"]
"#,
    )
    .unwrap();
    valid.validate("agy_podman").unwrap();
    assert_eq!(valid.login_args, vec!["acp", "--login"]);

    let invalid: AgentPreset = toml::from_str(
        r#"
command = "agy"
args = ["acp"]
login_args = ["acp\n--login"]
"#,
    )
    .unwrap();
    assert!(invalid.validate("bad_agy").is_err());
}

#[test]
fn project_profile_overrides_agent_mcp_access_and_message_format() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    let agents_dir = tmp.path().join("agents");
    let projects_dir = tmp.path().join("projects");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&projects_dir).unwrap();

    std::fs::write(
        agents_dir.join("agy.toml"),
        "name = \"agy\"\ncommand = \"agy\"\nargs = [\"acp\"]\n",
    )
    .unwrap();
    std::fs::write(
        agents_dir.join("opencode.toml"),
        "name = \"opencode\"\ncommand = \"opencode\"\nargs = [\"acp\"]\n",
    )
    .unwrap();
    std::fs::write(
        projects_dir.join("proj.toml"),
        format!(
            "name = \"proj\"\npath = \"{}\"\ndefault_agent = \"opencode\"\nmcp_access = \"edit\"\nmessage_format = \"raw\"\n",
            repo_dir.display()
        ),
    )
    .unwrap();

    let cfg = AppConfig::load_with_presets(
        None,
        None,
        Some(&agents_dir),
        None,
        Some(&projects_dir),
    )
    .unwrap();
    let repo_ctx = RepoContext::discover(Some(&repo_dir)).unwrap();

    // Project defaults apply when CLI flags are absent.
    let (agent_name, _) = cfg
        .resolve_effective_agent(None, None, Some(&repo_ctx))
        .unwrap();
    assert_eq!(agent_name, "opencode");
    assert_eq!(
        cfg.resolve_effective_mcp_access(None, Some(&repo_ctx)),
        McpAccessMode::Edit
    );
    assert_eq!(
        cfg.resolve_effective_message_format(Some(&repo_ctx)),
        MessageFormat::Raw
    );

    // Explicit CLI overrides win over project defaults.
    let (cli_agent, _) = cfg
        .resolve_effective_agent(Some("agy"), None, Some(&repo_ctx))
        .unwrap();
    assert_eq!(cli_agent, "agy");
    assert_eq!(
        cfg.resolve_effective_mcp_access(Some(McpAccessMode::ReadOnly), Some(&repo_ctx)),
        McpAccessMode::ReadOnly
    );

    // Invalid default_agent identifier fails validation.
    let bad_projects = tmp.path().join("bad_projects");
    std::fs::create_dir_all(&bad_projects).unwrap();
    std::fs::write(
        bad_projects.join("bad.toml"),
        format!(
            "name = \"bad\"\npath = \"{}\"\ndefault_agent = \"bad agent!\"\n",
            repo_dir.display()
        ),
    )
    .unwrap();
    assert!(
        AppConfig::load_with_presets(None, None, Some(&agents_dir), None, Some(&bad_projects))
            .is_err()
    );
}
