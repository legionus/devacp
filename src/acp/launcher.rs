// SPDX-License-Identifier: GPL-2.0-or-later

//! Launch specification builders for host, Podman, and SSH ACP agent processes.

use crate::acp::AcpVersion;
use crate::config::{AgentPreset, AgentRuntime};
use crate::sandbox::ssh::posix_shell_quote;
use crate::validate::validate_host_bind_path;
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Name of the native Ollama ACP provider binary built with `--features provider-ollama`.
pub(crate) const OLLAMA_PROVIDER_BIN: &str = "devacp-provider-ollama";

/// Default Podman network mode for containerized ACP agents (`host` allows
/// loopback HTTP MCP on `127.0.0.1` and OAuth loopback callbacks during
/// `authenticate` with the host browser).
pub(crate) const DEFAULT_PODMAN_AGENT_NETWORK: &str = "host";

pub(crate) fn effective_podman_network(network: Option<&str>) -> &str {
    network.unwrap_or(DEFAULT_PODMAN_AGENT_NETWORK)
}

/// Resolved OS process specification for spawning an ACP agent.
#[derive(Debug, Clone)]
pub(crate) struct AgentLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
    pub podman_container_name: Option<String>,
    pub preferred_acp_version: Option<AcpVersion>,
}

fn preferred_acp_version_for(preset: &AgentPreset) -> Option<AcpVersion> {
    preset.acp_version.and_then(AcpVersion::from_u32)
}

pub(crate) fn home_dir_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Locate the `devacp-provider-ollama` executable for an Ollama preset:
/// explicit `preset.command`, sibling of the running `devacp` binary, then `$PATH`.
pub(crate) fn resolve_ollama_provider_binary(preset: &AgentPreset) -> Option<PathBuf> {
    if !preset.command.trim().is_empty() {
        return crate::agents::probe::find_in_path(&preset.command);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(OLLAMA_PROVIDER_BIN);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    crate::agents::probe::find_in_path(OLLAMA_PROVIDER_BIN)
}

/// Build an `AgentLaunchSpec` for `AgentRuntime::Ollama` invoking
/// `devacp-provider-ollama` with typed CLI flags.
pub(crate) fn build_ollama_launch_spec(
    agent_label: &str,
    preset: &AgentPreset,
    repo_root: &Path,
) -> Result<AgentLaunchSpec> {
    let program = resolve_ollama_provider_binary(preset).ok_or_else(|| {
        anyhow!(
            "Ollama provider binary '{OLLAMA_PROVIDER_BIN}' for agent '{agent_label}' was not found; build with '--features provider-ollama' (enabled by default) or set 'command'"
        )
    })?;
    Ok(build_ollama_launch_spec_with_program(
        program.to_string_lossy().into_owned(),
        preset,
        repo_root,
    ))
}

pub(crate) fn build_ollama_launch_spec_with_program(
    program: String,
    preset: &AgentPreset,
    repo_root: &Path,
) -> AgentLaunchSpec {
    let mut args = Vec::new();
    let cfg = &preset.ollama;
    if let Some(ref url) = cfg.url {
        args.push("--url".to_string());
        args.push(url.clone());
    }
    if let Some(ref model) = cfg.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    if let Some(num_ctx) = cfg.num_ctx {
        args.push("--num-ctx".to_string());
        args.push(num_ctx.to_string());
    }
    if let Some(ref thinking) = cfg.thinking {
        args.push("--thinking".to_string());
        args.push(thinking.clone());
    }
    if let Some(ref keep_alive) = cfg.keep_alive {
        args.push("--keep-alive".to_string());
        args.push(keep_alive.clone());
    }
    if let Some(ref temperature) = cfg.temperature {
        args.push("--temperature".to_string());
        args.push(temperature.clone());
    }
    if let Some(max_steps) = cfg.max_steps {
        args.push("--max-steps".to_string());
        args.push(max_steps.to_string());
    }
    if let Some(ref api_key_env) = cfg.api_key_env {
        args.push("--api-key-env".to_string());
        args.push(api_key_env.clone());
    }
    args.extend(preset.args.iter().cloned());

    AgentLaunchSpec {
        program,
        args,
        env: preset.env.clone(),
        cwd: repo_root.to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: preferred_acp_version_for(preset),
    }
}

/// Build an `AgentLaunchSpec` for `preset` targeting `repo_root`.
/// When `ssh_mcp_forward_port` is provided for `AgentRuntime::Ssh`, adds an
/// `ssh -R 127.0.0.1:<port>:127.0.0.1:<port>` reverse tunnel with
/// `ExitOnForwardFailure=yes` so the remote agent reaches the host's
/// embedded HTTP MCP server over loopback.
pub(crate) fn build_agent_launch_spec(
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
            preferred_acp_version: preferred_acp_version_for(preset),
        }),
        AgentRuntime::Podman => {
            let home_dir = home_dir_from_env();
            build_podman_launch_spec(agent_label, preset, repo_root, home_dir.as_deref())
        }
        AgentRuntime::Ssh => build_ssh_launch_spec(preset, repo_root, ssh_mcp_forward_port),
        AgentRuntime::Ollama => build_ollama_launch_spec(agent_label, preset, repo_root),
    }
}

/// Ensure all configured `dirs` host paths exist before launching or logging
/// into a host or Podman agent (so `podman -v ...` does not fail on first run
/// and host agents have their directories ready).
pub(crate) fn ensure_agent_dirs_exist(preset: &AgentPreset) -> Result<()> {
    let home = home_dir_from_env();
    ensure_agent_dirs_exist_in(preset, home.as_deref())
}

pub(crate) fn ensure_agent_dirs_exist_in(
    preset: &AgentPreset,
    home_dir: Option<&Path>,
) -> Result<()> {
    if matches!(preset.runtime, AgentRuntime::Ssh | AgentRuntime::Ollama) || preset.dirs.is_empty()
    {
        return Ok(());
    }
    let home = home_dir
        .ok_or_else(|| anyhow!("HOME environment variable is required to prepare agent dirs"))?;
    validate_host_bind_path(home, "HOME directory")?;
    for mount in &preset.dirs {
        let host_dir = home.join(&mount.path);
        validate_host_bind_path(&host_dir, "agent dir host path")?;
        if !host_dir.exists() {
            std::fs::create_dir_all(&host_dir).with_context(|| {
                format!("Failed to create agent directory '{}'", host_dir.display())
            })?;
        }
    }
    Ok(())
}

/// Build an interactive login `AgentLaunchSpec` using `preset.login_args`.
pub(crate) fn build_agent_login_spec(
    agent_label: &str,
    preset: &AgentPreset,
) -> Result<AgentLaunchSpec> {
    if preset.login_args.is_empty() {
        return Err(anyhow!(
            "Agent '{agent_label}' does not configure 'login_args' in its preset"
        ));
    }
    match preset.runtime {
        AgentRuntime::Host => Ok(AgentLaunchSpec {
            program: preset.command.clone(),
            args: preset.login_args.clone(),
            env: preset.env.clone(),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            podman_container_name: None,
            preferred_acp_version: None,
        }),
        AgentRuntime::Podman => {
            let home_dir = home_dir_from_env();
            build_podman_login_spec(agent_label, preset, home_dir.as_deref())
        }
        AgentRuntime::Ssh => build_ssh_login_spec(preset),
        AgentRuntime::Ollama => Err(anyhow!(
            "Agent '{agent_label}' uses runtime = \"ollama\" and does not support interactive login"
        )),
    }
}

/// Execute `preset.login_args` interactively inheriting stdio, returning whether
/// the login command exited with status `0`.
pub(crate) fn run_agent_login_blocking(agent_label: &str, preset: &AgentPreset) -> Result<bool> {
    ensure_agent_dirs_exist(preset)?;
    let spec = build_agent_login_spec(agent_label, preset)?;
    let status = std::process::Command::new(&spec.program)
        .args(&spec.args)
        .envs(&spec.env)
        .current_dir(&spec.cwd)
        .status()
        .with_context(|| format!("Failed to launch login command '{}'", spec.program))?;
    Ok(status.success())
}

fn normalize_relative_components(path: &Path) -> Vec<&std::ffi::OsStr> {
    path.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect()
}

fn is_under_read_only_agent_dir(skill_rel: &Path, dirs: &[crate::config::AgentDirMount]) -> bool {
    let skill_comps = normalize_relative_components(skill_rel);
    dirs.iter().filter(|d| d.read_only).any(|d| {
        let dir_comps = normalize_relative_components(&d.path);
        skill_comps.starts_with(&dir_comps)
    })
}

fn append_podman_agent_dirs(
    args: &mut Vec<String>,
    preset: &AgentPreset,
    home_dir: Option<&Path>,
    force_rw: bool,
) -> Result<()> {
    let mask_skills = !force_rw && !preset.skill_dirs.is_empty();
    if preset.dirs.is_empty() && !mask_skills {
        return Ok(());
    }
    let home = home_dir
        .ok_or_else(|| anyhow!("HOME environment variable is required to mount agent dirs"))?;
    validate_host_bind_path(home, "HOME directory")?;
    args.push("-e".to_string());
    args.push(format!("HOME={}", home.display()));

    for mount in &preset.dirs {
        let host_dir = home.join(&mount.path);
        validate_host_bind_path(&host_dir, "agent dir host path")?;
        let mode = if !force_rw && mount.read_only {
            "ro"
        } else {
            "rw"
        };
        args.push("-v".to_string());
        args.push(format!(
            "{}:{}:{mode}",
            host_dir.display(),
            host_dir.display()
        ));
    }

    if mask_skills {
        for skill_rel in &preset.skill_dirs {
            let target = home.join(skill_rel);
            validate_host_bind_path(&target, "agent skill-dirs target path")?;
            if is_under_read_only_agent_dir(skill_rel, &preset.dirs) && !target.is_dir() {
                continue;
            }
            args.push("--tmpfs".to_string());
            args.push(format!(
                "{}:ro,noexec,nosuid,notmpcopyup,size=1m,mode=0555",
                target.display()
            ));
        }
    }
    Ok(())
}

fn append_podman_env_and_image_args(
    args: &mut Vec<String>,
    preset: &AgentPreset,
    image: &str,
    run_args: &[String],
) {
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
    args.extend(run_args.iter().cloned());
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

    let container_name = format!("devacp-agent-{}", Uuid::new_v4());

    let mut args = vec![
        "run".to_string(),
        "-i".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name.clone(),
        "--tmpfs".to_string(),
        format!(
            "{}:rw,noexec,nosuid,notmpcopyup,size=16m,mode=1777",
            repo_root.display()
        ),
        "--network".to_string(),
        effective_podman_network(preset.network.as_deref()).to_string(),
    ];

    append_podman_agent_dirs(&mut args, preset, home_dir, false)?;
    append_podman_env_and_image_args(&mut args, preset, image, &preset.args);

    Ok(AgentLaunchSpec {
        program: "podman".to_string(),
        args,
        env: HashMap::new(),
        cwd: repo_root.to_path_buf(),
        podman_container_name: Some(container_name),
        preferred_acp_version: preferred_acp_version_for(preset),
    })
}

pub(crate) fn build_podman_login_spec(
    agent_label: &str,
    preset: &AgentPreset,
    home_dir: Option<&Path>,
) -> Result<AgentLaunchSpec> {
    let image = preset
        .image
        .as_deref()
        .ok_or_else(|| anyhow!("Podman agent '{agent_label}' requires an image"))?;

    let container_name = format!("devacp-login-{}", Uuid::new_v4());
    let mut args = vec![
        "run".to_string(),
        "-it".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name,
        "--network".to_string(),
        effective_podman_network(preset.network.as_deref()).to_string(),
    ];

    // Mount all dirs `:rw` during interactive login so credentials persist
    // even if normal ACP runs mount some paths `:ro`.
    append_podman_agent_dirs(&mut args, preset, home_dir, true)?;
    append_podman_env_and_image_args(&mut args, preset, image, &preset.login_args);

    Ok(AgentLaunchSpec {
        program: "podman".to_string(),
        args,
        env: HashMap::new(),
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        podman_container_name: None,
        preferred_acp_version: None,
    })
}

fn format_ssh_remote_command(
    env: &HashMap<String, String>,
    command: &str,
    run_args: &[String],
) -> String {
    let mut remote_parts: Vec<String> = Vec::new();
    if !env.is_empty() {
        let mut env_pairs: Vec<(&String, &String)> = env.iter().collect();
        env_pairs.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in env_pairs {
            remote_parts.push(format!("export {k}={}", posix_shell_quote(v)));
        }
    }
    let mut cmd_words = Vec::with_capacity(1 + run_args.len());
    cmd_words.push(posix_shell_quote(command));
    for arg in run_args {
        cmd_words.push(posix_shell_quote(arg));
    }
    remote_parts.push(format!("exec {}", cmd_words.join(" ")));
    remote_parts.join(" && ")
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

    args.push("--".to_string());
    args.push(host.to_string());
    args.push(format_ssh_remote_command(
        &preset.env,
        &preset.command,
        &preset.args,
    ));

    Ok(AgentLaunchSpec {
        program: "ssh".to_string(),
        args,
        env: HashMap::new(),
        cwd: repo_root.to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: preferred_acp_version_for(preset),
    })
}

pub(crate) fn build_ssh_login_spec(preset: &AgentPreset) -> Result<AgentLaunchSpec> {
    let host = preset
        .host
        .as_deref()
        .ok_or_else(|| anyhow!("SSH agent requires a host"))?;

    let args = vec![
        "-t".to_string(),
        "--".to_string(),
        host.to_string(),
        format_ssh_remote_command(&preset.env, &preset.command, &preset.login_args),
    ];

    Ok(AgentLaunchSpec {
        program: "ssh".to_string(),
        args,
        env: HashMap::new(),
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        podman_container_name: None,
        preferred_acp_version: None,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/acp_launcher.rs"]
mod tests;
