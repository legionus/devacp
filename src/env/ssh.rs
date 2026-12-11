// SPDX-License-Identifier: GPL-2.0-or-later

//! Remote SSH build and test environment driver.

use crate::env::{EnvConfig, ExecOutput, ExecRequest, run_command_bounded};
use anyhow::{Result, anyhow};
use std::path::{Component, Path};
use tokio::process::Command;

/// Quote a single argument safely for POSIX `/bin/sh`.
#[allow(dead_code)]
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

/// Build `ssh -o BatchMode=yes -- <host> <remote_cmd>` arguments without
/// invoking a local shell on the host.
#[allow(dead_code)]
pub(crate) fn build_ssh_args(
    cfg: &EnvConfig,
    rel_cwd: Option<&Path>,
    argv: &[String],
) -> Result<Vec<String>> {
    let host = cfg
        .host
        .as_deref()
        .ok_or_else(|| anyhow!("SSH environment requires a host"))?;

    let mut script_parts: Vec<String> = Vec::new();

    if !cfg.env.is_empty() {
        let mut env_pairs: Vec<(&String, &String)> = cfg.env.iter().collect();
        env_pairs.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in env_pairs {
            script_parts.push(format!("export {k}={}", posix_shell_quote(v)));
        }
    }

    if let Some(target_dir) = resolve_remote_dir(cfg.workdir.as_deref(), rel_cwd) {
        script_parts.push(format!("cd -- {}", posix_shell_quote(&target_dir)));
    }

    let quoted_argv: Vec<String> = argv.iter().map(|a| posix_shell_quote(a)).collect();
    script_parts.push(format!("exec {}", quoted_argv.join(" ")));

    Ok(vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "--".to_string(),
        host.to_string(),
        script_parts.join(" && "),
    ])
}

#[allow(dead_code)]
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

#[allow(dead_code)]
pub(crate) async fn exec(
    cfg: &EnvConfig,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let args = build_ssh_args(cfg, rel_cwd, req.argv)?;
    let mut cmd = Command::new("ssh");
    cmd.args(&args);
    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}
