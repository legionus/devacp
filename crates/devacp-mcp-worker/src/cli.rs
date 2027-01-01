// SPDX-License-Identifier: GPL-2.0-or-later

//! Minimal hand-rolled argument parser for `devacp-mcp-worker`.

use anyhow::{Result, anyhow};
use devacp_mcp_worker::refs::parse_ref_cli_arg;
use std::ffi::OsString;
use std::path::PathBuf;

pub(crate) const USAGE: &str = "\
Usage: devacp-mcp-worker (--worker | --edit-worker) [OPTIONS]

Modes:
      --worker                 Run read-only repository/git/skill MCP worker
      --edit-worker            Run read-write MCP edit worker

Options:
      --repo <PATH>            Repository root directory
      --display-root <PATH>    Host path shown in tool outputs (worker mode)
      --ref <NAME=PATH>        Read-only reference repository (repeatable)
      --skills-dir <PATH>      Skills directory path (worker mode)
  -V, --version                Print version information
  -h, --help                   Print help information
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkerMode {
    ReadOnly,
    Edit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedCommand {
    Run(WorkerCliArgs),
    Version,
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerCliArgs {
    pub mode: WorkerMode,
    pub repo: Option<PathBuf>,
    pub display_root: Option<PathBuf>,
    pub refs: Vec<(String, PathBuf)>,
    pub skills_dir: Option<PathBuf>,
}

fn next_value(iter: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<OsString> {
    iter.next()
        .ok_or_else(|| anyhow!("Missing value for {flag}"))
}

pub(crate) fn parse_args<I>(args: I) -> Result<ParsedCommand>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter();
    let mut read_only = false;
    let mut edit = false;
    let mut repo = None;
    let mut display_root = None;
    let mut refs = Vec::new();
    let mut skills_dir = None;

    while let Some(arg) = iter.next() {
        let Some(flag) = arg.to_str() else {
            return Err(anyhow!("Unexpected non-UTF-8 argument: {arg:?}"));
        };
        match flag {
            "--worker" => read_only = true,
            "--edit-worker" => edit = true,
            "--repo" => repo = Some(PathBuf::from(next_value(&mut iter, "--repo")?)),
            "--display-root" => {
                display_root = Some(PathBuf::from(next_value(&mut iter, "--display-root")?));
            }
            "--ref" => {
                let raw = next_value(&mut iter, "--ref")?;
                let raw_str = raw
                    .to_str()
                    .ok_or_else(|| anyhow!("--ref value must be valid UTF-8"))?;
                refs.push(parse_ref_cli_arg(raw_str)?);
            }
            "--skills-dir" => {
                skills_dir = Some(PathBuf::from(next_value(&mut iter, "--skills-dir")?));
            }
            "-V" | "--version" => return Ok(ParsedCommand::Version),
            "-h" | "--help" => return Ok(ParsedCommand::Help),
            other => return Err(anyhow!("Unknown argument: {other}")),
        }
    }

    let mode = match (read_only, edit) {
        (true, false) => WorkerMode::ReadOnly,
        (false, true) => WorkerMode::Edit,
        (true, true) => {
            return Err(anyhow!("--worker and --edit-worker are mutually exclusive"));
        }
        (false, false) => {
            return Err(anyhow!("Specify exactly one of --worker or --edit-worker"));
        }
    };

    Ok(ParsedCommand::Run(WorkerCliArgs {
        mode,
        repo,
        display_root,
        refs,
        skills_dir,
    }))
}

#[cfg(test)]
#[path = "../../../tests/unit/mcp_worker_cli.rs"]
mod tests;
