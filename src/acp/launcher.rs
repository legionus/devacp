// SPDX-License-Identifier: GPL-2.0-or-later

//! Launch specification builders for host, Podman, and SSH ACP agent processes.

use crate::config::{AgentPreset, AgentRuntime};
use crate::sandbox::ssh::posix_shell_quote;
use crate::util::random_hex;
use crate::validate::{sanitize_container_label, validate_host_bind_path};
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Resolved OS process specification for spawning an ACP agent.
#[derive(Debug, Clone)]
pub struct AgentLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
    pub podman_container_name: Option<String>,
}

/// Build an `AgentLaunchSpec` for `preset` targeting `repo_root`.
/// When `ssh_mcp_forward_port` is provided for `AgentRuntime::Ssh`, adds an
/// `ssh -R 127.0.0.1:<port>:127.0.0.1:<port>` reverse tunnel with
/// `ExitOnForwardFailure=yes` so the remote agent reaches the host's
/// embedded HTTP MCP server over loopback.
pub fn build_agent_launch_spec(
    agent_label: &str,
    preset: &AgentPreset,
    repo_root: &Path,
    ssh_mcp_forward_port: Option<u16>,
) -> Result<AgentLaunchSpec> {
    match preset.runtime {
        AgentRuntime::Host => Ok(AgentLaunchSpec {
            program: preset.command.clone(),
            args: preset.args.clone(),
            env: preset.env.clone(),
            cwd: repo_root.to_path_buf(),
            podman_container_name: None,
        }),
        AgentRuntime::Podman => {
            let home_dir = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            build_podman_launch_spec(agent_label, preset, repo_root, home_dir.as_deref())
        }
        AgentRuntime::Ssh => build_ssh_launch_spec(preset, repo_root, ssh_mcp_forward_port),
    }
}

pub(crate) fn build_podman_launch_spec(
    agent_label: &str,
    preset: &AgentPreset,
    repo_root: &Path,
    home_dir: Option<&Path>,
) -> Result<AgentLaunchSpec> {
    let image = preset
        .image
        .as_deref()
        .ok_or_else(|| anyhow!("Podman agent '{agent_label}' requires an image"))?;
    validate_host_bind_path(repo_root, "repository root")?;

    let container_name = format!(
        "devacp-agent-{}-{}-{}",
        sanitize_container_label(agent_label),
        std::process::id(),
        random_hex(6)?
    );

    let mut args = vec![
        "run".to_string(),
        "-i".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name.clone(),
        "--tmpfs".to_string(),
        format!(
            "{}:rw,noexec,nosuid,size=16m,mode=1777",
            repo_root.display()
        ),
    ];

    if let Some(net) = preset.network.as_deref() {
        args.push("--network".to_string());
        args.push(net.to_string());
    }

    if !preset.auth_dirs.is_empty() {
        let home = home_dir.ok_or_else(|| {
            anyhow!("HOME environment variable is required to mount agent auth_dirs")
        })?;
        validate_host_bind_path(home, "HOME directory")?;
        args.push("-e".to_string());
        args.push(format!("HOME={}", home.display()));

        for mount in &preset.auth_dirs {
            let host_dir = home.join(&mount.path);
            validate_host_bind_path(&host_dir, "agent auth_dirs host path")?;
            let mode = if mount.read_only { "ro" } else { "rw" };
            args.push("-v".to_string());
            args.push(format!(
                "{}:{}:{mode}",
                host_dir.display(),
                host_dir.display()
            ));
        }
    }

    let mut env_pairs: Vec<(&String, &String)> = preset.env.iter().collect();
    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in env_pairs {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    if !preset.command.trim().is_empty() {
        // Override any image ENTRYPOINT (e.g. `ENTRYPOINT ["opencode"]`) so
        // passing `<command> <args...>` does not duplicate the binary name.
        args.push("--entrypoint".to_string());
        args.push(String::new());
        args.push(image.to_string());
        args.push(preset.command.clone());
    } else {
        args.push(image.to_string());
    }
    args.extend(preset.args.iter().cloned());

    Ok(AgentLaunchSpec {
        program: "podman".to_string(),
        args,
        env: HashMap::new(),
        cwd: repo_root.to_path_buf(),
        podman_container_name: Some(container_name),
    })
}

pub(crate) fn build_ssh_launch_spec(
    preset: &AgentPreset,
    repo_root: &Path,
    ssh_mcp_forward_port: Option<u16>,
) -> Result<AgentLaunchSpec> {
    let host = preset
        .host
        .as_deref()
        .ok_or_else(|| anyhow!("SSH agent requires a host"))?;

    let mut args = vec!["-o".to_string(), "BatchMode=yes".to_string()];

    if let Some(port) = ssh_mcp_forward_port {
        args.push("-o".to_string());
        args.push("ExitOnForwardFailure=yes".to_string());
        args.push("-R".to_string());
        args.push(format!("127.0.0.1:{port}:127.0.0.1:{port}"));
    }

    let mut remote_parts: Vec<String> = Vec::new();
    if !preset.env.is_empty() {
        let mut env_pairs: Vec<(&String, &String)> = preset.env.iter().collect();
        env_pairs.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in env_pairs {
            remote_parts.push(format!("export {k}={}", posix_shell_quote(v)));
        }
    }
    let mut cmd_words = Vec::with_capacity(1 + preset.args.len());
    cmd_words.push(posix_shell_quote(&preset.command));
    for arg in &preset.args {
        cmd_words.push(posix_shell_quote(arg));
    }
    remote_parts.push(format!("exec {}", cmd_words.join(" ")));

    args.push("--".to_string());
    args.push(host.to_string());
    args.push(remote_parts.join(" && "));

    Ok(AgentLaunchSpec {
        program: "ssh".to_string(),
        args,
        env: HashMap::new(),
        cwd: repo_root.to_path_buf(),
        podman_container_name: None,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/acp_launcher.rs"]
mod tests;
