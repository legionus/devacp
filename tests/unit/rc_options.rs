// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::loop_guard::LoopGuardMode;

#[test]
fn sets_unsets_and_resets_all_option_groups() {
    let mut cfg = AppConfig::default();

    set_option(&mut cfg, "default_agent", "opencode", None).unwrap();
    set_option(&mut cfg, "message_format", "raw", None).unwrap();
    set_option(&mut cfg, "plan_banner_mode", "expanded", None).unwrap();
    set_option(&mut cfg, "edit_preview_lines", "0", None).unwrap();
    set_option(&mut cfg, "search_preview_lines", "12", None).unwrap();
    set_option(&mut cfg, "clipboard_command", "wl-copy", None).unwrap();
    set_option(&mut cfg, "chord_timeout_ms", "750", None).unwrap();
    set_option(&mut cfg, "show_thoughts", "false", None).unwrap();
    set_option(&mut cfg, "mcp_enabled", "false", None).unwrap();
    set_option(&mut cfg, "mcp_transport", "http", None).unwrap();
    set_option(&mut cfg, "mcp_access", "edit", None).unwrap();
    set_option(&mut cfg, "mcp_bind", "127.0.0.1:9999", None).unwrap();
    set_option(&mut cfg, "mcp_isolate", "podman", None).unwrap();
    set_option(&mut cfg, "mcp_isolate_image", "ubuntu:latest", None).unwrap();
    set_option(&mut cfg, "mcp_max_search_matches", "99", None).unwrap();
    set_option(&mut cfg, "mcp_max_tree_entries", "300", None).unwrap();
    set_option(&mut cfg, "loop_guard_mode", "cancel", None).unwrap();
    set_option(&mut cfg, "loop_guard_window_size", "20", None).unwrap();
    set_option(&mut cfg, "loop_guard_mcp_warn_after", "2", None).unwrap();
    set_option(&mut cfg, "loop_guard_mcp_error_after", "4", None).unwrap();
    set_option(&mut cfg, "loop_guard_tui_trigger_after", "6", None).unwrap();
    set_option(&mut cfg, "sessions_enabled", "false", None).unwrap();
    set_option(
        &mut cfg,
        "sessions_delete_agent_session_on_exit",
        "no",
        None,
    )
    .unwrap();
    set_option(&mut cfg, "sessions_max_replay_bytes", "4096", None).unwrap();
    set_option(&mut cfg, "memory_enabled", "off", None).unwrap();
    set_option(&mut cfg, "memory_allow_agent_write", "0", None).unwrap();
    set_option(&mut cfg, "memory_max_memories_per_repo", "100", None).unwrap();
    set_option(&mut cfg, "memory_max_memory_bytes", "2048", None).unwrap();

    assert_eq!(cfg.default_agent.as_deref(), Some("opencode"));
    assert_eq!(cfg.message_format, MessageFormat::Raw);
    assert_eq!(cfg.plan_banner_mode, PlanBannerMode::Expanded);
    assert_eq!(cfg.edit_preview_lines, 0);
    assert_eq!(cfg.search_preview_lines, 12);
    assert_eq!(cfg.clipboard_command.as_ref().unwrap().program, "wl-copy");
    assert_eq!(cfg.keymap.chord_timeout_ms, 750);
    assert!(!cfg.show_thoughts);
    assert!(!cfg.mcp.enabled);
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.access, McpAccessMode::Edit);
    assert_eq!(cfg.mcp.bind, "127.0.0.1:9999");
    assert_eq!(cfg.mcp.isolate, McpIsolateMode::Podman);
    assert_eq!(cfg.mcp.isolate_image.as_deref(), Some("ubuntu:latest"));
    assert_eq!(cfg.mcp.max_search_matches, 99);
    assert_eq!(cfg.mcp.max_tree_entries, 300);
    assert_eq!(cfg.loop_guard.mode, LoopGuardMode::Cancel);
    assert_eq!(cfg.loop_guard.window_size, 20);
    assert_eq!(cfg.loop_guard.mcp_warn_after, 2);
    assert_eq!(cfg.loop_guard.mcp_error_after, 4);
    assert_eq!(cfg.loop_guard.tui_trigger_after, 6);
    assert!(!cfg.sessions.enabled);
    assert!(!cfg.sessions.delete_agent_session_on_exit);
    assert_eq!(cfg.sessions.max_replay_bytes, 4096);
    assert!(!cfg.memory.enabled);
    assert!(!cfg.memory.allow_agent_write);
    assert_eq!(cfg.memory.max_memories_per_repo, 100);
    assert_eq!(cfg.memory.max_memory_bytes, 2048);

    set_bool_shorthand(&mut cfg, "show_thoughts").unwrap();
    assert!(cfg.show_thoughts);
    unset_option(&mut cfg, "show_thoughts").unwrap();
    assert!(!cfg.show_thoughts);
    unset_option(&mut cfg, "clipboard_command").unwrap();
    assert!(cfg.clipboard_command.is_none());

    unset_option(&mut cfg, "default_agent").unwrap();
    assert!(cfg.default_agent.is_none());
    set_option(&mut cfg, "default_agent", "custom", None).unwrap();
    reset_option(&mut cfg, "default_agent").unwrap();
    reset_option(&mut cfg, "plan_banner_mode").unwrap();
    reset_option(&mut cfg, "show_thoughts").unwrap();
    assert!(cfg.default_agent.is_none());
    assert_eq!(cfg.plan_banner_mode, PlanBannerMode::Compact);
    assert!(cfg.show_thoughts);

    set_option(&mut cfg, "plan_banner_mode", "off", None).unwrap();
    assert_eq!(cfg.plan_banner_mode, PlanBannerMode::Hidden);
    assert!(set_option(&mut cfg, "plan_banner_mode", "bogus", None).is_err());

    assert!(set_option(&mut cfg, "unknown_opt", "1", None).is_err());
    assert!(set_bool_shorthand(&mut cfg, "default_agent").is_err());
}

#[test]
fn covers_all_unset_reset_toggle_and_parse_errors() {
    let mut cfg = AppConfig::default();

    for opt in [
        "show_thoughts",
        "mcp_enabled",
        "sessions_enabled",
        "sessions_delete_agent_session_on_exit",
        "memory_enabled",
        "memory_allow_agent_write",
    ] {
        set_bool_shorthand(&mut cfg, opt).unwrap();
        unset_option(&mut cfg, opt).unwrap();
        let toggled = toggle_option(&mut cfg, opt).unwrap();
        assert!(toggled);
        reset_option(&mut cfg, opt).unwrap();
    }
    assert!(unset_option(&mut cfg, "default_sandbox").is_ok());
    assert!(unset_option(&mut cfg, "interactive_shell").is_ok());
    assert!(unset_option(&mut cfg, "mcp_advertise_url").is_ok());
    assert!(unset_option(&mut cfg, "mcp_isolate_image").is_ok());
    assert_eq!(cfg.mcp.isolate_image, None);
    assert!(unset_option(&mut cfg, "sessions_db_path").is_ok());
    assert!(unset_option(&mut cfg, "container_extra_packages").is_ok());
    assert!(unset_option(&mut cfg, "containerfiles_dir").is_ok());
    assert!(unset_option(&mut cfg, "message_format").is_err());
    assert!(toggle_option(&mut cfg, "default_agent").is_err());

    for opt in [
        "default_sandbox",
        "interactive_shell",
        "message_format",
        "edit_preview_lines",
        "search_preview_lines",
        "clipboard_command",
        "chord_timeout_ms",
        "chat_format",
        "index_format",
        "mcp_transport",
        "mcp_access",
        "mcp_bind",
        "mcp_advertise_url",
        "mcp_isolate",
        "mcp_isolate_image",
        "mcp_max_search_matches",
        "mcp_max_tree_entries",
        "loop_guard_mode",
        "loop_guard_window_size",
        "loop_guard_mcp_warn_after",
        "loop_guard_mcp_error_after",
        "loop_guard_tui_trigger_after",
        "sessions_db_path",
        "sessions_max_replay_bytes",
        "memory_max_memories_per_repo",
        "memory_max_memory_bytes",
        "container_base_image",
        "container_image_prefix",
        "container_install_cmd",
        "container_packages",
        "container_packages_npm",
        "container_packages_pip",
        "container_packages_scr",
        "container_extra_packages",
        "container_pip_venv",
        "container_run_npm",
        "container_run_pip",
        "container_run_scr",
        "containerfiles_dir",
        "skills_dir",
    ] {
        reset_option(&mut cfg, opt).unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    set_option(&mut cfg, "skills_dir", "my-skills", Some(tmp.path())).unwrap();
    assert_eq!(cfg.skills_dir, Some(tmp.path().join("my-skills")));
    unset_option(&mut cfg, "skills_dir").unwrap();
    assert_eq!(cfg.skills_dir, None);
    set_option(&mut cfg, "skills_dir", "my-skills", Some(tmp.path())).unwrap();
    reset_option(&mut cfg, "skills_dir").unwrap();
    assert_eq!(cfg.skills_dir, None);
    reset_option(&mut cfg, "mcp_isolate").unwrap();
    assert_eq!(cfg.mcp.isolate, McpIsolateMode::Auto);
    assert!(reset_option(&mut cfg, "no_such_option").is_err());
    assert!(set_option(&mut cfg, "show_thoughts", "maybe", None).is_err());
    assert!(set_option(&mut cfg, "edit_preview_lines", "abc", None).is_err());
    assert!(set_option(&mut cfg, "mcp_transport", "grpc", None).is_err());
    assert!(set_option(&mut cfg, "mcp_isolate", "landlock", None).is_err());
    assert!(set_option(&mut cfg, "mcp_isolate_image", "--bad", None).is_err());
    assert!(set_option(&mut cfg, "mcp_access", "admin", None).is_err());
    assert!(set_option(&mut cfg, "loop_guard_mode", "bogus", None).is_err());
    assert!(set_option(&mut cfg, "message_format", "xml", None).is_err());
}

#[test]
fn notify_mode_and_window_title_options() {
    let mut cfg = AppConfig::default();
    assert_eq!(cfg.notify_mode, NotifyMode::Off);
    assert!(cfg.window_title);

    for (raw, expected) in [
        ("bel", NotifyMode::Bel),
        ("bell", NotifyMode::Bel),
        ("osc9", NotifyMode::Osc9),
        ("osc777", NotifyMode::Osc777),
        ("off", NotifyMode::Off),
        ("none", NotifyMode::Off),
    ] {
        set_option(&mut cfg, "notify_mode", raw, None).unwrap();
        assert_eq!(cfg.notify_mode, expected, "raw={raw}");
    }
    assert!(set_option(&mut cfg, "notify_mode", "desktop", None).is_err());
    set_option(&mut cfg, "notify_mode", "osc9", None).unwrap();
    reset_option(&mut cfg, "notify_mode").unwrap();
    assert_eq!(cfg.notify_mode, NotifyMode::Off);

    unset_option(&mut cfg, "window_title").unwrap();
    assert!(!cfg.window_title);
    assert!(toggle_option(&mut cfg, "window_title").unwrap());
    set_option(&mut cfg, "window_title", "false", None).unwrap();
    assert!(!cfg.window_title);
    set_bool_shorthand(&mut cfg, "window_title").unwrap();
    assert!(cfg.window_title);
    set_option(&mut cfg, "window_title", "off", None).unwrap();
    reset_option(&mut cfg, "window_title").unwrap();
    assert!(cfg.window_title);
}

#[test]
fn collapse_tools_option_defaults_and_mutations() {
    let mut cfg = AppConfig::default();
    assert!(!cfg.collapse_tools);

    set_bool_shorthand(&mut cfg, "collapse_tools").unwrap();
    assert!(cfg.collapse_tools);
    assert!(!toggle_option(&mut cfg, "collapse_tools").unwrap());
    assert!(toggle_option(&mut cfg, "collapse_tools").unwrap());
    unset_option(&mut cfg, "collapse_tools").unwrap();
    assert!(!cfg.collapse_tools);
    set_option(&mut cfg, "collapse_tools", "true", None).unwrap();
    assert!(cfg.collapse_tools);
    reset_option(&mut cfg, "collapse_tools").unwrap();
    assert!(!cfg.collapse_tools);
}

#[test]
fn mouse_option_defaults_and_mutations() {
    let mut cfg = AppConfig::default();
    assert!(cfg.mouse);

    unset_option(&mut cfg, "mouse").unwrap();
    assert!(!cfg.mouse);
    assert!(toggle_option(&mut cfg, "mouse").unwrap());
    set_option(&mut cfg, "mouse", "false", None).unwrap();
    assert!(!cfg.mouse);
    set_bool_shorthand(&mut cfg, "mouse").unwrap();
    assert!(cfg.mouse);
    set_option(&mut cfg, "mouse", "off", None).unwrap();
    reset_option(&mut cfg, "mouse").unwrap();
    assert!(cfg.mouse);
}
