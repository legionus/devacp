// SPDX-License-Identifier: GPL-2.0-or-later

//! Remote SSH build and test environment driver.

use crate::sandbox::{
    CommandRunOptions, ExecOutput, ExecRequest, SandboxConfig, run_command_bounded,
    run_command_with_options,
};
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::path::{Component, Path};
use tokio::process::Command;

/// Quote a single argument safely for POSIX `/bin/sh`.
pub(crate) fn posix_shell_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build a safe POSIX remote command snippet `export K='V' && cd -- '...' && exec ...`
/// shared by direct SSH sandboxes and QEMU loopback SSH execution.
pub(crate) fn build_remote_exec_script(
    env: &HashMap<String, String>,
    workdir: Option<&str>,
    rel_cwd: Option<&Path>,
    argv: &[String],
) -> String {
    let mut script_parts: Vec<String> = Vec::new();

    if !env.is_empty() {
        let mut env_pairs: Vec<(&String, &String)> = env.iter().collect();
        env_pairs.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in env_pairs {
            script_parts.push(format!("export {k}={}", posix_shell_quote(v)));
        }
    }

    if let Some(target_dir) = resolve_remote_dir(workdir, rel_cwd) {
        script_parts.push(format!("cd -- {}", posix_shell_quote(&target_dir)));
    }

    let quoted_argv: Vec<String> = argv.iter().map(|a| posix_shell_quote(a)).collect();
    script_parts.push(format!("exec {}", quoted_argv.join(" ")));
    script_parts.join(" && ")
}

/// Build `ssh -o BatchMode=yes -- <host> <remote_cmd>` arguments without
/// invoking a local shell on the host.
pub(crate) fn build_ssh_args(
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    argv: &[String],
) -> Result<Vec<String>> {
    let host = cfg
        .host
        .as_deref()
        .ok_or_else(|| anyhow!("SSH environment requires a host"))?;

    let script = build_remote_exec_script(&cfg.env, cfg.workdir.as_deref(), rel_cwd, argv);

    Ok(vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "--".to_string(),
        host.to_string(),
        script,
    ])
}

fn resolve_remote_dir(base: Option<&str>, rel: Option<&Path>) -> Option<String> {
    let rel_segs: Vec<String> = rel
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    match (base, rel_segs.is_empty()) {
        (Some(b), true) => Some(b.to_string()),
        (Some(b), false) => {
            let trimmed = b.trim_end_matches('/');
            if trimmed.is_empty() {
                Some(format!("/{}", rel_segs.join("/")))
            } else {
                Some(format!("{trimmed}/{}", rel_segs.join("/")))
            }
        }
        (None, false) => Some(rel_segs.join("/")),
        (None, true) => None,
    }
}

pub(crate) async fn exec(
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let args = build_ssh_args(cfg, rel_cwd, req.argv)?;
    let mut cmd = Command::new("ssh");
    cmd.args(&args);
    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}

pub(crate) async fn exec_prepare(
    cfg: &SandboxConfig,
    argv: &[String],
    opts: CommandRunOptions<'_>,
) -> Result<ExecOutput> {
    let args = build_ssh_args(cfg, None, argv)?;
    let mut cmd = Command::new("ssh");
    cmd.args(&args);
    run_command_with_options(&mut cmd, opts).await
}
