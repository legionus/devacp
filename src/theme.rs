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
pub struct Theme {
    #[serde(default = "default_divider")]
    pub divider: ThemeColor,
    #[serde(default = "default_prompt_gutter")]
    pub prompt_gutter: ThemeColor,
    #[serde(default = "default_agent_gutter")]
    pub agent_gutter: ThemeColor,
    #[serde(default = "default_thinking_gutter")]
    pub thinking_gutter: ThemeColor,
    #[serde(default = "default_plan_gutter")]
    pub plan_gutter: ThemeColor,
    #[serde(default = "default_system_gutter")]
    pub system_gutter: ThemeColor,
    #[serde(default = "default_selected_gutter")]
    pub selected_gutter: ThemeColor,

    #[serde(default = "default_user_text")]
    pub user_text: ThemeColor,
    #[serde(default = "default_agent_text")]
    pub agent_text: ThemeColor,
    #[serde(default = "default_thinking_text")]
    pub thinking_text: ThemeColor,
    #[serde(default = "default_plan_text")]
    pub plan_text: ThemeColor,
    #[serde(default = "default_system_text")]
    pub system_text: ThemeColor,
    #[serde(default = "default_markdown_heading")]
    pub markdown_heading: ThemeColor,
    #[serde(default = "default_markdown_code")]
    pub markdown_code: ThemeColor,
    #[serde(default = "default_markdown_fence")]
    pub markdown_fence: ThemeColor,

    // Syntax-highlighting colors for fenced code blocks.
    #[serde(default = "default_syntax_keyword")]
    pub syntax_keyword: ThemeColor,
    #[serde(default = "default_syntax_type")]
    pub syntax_type: ThemeColor,
    #[serde(default = "default_syntax_function")]
    pub syntax_function: ThemeColor,
    #[serde(default = "default_syntax_string")]
    pub syntax_string: ThemeColor,
    #[serde(default = "default_syntax_number")]
    pub syntax_number: ThemeColor,
    #[serde(default = "default_syntax_constant")]
    pub syntax_constant: ThemeColor,

    #[serde(default = "default_tool_completed")]
    pub tool_completed: ThemeColor,
    #[serde(default = "default_tool_failed")]
    pub tool_failed: ThemeColor,
    #[serde(default = "default_tool_running")]
    pub tool_running: ThemeColor,
    #[serde(default = "default_tool_title")]
    pub tool_title: ThemeColor,
    #[serde(default = "default_tool_input")]
    pub tool_input: ThemeColor,
    #[serde(default = "default_tool_output")]
    pub tool_output: ThemeColor,

    #[serde(default = "default_status_idle")]
    pub status_idle: ThemeColor,
    #[serde(default = "default_status_busy")]
    pub status_busy: ThemeColor,
    #[serde(default = "default_status_separator")]
    pub status_separator: ThemeColor,
    #[serde(default = "default_status_agent")]
    pub status_agent: ThemeColor,
    #[serde(default = "default_status_model")]
    pub status_model: ThemeColor,
    #[serde(default = "default_status_mode")]
    pub status_mode: ThemeColor,
    #[serde(default = "default_status_repo")]
    pub status_repo: ThemeColor,
    #[serde(default = "default_status_mcp")]
    pub status_mcp: ThemeColor,
    #[serde(default = "default_status_ctx")]
    pub status_ctx: ThemeColor,
    #[serde(default = "default_status_help")]
    pub status_help: ThemeColor,

    #[serde(default = "default_modal_permission")]
    pub modal_permission: ThemeColor,
    #[serde(default = "default_modal_mode")]
    pub modal_mode: ThemeColor,
    #[serde(default = "default_modal_model")]
    pub modal_model: ThemeColor,
    #[serde(default = "default_modal_help")]
    pub modal_help: ThemeColor,
    #[serde(default = "default_modal_selected_fg")]
    pub modal_selected_fg: ThemeColor,

    // Background colors. `reset` means "leave the terminal default", which
    // keeps old configs and light-terminal setups working unchanged.
    #[serde(default = "default_bg_base")]
    pub bg_base: ThemeColor,
    #[serde(default = "default_bg_panel")]
    pub bg_panel: ThemeColor,
    #[serde(default = "default_bg_input")]
    pub bg_input: ThemeColor,
    #[serde(default = "default_bg_status_bar")]
    pub bg_status_bar: ThemeColor,
    #[serde(default = "default_bg_selected")]
    pub bg_selected: ThemeColor,
    #[serde(default = "default_bg_popup")]
    pub bg_popup: ThemeColor,
}

const fn default_divider() -> ThemeColor {
    rgb(0x45, 0x47, 0x5a)
}
const fn default_prompt_gutter() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_agent_gutter() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_thinking_gutter() -> ThemeColor {
    rgb(0x6c, 0x70, 0x86)
}
const fn default_plan_gutter() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_system_gutter() -> ThemeColor {
    rgb(0x6c, 0x70, 0x86)
}
const fn default_selected_gutter() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_user_text() -> ThemeColor {
    rgb(0xcd, 0xd6, 0xf4)
}
const fn default_agent_text() -> ThemeColor {
    rgb(0xc1, 0xc6, 0xd6)
}
const fn default_thinking_text() -> ThemeColor {
    rgb(0x93, 0x99, 0xb2)
}
const fn default_plan_text() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_system_text() -> ThemeColor {
    rgb(0x6c, 0x70, 0x86)
}
const fn default_markdown_heading() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_markdown_code() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_markdown_fence() -> ThemeColor {
    rgb(0x6c, 0x70, 0x86)
}
const fn default_syntax_keyword() -> ThemeColor {
    rgb(0xf5, 0xc2, 0xe7)
}
const fn default_syntax_type() -> ThemeColor {
    rgb(0x94, 0xe2, 0xd5)
}
const fn default_syntax_function() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_syntax_string() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_syntax_number() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_syntax_constant() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_tool_completed() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_tool_failed() -> ThemeColor {
    rgb(0xf3, 0x8b, 0xa8)
}
const fn default_tool_running() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_tool_title() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_tool_input() -> ThemeColor {
    rgb(0x6c, 0x70, 0x86)
}
const fn default_tool_output() -> ThemeColor {
    rgb(0x93, 0x99, 0xb2)
}
const fn default_status_idle() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_status_busy() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_status_separator() -> ThemeColor {
    rgb(0x45, 0x47, 0x5a)
}
const fn default_status_agent() -> ThemeColor {
    rgb(0xcd, 0xd6, 0xf4)
}
const fn default_status_model() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_status_mode() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_status_repo() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_status_mcp() -> ThemeColor {
    rgb(0xf5, 0xc2, 0xe7)
}
const fn default_status_ctx() -> ThemeColor {
    rgb(0x93, 0x99, 0xb2)
}
const fn default_status_help() -> ThemeColor {
    rgb(0x89, 0xd4, 0xfa)
}
const fn default_modal_permission() -> ThemeColor {
    rgb(0xf9, 0xe2, 0xaf)
}
const fn default_modal_mode() -> ThemeColor {
    rgb(0xa6, 0xe3, 0xa1)
}
const fn default_modal_model() -> ThemeColor {
    rgb(0x89, 0xb4, 0xfa)
}
const fn default_modal_help() -> ThemeColor {
    rgb(0x89, 0xd4, 0xfa)
}
const fn default_modal_selected_fg() -> ThemeColor {
    rgb(0x1e, 0x1e, 0x2e)
}
const fn default_bg_base() -> ThemeColor {
    rgb(0x1e, 0x1e, 0x2e)
}
const fn default_bg_panel() -> ThemeColor {
    rgb(0x31, 0x32, 0x44)
}
const fn default_bg_input() -> ThemeColor {
    rgb(0x28, 0x28, 0x3a)
}
const fn default_bg_status_bar() -> ThemeColor {
    rgb(0x18, 0x18, 0x25)
}
const fn default_bg_selected() -> ThemeColor {
    rgb(0x45, 0x47, 0x5a)
}
const fn default_bg_popup() -> ThemeColor {
    rgb(0x31, 0x32, 0x44)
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
            divider: rgb(0x45, 0x47, 0x5a),
            prompt_gutter: rgb(0xa6, 0xe3, 0xa1),
            agent_gutter: rgb(0x89, 0xb4, 0xfa),
            thinking_gutter: rgb(0x6c, 0x70, 0x86),
            plan_gutter: rgb(0x89, 0xb4, 0xfa),
            system_gutter: rgb(0x6c, 0x70, 0x86),
            selected_gutter: rgb(0xf9, 0xe2, 0xaf),

            user_text: rgb(0xcd, 0xd6, 0xf4),
            agent_text: rgb(0xc1, 0xc6, 0xd6),
            thinking_text: rgb(0x93, 0x99, 0xb2),
            plan_text: rgb(0x89, 0xb4, 0xfa),
            system_text: rgb(0x6c, 0x70, 0x86),
            markdown_heading: rgb(0x89, 0xb4, 0xfa),
            markdown_code: rgb(0xf9, 0xe2, 0xaf),
            markdown_fence: rgb(0x6c, 0x70, 0x86),

            syntax_keyword: rgb(0xf5, 0xc2, 0xe7),
            syntax_type: rgb(0x94, 0xe2, 0xd5),
            syntax_function: rgb(0x89, 0xb4, 0xfa),
            syntax_string: rgb(0xa6, 0xe3, 0xa1),
            syntax_number: rgb(0xf9, 0xe2, 0xaf),
            syntax_constant: rgb(0xf9, 0xe2, 0xaf),

            tool_completed: rgb(0xa6, 0xe3, 0xa1),
            tool_failed: rgb(0xf3, 0x8b, 0xa8),
            tool_running: rgb(0xf9, 0xe2, 0xaf),
            tool_title: rgb(0xf9, 0xe2, 0xaf),
            tool_input: rgb(0x6c, 0x70, 0x86),
            tool_output: rgb(0x93, 0x99, 0xb2),

            status_idle: rgb(0xa6, 0xe3, 0xa1),
            status_busy: rgb(0xf9, 0xe2, 0xaf),
            status_separator: rgb(0x45, 0x47, 0x5a),
            status_agent: rgb(0xcd, 0xd6, 0xf4),
            status_model: rgb(0xf9, 0xe2, 0xaf),
            status_mode: rgb(0xa6, 0xe3, 0xa1),
            status_repo: rgb(0x89, 0xb4, 0xfa),
            status_mcp: rgb(0xf5, 0xc2, 0xe7),
            status_ctx: rgb(0x93, 0x99, 0xb2),
            status_help: rgb(0x89, 0xd4, 0xfa),

            modal_permission: rgb(0xf9, 0xe2, 0xaf),
            modal_mode: rgb(0xa6, 0xe3, 0xa1),
            modal_model: rgb(0x89, 0xb4, 0xfa),
            modal_help: rgb(0x89, 0xd4, 0xfa),
            modal_selected_fg: rgb(0x1e, 0x1e, 0x2e),

            bg_base: rgb(0x1e, 0x1e, 0x2e),
            bg_panel: rgb(0x31, 0x32, 0x44),
            bg_input: rgb(0x28, 0x28, 0x3a),
            bg_status_bar: rgb(0x18, 0x18, 0x25),
            bg_selected: rgb(0x45, 0x47, 0x5a),
            bg_popup: rgb(0x31, 0x32, 0x44),
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> ThemeColor {
    ThemeColor(Color::Rgb(r, g, b))
}

#[cfg(test)]
#[path = "../tests/unit/theme.rs"]
mod tests;
