// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use ratatui::style::Color;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThemeColor(pub Color);

impl Default for ThemeColor {
    fn default() -> Self {
        Self(Color::Reset)
    }
}

impl ThemeColor {
    pub(crate) const fn color(self) -> Color {
        self.0
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        if raw.chars().any(|c| c.is_control()) {
            return Err(anyhow!(
                "Invalid theme color: control characters are not allowed"
            ));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Theme color cannot be empty"));
        }

        if let Some(hex) = trimmed.strip_prefix('#') {
            return parse_hex_color(raw, hex).map(Self);
        }

        let normalized = trimmed.to_ascii_lowercase().replace(['-', ' '], "_");
        let named = match normalized.as_str() {
            "reset" | "default" | "none" => Some(Color::Reset),
            "black" => Some(Color::Black),
            "red" => Some(Color::Red),
            "green" => Some(Color::Green),
            "yellow" => Some(Color::Yellow),
            "blue" => Some(Color::Blue),
            "magenta" | "purple" => Some(Color::Magenta),
            "cyan" => Some(Color::Cyan),
            "gray" | "grey" => Some(Color::Gray),
            "dark_gray" | "darkgray" | "dark_grey" | "darkgrey" | "bright_black" => {
                Some(Color::DarkGray)
            }
            "light_red" | "lightred" | "bright_red" => Some(Color::LightRed),
            "light_green" | "lightgreen" | "bright_green" => Some(Color::LightGreen),
            "light_yellow" | "lightyellow" | "bright_yellow" => Some(Color::LightYellow),
            "light_blue" | "lightblue" | "bright_blue" => Some(Color::LightBlue),
            "light_magenta" | "lightmagenta" | "bright_magenta" | "light_purple" => {
                Some(Color::LightMagenta)
            }
            "light_cyan" | "lightcyan" | "bright_cyan" => Some(Color::LightCyan),
            "white" | "bright_white" => Some(Color::White),
            _ => None,
        };
        if let Some(c) = named {
            return Ok(Self(c));
        }

        if let Some(idx_str) = normalized.strip_prefix("color").or_else(|| {
            normalized
                .strip_prefix("indexed(")
                .and_then(|s| s.strip_suffix(')'))
        }) {
            if let Ok(idx) = idx_str.trim().parse::<u8>() {
                return Ok(Self(Color::Indexed(idx)));
            }
        } else if normalized.bytes().all(|b| b.is_ascii_digit())
            && let Ok(idx) = normalized.parse::<u8>()
        {
            return Ok(Self(Color::Indexed(idx)));
        }

        Err(anyhow!(
            "Invalid theme color '{raw}': expected a named color (e.g. 'cyan', 'dark_gray', 'reset'), #RRGGBB/#RGB hex, or 0..255 palette index"
        ))
    }
}

fn parse_hex_color(raw: &str, hex: &str) -> Result<Color> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow!(
            "Invalid theme color '{raw}': non-hexadecimal character in color"
        ));
    }
    let parse_hex_pair = |hi: u8, lo: u8| -> Result<u8> {
        let hi = (hi as char)
            .to_digit(16)
            .ok_or_else(|| anyhow!("Invalid theme color '{raw}': non-hexadecimal digit"))?;
        let lo = (lo as char)
            .to_digit(16)
            .ok_or_else(|| anyhow!("Invalid theme color '{raw}': non-hexadecimal digit"))?;
        Ok((hi * 16 + lo) as u8)
    };
    let parse_hex_nibble = |d: u8| -> Result<u8> {
        let v = (d as char)
            .to_digit(16)
            .ok_or_else(|| anyhow!("Invalid theme color '{raw}': non-hexadecimal digit"))?;
        Ok((v * 17) as u8)
    };
    match *hex.as_bytes() {
        [r0, r1, g0, g1, b0, b1] => Ok(Color::Rgb(
            parse_hex_pair(r0, r1)?,
            parse_hex_pair(g0, g1)?,
            parse_hex_pair(b0, b1)?,
        )),
        [r, g, b] => Ok(Color::Rgb(
            parse_hex_nibble(r)?,
            parse_hex_nibble(g)?,
            parse_hex_nibble(b)?,
        )),
        _ => Err(anyhow!(
            "Invalid theme color '{raw}': expected #RRGGBB or #RGB hex"
        )),
    }
}

impl fmt::Display for ThemeColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Color::Reset => f.write_str("reset"),
            Color::Black => f.write_str("black"),
            Color::Red => f.write_str("red"),
            Color::Green => f.write_str("green"),
            Color::Yellow => f.write_str("yellow"),
            Color::Blue => f.write_str("blue"),
            Color::Magenta => f.write_str("magenta"),
            Color::Cyan => f.write_str("cyan"),
            Color::Gray => f.write_str("gray"),
            Color::DarkGray => f.write_str("dark_gray"),
            Color::LightRed => f.write_str("light_red"),
            Color::LightGreen => f.write_str("light_green"),
            Color::LightYellow => f.write_str("light_yellow"),
            Color::LightBlue => f.write_str("light_blue"),
            Color::LightMagenta => f.write_str("light_magenta"),
            Color::LightCyan => f.write_str("light_cyan"),
            Color::White => f.write_str("white"),
            Color::Rgb(r, g, b) => write!(f, "#{r:02x}{g:02x}{b:02x}"),
            Color::Indexed(idx) => write!(f, "{idx}"),
        }
    }
}

impl Serialize for ThemeColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ThemeColorVisitor;

        impl Visitor<'_> for ThemeColorVisitor {
            type Value = ThemeColor;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter
                    .write_str("a color name, #RRGGBB/#RGB hex string, or 0..255 palette index")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                ThemeColor::parse(v).map_err(de::Error::custom)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                let idx = u8::try_from(v).map_err(|_| {
                    de::Error::custom(format!("Palette index {v} out of range (expected 0..=255)"))
                })?;
                Ok(ThemeColor(Color::Indexed(idx)))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let idx = u8::try_from(v).map_err(|_| {
                    de::Error::custom(format!("Palette index {v} out of range (expected 0..=255)"))
                })?;
                Ok(ThemeColor(Color::Indexed(idx)))
            }
        }

        deserializer.deserialize_any(ThemeColorVisitor)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Theme {
    // General UI chrome & selection
    pub ui_divider: ThemeColor,
    pub ui_text: ThemeColor,
    pub ui_muted: ThemeColor,
    pub ui_accent: ThemeColor,
    pub ui_panel_bg: ThemeColor,
    pub ui_selected_fg: ThemeColor,
    pub ui_selected_bg: ThemeColor,
    pub ui_selected_gutter: ThemeColor,
    pub ui_command_gutter: ThemeColor,
    pub ui_search_match_fg: ThemeColor,
    pub ui_search_match: ThemeColor,

    // Semantic UI statuses
    pub status_ok: ThemeColor,
    pub status_running: ThemeColor,
    pub status_pending: ThemeColor,
    pub status_warning: ThemeColor,
    pub status_error: ThemeColor,

    // Chat transcript & input zone
    pub chat_bg: ThemeColor,
    pub chat_input_bg: ThemeColor,
    pub chat_selected_bg: ThemeColor,
    pub chat_user_gutter: ThemeColor,
    pub chat_user_text: ThemeColor,
    pub chat_agent_gutter: ThemeColor,
    pub chat_agent_text: ThemeColor,
    pub chat_thinking_gutter: ThemeColor,
    pub chat_thinking_text: ThemeColor,
    pub chat_plan_gutter: ThemeColor,
    pub chat_plan_text: ThemeColor,
    pub chat_system_gutter: ThemeColor,
    pub chat_system_text: ThemeColor,

    // Tool call content (status gutter/label uses `status_*`)
    pub tool_title: ThemeColor,
    pub tool_input: ThemeColor,
    pub tool_output: ThemeColor,

    // Status bar chrome & sections
    pub status_bar_bg: ThemeColor,
    pub status_bar_separator: ThemeColor,
    pub status_bar_agent: ThemeColor,
    pub status_bar_model: ThemeColor,
    pub status_bar_mode: ThemeColor,
    pub status_bar_repo: ThemeColor,
    pub status_bar_mcp: ThemeColor,
    pub status_bar_ctx: ThemeColor,
    pub status_bar_help: ThemeColor,

    // Modals & floating popups
    pub modal_bg: ThemeColor,
    pub modal_selected_fg: ThemeColor,
    pub modal_permission: ThemeColor,
    pub modal_permission_allow: ThemeColor,
    pub modal_permission_reject: ThemeColor,
    pub modal_mode: ThemeColor,
    pub modal_model: ThemeColor,
    pub modal_help: ThemeColor,

    // Content highlighting: Markdown
    pub markdown_heading: ThemeColor,
    pub markdown_code: ThemeColor,
    pub markdown_fence: ThemeColor,
    pub markdown_link: ThemeColor,
    pub markdown_muted: ThemeColor,
    pub markdown_check: ThemeColor,

    // Content highlighting: Fenced code syntax
    pub syntax_plain: ThemeColor,
    pub syntax_comment: ThemeColor,
    pub syntax_keyword: ThemeColor,
    pub syntax_type: ThemeColor,
    pub syntax_function: ThemeColor,
    pub syntax_string: ThemeColor,
    pub syntax_number: ThemeColor,
    pub syntax_constant: ThemeColor,

    // Content highlighting: Diffs (fenced diffs & edit previews)
    pub diff_added: ThemeColor,
    pub diff_removed: ThemeColor,
    pub diff_hunk: ThemeColor,
    pub diff_header: ThemeColor,
    pub diff_context: ThemeColor,
}

impl Default for Theme {
    fn default() -> Self {
        Self::catppuccin_muted()
    }
}

impl Theme {
    /// Catppuccin Muted palette used as the built-in default theme.
    pub(crate) fn catppuccin_muted() -> Self {
        Self {
            ui_divider: rgb(0x45, 0x47, 0x5a),
            ui_text: rgb(0xcd, 0xd6, 0xf4),
            ui_muted: rgb(0x6c, 0x70, 0x86),
            ui_accent: rgb(0xa6, 0xe3, 0xa1),
            ui_panel_bg: rgb(0x31, 0x32, 0x44),
            ui_selected_fg: rgb(0x1e, 0x1e, 0x2e),
            ui_selected_bg: rgb(0x89, 0xb4, 0xfa),
            ui_selected_gutter: rgb(0xf9, 0xe2, 0xaf),
            ui_command_gutter: rgb(0xf5, 0xc2, 0xe7),
            ui_search_match_fg: rgb(0x1e, 0x1e, 0x2e),
            ui_search_match: rgb(0xf9, 0xe2, 0xaf),

            status_ok: rgb(0xa6, 0xe3, 0xa1),
            status_running: rgb(0xf9, 0xe2, 0xaf),
            status_pending: rgb(0x89, 0xb4, 0xfa),
            status_warning: rgb(0xfa, 0xb3, 0x87),
            status_error: rgb(0xf3, 0x8b, 0xa8),

            chat_bg: rgb(0x1e, 0x1e, 0x2e),
            chat_input_bg: rgb(0x28, 0x28, 0x3a),
            chat_selected_bg: rgb(0x45, 0x47, 0x5a),
            chat_user_gutter: rgb(0xa6, 0xe3, 0xa1),
            chat_user_text: rgb(0xcd, 0xd6, 0xf4),
            chat_agent_gutter: rgb(0x89, 0xb4, 0xfa),
            chat_agent_text: rgb(0xc1, 0xc6, 0xd6),
            chat_thinking_gutter: rgb(0x6c, 0x70, 0x86),
            chat_thinking_text: rgb(0x93, 0x99, 0xb2),
            chat_plan_gutter: rgb(0x89, 0xb4, 0xfa),
            chat_plan_text: rgb(0x89, 0xb4, 0xfa),
            chat_system_gutter: rgb(0x6c, 0x70, 0x86),
            chat_system_text: rgb(0xc1, 0xc6, 0xd6),

            tool_title: rgb(0xf9, 0xe2, 0xaf),
            tool_input: rgb(0x6c, 0x70, 0x86),
            tool_output: rgb(0x93, 0x99, 0xb2),

            status_bar_bg: rgb(0x18, 0x18, 0x25),
            status_bar_separator: rgb(0x45, 0x47, 0x5a),
            status_bar_agent: rgb(0xcd, 0xd6, 0xf4),
            status_bar_model: rgb(0xf9, 0xe2, 0xaf),
            status_bar_mode: rgb(0xa6, 0xe3, 0xa1),
            status_bar_repo: rgb(0x89, 0xb4, 0xfa),
            status_bar_mcp: rgb(0xf5, 0xc2, 0xe7),
            status_bar_ctx: rgb(0x93, 0x99, 0xb2),
            status_bar_help: rgb(0x89, 0xd4, 0xfa),

            modal_bg: rgb(0x31, 0x32, 0x44),
            modal_selected_fg: rgb(0x1e, 0x1e, 0x2e),
            modal_permission: rgb(0xf9, 0xe2, 0xaf),
            modal_permission_allow: rgb(0xa6, 0xe3, 0xa1),
            modal_permission_reject: rgb(0xf3, 0x8b, 0xa8),
            modal_mode: rgb(0xa6, 0xe3, 0xa1),
            modal_model: rgb(0x89, 0xb4, 0xfa),
            modal_help: rgb(0x89, 0xd4, 0xfa),

            markdown_heading: rgb(0x89, 0xb4, 0xfa),
            markdown_code: rgb(0xf9, 0xe2, 0xaf),
            markdown_fence: rgb(0x6c, 0x70, 0x86),
            markdown_link: rgb(0x89, 0xb4, 0xfa),
            markdown_muted: rgb(0x6c, 0x70, 0x86),
            markdown_check: rgb(0xa6, 0xe3, 0xa1),

            syntax_plain: rgb(0xc1, 0xc6, 0xd6),
            syntax_comment: rgb(0x6c, 0x70, 0x86),
            syntax_keyword: rgb(0xf5, 0xc2, 0xe7),
            syntax_type: rgb(0x94, 0xe2, 0xd5),
            syntax_function: rgb(0x89, 0xb4, 0xfa),
            syntax_string: rgb(0xa6, 0xe3, 0xa1),
            syntax_number: rgb(0xf9, 0xe2, 0xaf),
            syntax_constant: rgb(0xf9, 0xe2, 0xaf),

            diff_added: rgb(0xa6, 0xe3, 0xa1),
            diff_removed: rgb(0xf3, 0x8b, 0xa8),
            diff_hunk: rgb(0x89, 0xb4, 0xfa),
            diff_header: rgb(0xf9, 0xe2, 0xaf),
            diff_context: rgb(0x93, 0x99, 0xb2),
        }
    }

    /// Set a theme color field by its snake_case configuration key.
    pub(crate) fn set_color(&mut self, key: &str, value: ThemeColor) -> Result<()> {
        let slot = match key.trim() {
            "ui_divider" => &mut self.ui_divider,
            "ui_text" => &mut self.ui_text,
            "ui_muted" => &mut self.ui_muted,
            "ui_accent" => &mut self.ui_accent,
            "ui_panel_bg" => &mut self.ui_panel_bg,
            "ui_selected_fg" => &mut self.ui_selected_fg,
            "ui_selected_bg" => &mut self.ui_selected_bg,
            "ui_selected_gutter" => &mut self.ui_selected_gutter,
            "ui_command_gutter" => &mut self.ui_command_gutter,
            "ui_search_match_fg" => &mut self.ui_search_match_fg,
            "ui_search_match" => &mut self.ui_search_match,
            "status_ok" => &mut self.status_ok,
            "status_running" => &mut self.status_running,
            "status_pending" => &mut self.status_pending,
            "status_warning" => &mut self.status_warning,
            "status_error" => &mut self.status_error,
            "chat_bg" => &mut self.chat_bg,
            "chat_input_bg" => &mut self.chat_input_bg,
            "chat_selected_bg" => &mut self.chat_selected_bg,
            "chat_user_gutter" => &mut self.chat_user_gutter,
            "chat_user_text" => &mut self.chat_user_text,
            "chat_agent_gutter" => &mut self.chat_agent_gutter,
            "chat_agent_text" => &mut self.chat_agent_text,
            "chat_thinking_gutter" => &mut self.chat_thinking_gutter,
            "chat_thinking_text" => &mut self.chat_thinking_text,
            "chat_plan_gutter" => &mut self.chat_plan_gutter,
            "chat_plan_text" => &mut self.chat_plan_text,
            "chat_system_gutter" => &mut self.chat_system_gutter,
            "chat_system_text" => &mut self.chat_system_text,
            "tool_title" => &mut self.tool_title,
            "tool_input" => &mut self.tool_input,
            "tool_output" => &mut self.tool_output,
            "status_bar_bg" => &mut self.status_bar_bg,
            "status_bar_separator" => &mut self.status_bar_separator,
            "status_bar_agent" => &mut self.status_bar_agent,
            "status_bar_model" => &mut self.status_bar_model,
            "status_bar_mode" => &mut self.status_bar_mode,
            "status_bar_repo" => &mut self.status_bar_repo,
            "status_bar_mcp" => &mut self.status_bar_mcp,
            "status_bar_ctx" => &mut self.status_bar_ctx,
            "status_bar_help" => &mut self.status_bar_help,
            "modal_bg" => &mut self.modal_bg,
            "modal_selected_fg" => &mut self.modal_selected_fg,
            "modal_permission" => &mut self.modal_permission,
            "modal_permission_allow" => &mut self.modal_permission_allow,
            "modal_permission_reject" => &mut self.modal_permission_reject,
            "modal_mode" => &mut self.modal_mode,
            "modal_model" => &mut self.modal_model,
            "modal_help" => &mut self.modal_help,
            "markdown_heading" => &mut self.markdown_heading,
            "markdown_code" => &mut self.markdown_code,
            "markdown_fence" => &mut self.markdown_fence,
            "markdown_link" => &mut self.markdown_link,
            "markdown_muted" => &mut self.markdown_muted,
            "markdown_check" => &mut self.markdown_check,
            "syntax_plain" => &mut self.syntax_plain,
            "syntax_comment" => &mut self.syntax_comment,
            "syntax_keyword" => &mut self.syntax_keyword,
            "syntax_type" => &mut self.syntax_type,
            "syntax_function" => &mut self.syntax_function,
            "syntax_string" => &mut self.syntax_string,
            "syntax_number" => &mut self.syntax_number,
            "syntax_constant" => &mut self.syntax_constant,
            "diff_added" => &mut self.diff_added,
            "diff_removed" => &mut self.diff_removed,
            "diff_hunk" => &mut self.diff_hunk,
            "diff_header" => &mut self.diff_header,
            "diff_context" => &mut self.diff_context,
            other => return Err(anyhow!("Unknown theme color key '{other}'")),
        };
        *slot = value;
        Ok(())
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> ThemeColor {
    ThemeColor(Color::Rgb(r, g, b))
}

#[cfg(test)]
#[path = "../tests/unit/theme.rs"]
mod tests;
