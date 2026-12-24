// SPDX-License-Identifier: GPL-2.0-or-later

//! Local host build and test environment driver.

use crate::repo::RepoContext;
use crate::sandbox::{
    ExecOutput, ExecRequest, SandboxConfig, resolve_effective_build_dir, run_command_bounded,
};
use anyhow::{Context, Result, anyhow};
use std::path::Path;
use tokio::process::Command;

pub(crate) async fn exec(
    cfg: &SandboxConfig,
    repo: &RepoContext,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let Some((program, args)) = req.argv.split_first() else {
        return Err(anyhow!("Command argv cannot be empty"));
    };
    let cwd = match rel_cwd {
        Some(rel) if !rel.as_os_str().is_empty() => repo.root.join(rel),
        _ => repo.root.clone(),
    };

    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    if let Some(build_dir) = resolve_effective_build_dir(cfg, repo) {
        if repo.is_worktree {
            std::fs::create_dir_all(&build_dir).with_context(|| {
                format!(
                    "Failed to create worktree build_dir '{}'",
                    build_dir.display()
                )
            })?;
        }
        cmd.env("DEVACP_BUILD_DIR", &build_dir);
    }
    for (k, v) in &cfg.env {
        cmd.env(k, v);
    }

    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}
