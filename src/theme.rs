// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use ratatui::style::Color;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor(pub Color);

impl Default for ThemeColor {
    fn default() -> Self {
        Self(Color::Reset)
    }
}

impl ThemeColor {
    pub const fn color(self) -> Color {
        self.0
    }

    pub fn parse(raw: &str) -> Result<Self> {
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

        let normalized = trimmed
            .to_ascii_lowercase()
            .replace(['-', ' '], "_");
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

        if let Some(idx_str) = normalized
            .strip_prefix("color")
            .or_else(|| {
                normalized
                    .strip_prefix("indexed(")
                    .and_then(|s| s.strip_suffix(')'))
            })
        {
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
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16)?;
            let g = u8::from_str_radix(&hex[2..4], 16)?;
            let b = u8::from_str_radix(&hex[4..6], 16)?;
            Ok(Color::Rgb(r, g, b))
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16)? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16)? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16)? * 17;
            Ok(Color::Rgb(r, g, b))
        }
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
                formatter.write_str("a color name, #RRGGBB/#RGB hex string, or 0..255 palette index")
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
pub struct Theme {
    // General UI chrome & selection
    pub ui_divider: ThemeColor,
    pub ui_text: ThemeColor,
    pub ui_muted: ThemeColor,
    pub ui_accent: ThemeColor,
    pub ui_panel_bg: ThemeColor,
    pub ui_selected_fg: ThemeColor,
    pub ui_selected_bg: ThemeColor,
    pub ui_selected_gutter: ThemeColor,

    // Semantic UI statuses
    pub status_ok: ThemeColor,
    pub status_running: ThemeColor,
    pub status_pending: ThemeColor,
    pub status_warning: ThemeColor,
    pub status_error: ThemeColor,

    // Chat transcript & input zone
    pub chat_bg: ThemeColor,
    pub chat_input_bg: ThemeColor,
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
    pub fn catppuccin_muted() -> Self {
        Self {
            ui_divider: rgb(0x45, 0x47, 0x5a),
            ui_text: rgb(0xcd, 0xd6, 0xf4),
            ui_muted: rgb(0x6c, 0x70, 0x86),
            ui_accent: rgb(0xa6, 0xe3, 0xa1),
            ui_panel_bg: rgb(0x31, 0x32, 0x44),
            ui_selected_fg: rgb(0x1e, 0x1e, 0x2e),
            ui_selected_bg: rgb(0x45, 0x47, 0x5a),
            ui_selected_gutter: rgb(0xf9, 0xe2, 0xaf),

            status_ok: rgb(0xa6, 0xe3, 0xa1),
            status_running: rgb(0xf9, 0xe2, 0xaf),
            status_pending: rgb(0x89, 0xb4, 0xfa),
            status_warning: rgb(0xfa, 0xb3, 0x87),
            status_error: rgb(0xf3, 0x8b, 0xa8),

            chat_bg: rgb(0x1e, 0x1e, 0x2e),
            chat_input_bg: rgb(0x28, 0x28, 0x3a),
            chat_user_gutter: rgb(0xa6, 0xe3, 0xa1),
            chat_user_text: rgb(0xcd, 0xd6, 0xf4),
            chat_agent_gutter: rgb(0x89, 0xb4, 0xfa),
            chat_agent_text: rgb(0xc1, 0xc6, 0xd6),
            chat_thinking_gutter: rgb(0x6c, 0x70, 0x86),
            chat_thinking_text: rgb(0x93, 0x99, 0xb2),
            chat_plan_gutter: rgb(0x89, 0xb4, 0xfa),
            chat_plan_text: rgb(0x89, 0xb4, 0xfa),
            chat_system_gutter: rgb(0x6c, 0x70, 0x86),
            chat_system_text: rgb(0x6c, 0x70, 0x86),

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
}

const fn rgb(r: u8, g: u8, b: u8) -> ThemeColor {
    ThemeColor(Color::Rgb(r, g, b))
}

#[cfg(test)]
#[path = "../tests/unit/theme.rs"]
mod tests;
