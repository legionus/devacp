// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

pub mod cli_format;
pub use devacp_mcp_worker::{io_util, sanitize, validate};

mod acp;
mod agents;
mod checkpoint;
mod cli;
mod config;
mod container_image;
mod keybindings;
mod lifecycle;
mod loop_guard;
mod mcp;
mod rc;
pub(crate) use devacp_mcp_worker::{refs, repo, skills, tool_display};
mod sandbox;
mod sessions;
mod shell_command;
mod status_bar;
mod system;
mod theme;
mod tui;
mod util;
mod worktree;

/// Quote- and escape-aware rc command lexer, re-exported so the out-of-tree
/// fuzz crate (`fuzz/`) can exercise it directly.
pub use crate::rc::lexer as rc_lexer;

#[cfg(feature = "fuzzing")]
pub mod fuzz_hooks;

#[cfg(test)]
#[path = "../tests/unit/test_support.rs"]
pub(crate) mod test_support;

/// Entry point for the `devacp` CLI binary.
pub async fn run() -> anyhow::Result<()> {
    cli::run().await
}
