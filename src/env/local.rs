// SPDX-License-Identifier: GPL-2.0-or-later

//! Local host build and test environment driver.

use crate::env::{EnvConfig, ExecOutput, ExecRequest, run_command_bounded};
use crate::repo::RepoContext;
use anyhow::Result;
use std::path::Path;
use tokio::process::Command;

#[allow(dead_code)]
pub(crate) async fn exec(
    cfg: &EnvConfig,
    repo: &RepoContext,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let cwd = match rel_cwd {
        Some(rel) if !rel.as_os_str().is_empty() => repo.root.join(rel),
        _ => repo.root.clone(),
    };

    let mut cmd = Command::new(&req.argv[0]);
    cmd.args(&req.argv[1..]).current_dir(cwd);
    for (k, v) in &cfg.env {
        cmd.env(k, v);
    }

    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}
