// SPDX-License-Identifier: GPL-2.0-or-later

//! Mutt-style configuration lexer, parser, option registry, and command system.

pub mod blocks;
pub mod commands;
pub mod lexer;
pub mod options;
pub mod parser;

/// Built-in default keybindings and slash commands loaded before user `devacprc`.
pub const DEFAULT_RC: &str = include_str!("default.rc");
