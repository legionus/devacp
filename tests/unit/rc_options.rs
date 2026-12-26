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
