// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use ratatui::style::Color;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor(pub Color);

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
    #[serde(default = "default_dark_gray")]
    pub divider: ThemeColor,
    #[serde(default = "default_green")]
    pub prompt_gutter: ThemeColor,
    #[serde(default = "default_cyan")]
    pub agent_gutter: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub thinking_gutter: ThemeColor,
    #[serde(default = "default_blue")]
    pub plan_gutter: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub system_gutter: ThemeColor,
    #[serde(default = "default_yellow")]
    pub selected_gutter: ThemeColor,

    #[serde(default = "default_white")]
    pub user_text: ThemeColor,
    #[serde(default = "default_reset")]
    pub agent_text: ThemeColor,
    #[serde(default = "default_reset")]
    pub thinking_text: ThemeColor,
    #[serde(default = "default_light_blue")]
    pub plan_text: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub system_text: ThemeColor,
    #[serde(default = "default_cyan")]
    pub markdown_heading: ThemeColor,
    #[serde(default = "default_yellow")]
    pub markdown_code: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub markdown_fence: ThemeColor,

    #[serde(default = "default_green")]
    pub tool_completed: ThemeColor,
    #[serde(default = "default_red")]
    pub tool_failed: ThemeColor,
    #[serde(default = "default_yellow")]
    pub tool_running: ThemeColor,
    #[serde(default = "default_light_yellow")]
    pub tool_title: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub tool_input: ThemeColor,
    #[serde(default = "default_gray")]
    pub tool_output: ThemeColor,

    #[serde(default = "default_green")]
    pub status_idle: ThemeColor,
    #[serde(default = "default_yellow")]
    pub status_busy: ThemeColor,
    #[serde(default = "default_dark_gray")]
    pub status_separator: ThemeColor,
    #[serde(default = "default_white")]
    pub status_agent: ThemeColor,
    #[serde(default = "default_yellow")]
    pub status_model: ThemeColor,
    #[serde(default = "default_green")]
    pub status_mode: ThemeColor,
    #[serde(default = "default_light_blue")]
    pub status_repo: ThemeColor,
    #[serde(default = "default_magenta")]
    pub status_mcp: ThemeColor,
    #[serde(default = "default_gray")]
    pub status_ctx: ThemeColor,
    #[serde(default = "default_cyan")]
    pub status_help: ThemeColor,

    #[serde(default = "default_yellow")]
    pub modal_permission: ThemeColor,
    #[serde(default = "default_green")]
    pub modal_mode: ThemeColor,
    #[serde(default = "default_cyan")]
    pub modal_model: ThemeColor,
    #[serde(default = "default_cyan")]
    pub modal_help: ThemeColor,
    #[serde(default = "default_black")]
    pub modal_selected_fg: ThemeColor,
}

const fn default_reset() -> ThemeColor {
    ThemeColor(Color::Reset)
}
const fn default_black() -> ThemeColor {
    ThemeColor(Color::Black)
}
const fn default_red() -> ThemeColor {
    ThemeColor(Color::Red)
}
const fn default_green() -> ThemeColor {
    ThemeColor(Color::Green)
}
const fn default_yellow() -> ThemeColor {
    ThemeColor(Color::Yellow)
}
const fn default_blue() -> ThemeColor {
    ThemeColor(Color::Blue)
}
const fn default_magenta() -> ThemeColor {
    ThemeColor(Color::Magenta)
}
const fn default_cyan() -> ThemeColor {
    ThemeColor(Color::Cyan)
}
const fn default_gray() -> ThemeColor {
    ThemeColor(Color::Gray)
}
const fn default_dark_gray() -> ThemeColor {
    ThemeColor(Color::DarkGray)
}
const fn default_light_yellow() -> ThemeColor {
    ThemeColor(Color::LightYellow)
}
const fn default_light_blue() -> ThemeColor {
    ThemeColor(Color::LightBlue)
}
const fn default_white() -> ThemeColor {
    ThemeColor(Color::White)
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            divider: default_dark_gray(),
            prompt_gutter: default_green(),
            agent_gutter: default_cyan(),
            thinking_gutter: default_dark_gray(),
            plan_gutter: default_blue(),
            system_gutter: default_dark_gray(),
            selected_gutter: default_yellow(),
            user_text: default_white(),
            agent_text: default_reset(),
            thinking_text: default_reset(),
            plan_text: default_light_blue(),
            system_text: default_dark_gray(),
            markdown_heading: default_cyan(),
            markdown_code: default_yellow(),
            markdown_fence: default_dark_gray(),
            tool_completed: default_green(),
            tool_failed: default_red(),
            tool_running: default_yellow(),
            tool_title: default_light_yellow(),
            tool_input: default_dark_gray(),
            tool_output: default_gray(),
            status_idle: default_green(),
            status_busy: default_yellow(),
            status_separator: default_dark_gray(),
            status_agent: default_white(),
            status_model: default_yellow(),
            status_mode: default_green(),
            status_repo: default_light_blue(),
            status_mcp: default_magenta(),
            status_ctx: default_gray(),
            status_help: default_cyan(),
            modal_permission: default_yellow(),
            modal_mode: default_green(),
            modal_model: default_cyan(),
            modal_help: default_cyan(),
            modal_selected_fg: default_black(),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/theme.rs"]
mod tests;
