// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

mod cli;

use anyhow::Result;
use cli::{ParsedCommand, USAGE, WorkerMode, parse_args};
use devacp_mcp_worker::protocol::{run_edit_worker_stdio, run_worker_stdio};
use devacp_mcp_worker::refs::RefRepoRegistry;
use devacp_mcp_worker::repo::RepoContext;
use devacp_mcp_worker::skills::SkillRegistry;
use devacp_mcp_worker::tools::WorkerToolEngine;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let parsed = parse_args(std::env::args_os().skip(1))?;
    match parsed {
        ParsedCommand::Version => {
            let mut out = std::io::stdout().lock();
            writeln!(out, "devacp-mcp-worker {}", env!("CARGO_PKG_VERSION"))?;
            Ok(())
        }
        ParsedCommand::Help => {
            let mut out = std::io::stdout().lock();
            out.write_all(USAGE.as_bytes())?;
            Ok(())
        }
        ParsedCommand::Run(args) => match args.mode {
            WorkerMode::Edit => {
                let repo = Arc::new(RepoContext::discover(args.repo.as_deref())?);
                run_edit_worker_stdio(repo).await
            }
            WorkerMode::ReadOnly => {
                let refs = Arc::new(RefRepoRegistry::build(&BTreeMap::new(), &args.refs)?);
                let mut discovered = RepoContext::discover(args.repo.as_deref())?;
                discovered.display_root = args.display_root;
                let repo = Arc::new(discovered);
                let skills = Arc::new(SkillRegistry::discover(args.skills_dir.as_deref())?);
                let engine = WorkerToolEngine::new(repo, refs, skills, false);
                run_worker_stdio(engine).await
            }
        },
    }
}
