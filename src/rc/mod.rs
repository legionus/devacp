// SPDX-License-Identifier: GPL-2.0-or-later

//! Mutt-style configuration lexer, parser, option registry, and command system.

pub(crate) mod blocks;
pub(crate) mod commands;
pub(crate) use devacp::rc_lexer as lexer;
pub(crate) mod options;
pub(crate) mod parser;

/// Built-in default keybindings and slash commands loaded before user `devacprc`.
pub(crate) const DEFAULT_RC: &str = include_str!("default.rc");
