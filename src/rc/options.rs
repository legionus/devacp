// SPDX-License-Identifier: GPL-2.0-or-later

//! Typed registry for `set`, `unset`, and `reset` configuration options.

use crate::config::{
    AppConfig, ClipboardCommand, McpAccessMode, McpTransportMode, MessageFormat, NotifyMode,
    PlanBannerMode, parse_command_words,
};
use crate::loop_guard::LoopGuardMode;
use crate::status_bar::{
    DEFAULT_CHAT_STATUS_BAR_FORMAT, DEFAULT_INDEX_STATUS_BAR_FORMAT, FormatTemplate,
};
use crate::validate::{resolve_relative_path, validate_no_control_chars};
use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) fn parse_bool(name: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        other => Err(anyhow!(
            "Invalid boolean value '{other}' for option '{name}': expected true/false/yes/no/on/off/1/0"
        )),
    }
}

fn parse_usize(name: &str, raw: &str) -> Result<usize> {
    raw.trim()
        .parse::<usize>()
        .map_err(|_| anyhow!("Invalid integer value '{raw}' for option '{name}'"))
}

pub(crate) fn parse_u64(name: &str, raw: &str) -> Result<u64> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| anyhow!("Invalid integer value '{raw}' for option '{name}'"))
}

pub(crate) fn parse_opt_string(name: &str, raw: &str) -> Result<Option<String>> {
    validate_no_control_chars(raw, name)?;
    if raw.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(raw.to_string()))
    }
}

pub(crate) fn parse_opt_path(
    name: &str,
    raw: &str,
    base_dir: Option<&Path>,
) -> Result<Option<PathBuf>> {
    validate_no_control_chars(raw, name)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(resolve_relative_path(Path::new(trimmed), base_dir)))
    }
}

pub(crate) fn parse_mcp_access(raw: &str) -> Result<McpAccessMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "readonly" | "ro" => Ok(McpAccessMode::ReadOnly),
        "edit" => Ok(McpAccessMode::Edit),
        other => Err(anyhow!(
            "Invalid value '{other}' for option 'mcp_access': expected 'readonly' or 'edit'"
        )),
    }
}

/// Set a configuration option by name from a string value.
pub(crate) fn set_option(
    cfg: &mut AppConfig,
    name: &str,
    value: &str,
    base_dir: Option<&Path>,
) -> Result<()> {
    match name.trim() {
        // General / TUI
        "default_agent" => {
            cfg.default_agent = parse_opt_string("default_agent", value)?;
        }
        "default_sandbox" => {
            cfg.default_sandbox = parse_opt_string("default_sandbox", value)?;
        }
        "skills_dir" => {
            cfg.skills_dir = parse_opt_path("skills_dir", value, base_dir)?;
        }
        "interactive_shell" => {
            let parsed = parse_opt_string("interactive_shell", value)?;
            if let Some(shell) = parsed.as_deref() {
                parse_command_words(shell, "interactive_shell")?;
            }
            cfg.interactive_shell = parsed;
        }
        "message_format" => {
            cfg.message_format = MessageFormat::parse(value)?;
        }
        "plan_banner_mode" => {
            cfg.plan_banner_mode = PlanBannerMode::parse(value)?;
        }
        "edit_preview_lines" => {
            cfg.edit_preview_lines = parse_usize("edit_preview_lines", value)?;
        }
        "search_preview_lines" => {
            cfg.search_preview_lines = parse_usize("search_preview_lines", value)?;
        }
        "clipboard_command" => {
            validate_no_control_chars(value, "clipboard_command")?;
            if value.trim().is_empty() {
                cfg.clipboard_command = None;
            } else {
                cfg.clipboard_command = Some(ClipboardCommand::parse_str(value)?);
            }
        }
        "chord_timeout_ms" => {
            cfg.keymap.chord_timeout_ms = parse_u64("chord_timeout_ms", value)?;
        }
        "show_thoughts" => {
            cfg.show_thoughts = parse_bool("show_thoughts", value)?;
        }
        "collapse_tools" => {
            cfg.collapse_tools = parse_bool("collapse_tools", value)?;
        }
        "notify_mode" => {
            cfg.notify_mode = NotifyMode::parse(value)?;
        }
        "window_title" => {
            cfg.window_title = parse_bool("window_title", value)?;
        }
        "mouse" => {
            cfg.mouse = parse_bool("mouse", value)?;
        }

        // Status bar
        "chat_format" => {
            validate_no_control_chars(value, "chat_format")?;
            cfg.status_bar.chat_format = FormatTemplate::parse(value)?;
        }
        "index_format" => {
            validate_no_control_chars(value, "index_format")?;
            cfg.status_bar.index_format = FormatTemplate::parse(value)?;
        }

        // MCP
        "mcp_enabled" => {
            cfg.mcp.enabled = parse_bool("mcp_enabled", value)?;
        }
        "mcp_transport" => {
            cfg.mcp.transport = match value.trim().to_ascii_lowercase().as_str() {
                "auto" => McpTransportMode::Auto,
                "http" => McpTransportMode::Http,
                "stdio" => McpTransportMode::Stdio,
                other => {
                    return Err(anyhow!(
                        "Invalid value '{other}' for option 'mcp_transport': expected 'auto', 'http', or 'stdio'"
                    ));
                }
            };
        }
        "mcp_access" => {
            cfg.mcp.access = parse_mcp_access(value)?;
        }
        "mcp_bind" => {
            validate_no_control_chars(value, "mcp_bind")?;
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(anyhow!("Option 'mcp_bind' cannot be empty"));
            }
            cfg.mcp.bind = trimmed.to_string();
        }
        "mcp_advertise_url" => {
            cfg.mcp.advertise_url = parse_opt_string("mcp_advertise_url", value)?;
        }
        "mcp_isolate_image" => {
            let parsed = parse_opt_string("mcp_isolate_image", value)?;
            if let Some(img) = parsed.as_deref() {
                crate::validate::validate_safe_token(img, "mcp_isolate_image")?;
            }
            cfg.mcp.isolate_image = parsed;
        }
        "mcp_max_search_matches" => {
            cfg.mcp.max_search_matches = parse_usize("mcp_max_search_matches", value)?;
        }
        "mcp_max_tree_entries" => {
            cfg.mcp.max_tree_entries = parse_usize("mcp_max_tree_entries", value)?;
        }

        // Loop guard
        "loop_guard_mode" => {
            cfg.loop_guard.mode = match value.trim().to_ascii_lowercase().as_str() {
                "off" => LoopGuardMode::Off,
                "warn" => LoopGuardMode::Warn,
                "cancel" => LoopGuardMode::Cancel,
                other => {
                    return Err(anyhow!(
                        "Invalid value '{other}' for option 'loop_guard_mode': expected 'off', 'warn', or 'cancel'"
                    ));
                }
            };
        }
        "loop_guard_window_size" => {
            cfg.loop_guard.window_size = parse_usize("loop_guard_window_size", value)?;
        }
        "loop_guard_mcp_warn_after" => {
            cfg.loop_guard.mcp_warn_after = parse_usize("loop_guard_mcp_warn_after", value)?;
        }
        "loop_guard_mcp_error_after" => {
            cfg.loop_guard.mcp_error_after = parse_usize("loop_guard_mcp_error_after", value)?;
        }
        "loop_guard_tui_trigger_after" => {
            cfg.loop_guard.tui_trigger_after = parse_usize("loop_guard_tui_trigger_after", value)?;
        }

        // Sessions
        "sessions_enabled" => {
            cfg.sessions.enabled = parse_bool("sessions_enabled", value)?;
        }
        "sessions_db_path" => {
            cfg.sessions.db_path = parse_opt_path("sessions_db_path", value, base_dir)?;
        }
        "sessions_delete_agent_session_on_exit" => {
            cfg.sessions.delete_agent_session_on_exit =
                parse_bool("sessions_delete_agent_session_on_exit", value)?;
        }
        "sessions_max_replay_bytes" => {
            cfg.sessions.max_replay_bytes = parse_usize("sessions_max_replay_bytes", value)?;
        }

        // Memory
        "memory_enabled" => {
            cfg.memory.enabled = parse_bool("memory_enabled", value)?;
        }
        "memory_allow_agent_write" => {
            cfg.memory.allow_agent_write = parse_bool("memory_allow_agent_write", value)?;
        }
        "memory_max_memories_per_repo" => {
            cfg.memory.max_memories_per_repo = parse_usize("memory_max_memories_per_repo", value)?;
        }
        "memory_max_memory_bytes" => {
            cfg.memory.max_memory_bytes = parse_usize("memory_max_memory_bytes", value)?;
        }

        // Containerized agent image builds
        "container_base_image" => {
            validate_no_control_chars(value, "container_base_image")?;
            cfg.container_build.base_image = value.trim().to_string();
        }
        "container_image_prefix" => {
            validate_no_control_chars(value, "container_image_prefix")?;
            cfg.container_build.image_prefix = value.trim().to_string();
        }
        "container_install_cmd" => {
            validate_no_control_chars(value, "container_install_cmd")?;
            cfg.container_build.install_cmd = value.trim().to_string();
        }
        "container_packages" => {
            validate_no_control_chars(value, "container_packages")?;
            cfg.container_build.packages = value.trim().to_string();
        }
        "container_packages_npm" => {
            validate_no_control_chars(value, "container_packages_npm")?;
            cfg.container_build.packages_npm = value.trim().to_string();
        }
        "container_packages_pip" => {
            validate_no_control_chars(value, "container_packages_pip")?;
            cfg.container_build.packages_pip = value.trim().to_string();
        }
        "container_packages_scr" => {
            validate_no_control_chars(value, "container_packages_scr")?;
            cfg.container_build.packages_scr = value.trim().to_string();
        }
        "container_extra_packages" => {
            validate_no_control_chars(value, "container_extra_packages")?;
            cfg.container_build.extra_packages = value.trim().to_string();
        }
        "container_pip_venv" => {
            validate_no_control_chars(value, "container_pip_venv")?;
            cfg.container_build.pip_venv = value.trim().to_string();
        }
        "container_run_npm" => {
            validate_no_control_chars(value, "container_run_npm")?;
            cfg.container_build.run_npm = value.trim().to_string();
        }
        "container_run_pip" => {
            validate_no_control_chars(value, "container_run_pip")?;
            cfg.container_build.run_pip = value.trim().to_string();
        }
        "container_run_scr" => {
            validate_no_control_chars(value, "container_run_scr")?;
            cfg.container_build.run_scr = value.trim().to_string();
        }
        "containerfiles_dir" => {
            cfg.container_build.containerfiles_dir =
                parse_opt_path("containerfiles_dir", value, base_dir)?;
        }

        other => return Err(anyhow!("Unknown option '{other}'")),
    }
    Ok(())
}

/// Enable a boolean option (`set <bool_option>`).
pub(crate) fn set_bool_shorthand(cfg: &mut AppConfig, name: &str) -> Result<()> {
    match name.trim() {
        "show_thoughts" => cfg.show_thoughts = true,
        "collapse_tools" => cfg.collapse_tools = true,
        "window_title" => cfg.window_title = true,
        "mouse" => cfg.mouse = true,
        "mcp_enabled" => cfg.mcp.enabled = true,
        "sessions_enabled" => cfg.sessions.enabled = true,
        "sessions_delete_agent_session_on_exit" => {
            cfg.sessions.delete_agent_session_on_exit = true;
        }
        "memory_enabled" => cfg.memory.enabled = true,
        "memory_allow_agent_write" => cfg.memory.allow_agent_write = true,
        other => {
            return Err(anyhow!(
                "Option '{other}' is not a boolean flag; use 'set {other} = <value>'"
            ));
        }
    }
    Ok(())
}

/// Disable a boolean option or clear an optional string/path option (`unset <option>`).
pub(crate) fn unset_option(cfg: &mut AppConfig, name: &str) -> Result<()> {
    match name.trim() {
        "show_thoughts" => cfg.show_thoughts = false,
        "collapse_tools" => cfg.collapse_tools = false,
        "window_title" => cfg.window_title = false,
        "mouse" => cfg.mouse = false,
        "mcp_enabled" => cfg.mcp.enabled = false,
        "sessions_enabled" => cfg.sessions.enabled = false,
        "sessions_delete_agent_session_on_exit" => {
            cfg.sessions.delete_agent_session_on_exit = false;
        }
        "memory_enabled" => cfg.memory.enabled = false,
        "memory_allow_agent_write" => cfg.memory.allow_agent_write = false,
        "default_agent" => cfg.default_agent = None,
        "default_sandbox" => cfg.default_sandbox = None,
        "skills_dir" => cfg.skills_dir = None,
        "interactive_shell" => cfg.interactive_shell = None,
        "clipboard_command" => cfg.clipboard_command = None,
        "mcp_advertise_url" => cfg.mcp.advertise_url = None,
        "mcp_isolate_image" => cfg.mcp.isolate_image = None,
        "sessions_db_path" => cfg.sessions.db_path = None,
        "container_extra_packages" => cfg.container_build.extra_packages.clear(),
        "containerfiles_dir" => cfg.container_build.containerfiles_dir = None,
        other => {
            return Err(anyhow!(
                "Option '{other}' cannot be unset; use 'reset {other}' or 'set {other} = <value>'"
            ));
        }
    }
    Ok(())
}

/// Reset an option to its built-in default (`reset <option>`).
pub(crate) fn reset_option(cfg: &mut AppConfig, name: &str) -> Result<()> {
    static DEFAULT_APP_CONFIG: LazyLock<AppConfig> = LazyLock::new(AppConfig::default);
    let def = &*DEFAULT_APP_CONFIG;
    match name.trim() {
        "default_agent" => cfg.default_agent = def.default_agent.clone(),
        "default_sandbox" => cfg.default_sandbox = def.default_sandbox.clone(),
        "skills_dir" => cfg.skills_dir = def.skills_dir.clone(),
        "interactive_shell" => cfg.interactive_shell = def.interactive_shell.clone(),
        "message_format" => cfg.message_format = def.message_format,
        "plan_banner_mode" => cfg.plan_banner_mode = def.plan_banner_mode,
        "edit_preview_lines" => cfg.edit_preview_lines = def.edit_preview_lines,
        "search_preview_lines" => cfg.search_preview_lines = def.search_preview_lines,
        "clipboard_command" => cfg.clipboard_command = def.clipboard_command.clone(),
        "chord_timeout_ms" => cfg.keymap.chord_timeout_ms = def.keymap.chord_timeout_ms,
        "show_thoughts" => cfg.show_thoughts = def.show_thoughts,
        "collapse_tools" => cfg.collapse_tools = def.collapse_tools,
        "notify_mode" => cfg.notify_mode = def.notify_mode,
        "window_title" => cfg.window_title = def.window_title,
        "mouse" => cfg.mouse = def.mouse,
        "chat_format" => {
            cfg.status_bar.chat_format = FormatTemplate::parse(DEFAULT_CHAT_STATUS_BAR_FORMAT)?;
        }
        "index_format" => {
            cfg.status_bar.index_format = FormatTemplate::parse(DEFAULT_INDEX_STATUS_BAR_FORMAT)?;
        }
        "mcp_enabled" => cfg.mcp.enabled = def.mcp.enabled,
        "mcp_transport" => cfg.mcp.transport = def.mcp.transport,
        "mcp_access" => cfg.mcp.access = def.mcp.access,
        "mcp_bind" => cfg.mcp.bind = def.mcp.bind.clone(),
        "mcp_advertise_url" => cfg.mcp.advertise_url = def.mcp.advertise_url.clone(),
        "mcp_isolate_image" => cfg.mcp.isolate_image = def.mcp.isolate_image.clone(),
        "mcp_max_search_matches" => cfg.mcp.max_search_matches = def.mcp.max_search_matches,
        "mcp_max_tree_entries" => cfg.mcp.max_tree_entries = def.mcp.max_tree_entries,
        "loop_guard_mode" => cfg.loop_guard.mode = def.loop_guard.mode,
        "loop_guard_window_size" => cfg.loop_guard.window_size = def.loop_guard.window_size,
        "loop_guard_mcp_warn_after" => {
            cfg.loop_guard.mcp_warn_after = def.loop_guard.mcp_warn_after;
        }
        "loop_guard_mcp_error_after" => {
            cfg.loop_guard.mcp_error_after = def.loop_guard.mcp_error_after;
        }
        "loop_guard_tui_trigger_after" => {
            cfg.loop_guard.tui_trigger_after = def.loop_guard.tui_trigger_after;
        }
        "sessions_enabled" => cfg.sessions.enabled = def.sessions.enabled,
        "sessions_db_path" => cfg.sessions.db_path = def.sessions.db_path.clone(),
        "sessions_delete_agent_session_on_exit" => {
            cfg.sessions.delete_agent_session_on_exit = def.sessions.delete_agent_session_on_exit;
        }
        "sessions_max_replay_bytes" => {
            cfg.sessions.max_replay_bytes = def.sessions.max_replay_bytes;
        }
        "memory_enabled" => cfg.memory.enabled = def.memory.enabled,
        "memory_allow_agent_write" => cfg.memory.allow_agent_write = def.memory.allow_agent_write,
        "memory_max_memories_per_repo" => {
            cfg.memory.max_memories_per_repo = def.memory.max_memories_per_repo;
        }
        "memory_max_memory_bytes" => cfg.memory.max_memory_bytes = def.memory.max_memory_bytes,
        "container_base_image" => {
            cfg.container_build.base_image = def.container_build.base_image.clone();
        }
        "container_image_prefix" => {
            cfg.container_build.image_prefix = def.container_build.image_prefix.clone();
        }
        "container_install_cmd" => {
            cfg.container_build.install_cmd = def.container_build.install_cmd.clone();
        }
        "container_packages" => cfg.container_build.packages = def.container_build.packages.clone(),
        "container_packages_npm" => {
            cfg.container_build.packages_npm = def.container_build.packages_npm.clone();
        }
        "container_packages_pip" => {
            cfg.container_build.packages_pip = def.container_build.packages_pip.clone();
        }
        "container_packages_scr" => {
            cfg.container_build.packages_scr = def.container_build.packages_scr.clone();
        }
        "container_extra_packages" => {
            cfg.container_build.extra_packages = def.container_build.extra_packages.clone();
        }
        "container_pip_venv" => cfg.container_build.pip_venv = def.container_build.pip_venv.clone(),
        "container_run_npm" => cfg.container_build.run_npm = def.container_build.run_npm.clone(),
        "container_run_pip" => cfg.container_build.run_pip = def.container_build.run_pip.clone(),
        "container_run_scr" => cfg.container_build.run_scr = def.container_build.run_scr.clone(),
        "containerfiles_dir" => {
            cfg.container_build.containerfiles_dir = def.container_build.containerfiles_dir.clone();
        }
        other => return Err(anyhow!("Unknown option '{other}'")),
    }
    Ok(())
}

/// Toggle a boolean configuration option and return its new value.
pub(crate) fn toggle_option(cfg: &mut AppConfig, name: &str) -> Result<bool> {
    let slot = match name.trim() {
        "show_thoughts" => &mut cfg.show_thoughts,
        "collapse_tools" => &mut cfg.collapse_tools,
        "window_title" => &mut cfg.window_title,
        "mouse" => &mut cfg.mouse,
        "mcp_enabled" => &mut cfg.mcp.enabled,
        "sessions_enabled" => &mut cfg.sessions.enabled,
        "sessions_delete_agent_session_on_exit" => &mut cfg.sessions.delete_agent_session_on_exit,
        "memory_enabled" => &mut cfg.memory.enabled,
        "memory_allow_agent_write" => &mut cfg.memory.allow_agent_write,
        other => {
            return Err(anyhow!(
                "Option '{other}' is not a boolean flag and cannot be toggled"
            ));
        }
    };
    *slot = !*slot;
    Ok(*slot)
}

#[cfg(test)]
#[path = "../../tests/unit/rc_options.rs"]
mod tests;
