// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

pub mod cli_format;
pub mod io_util;
pub mod sanitize;
pub mod validate;

/// Quote- and escape-aware rc command lexer. Shared with the binary's private
/// `rc` module tree (which depends on binary-only modules); exposed here so
/// the out-of-tree fuzz crate (`fuzz/`) can fuzz it without a refactor.
#[path = "rc/lexer.rs"]
pub mod rc_lexer;
