// SPDX-License-Identifier: GPL-2.0-or-later

//! Podman container build and test environment driver.

use crate::sandbox::{SandboxConfig, ExecOutput, ExecRequest, resolve_effective_build_dir, run_command_bounded};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::validate::validate_host_bind_path;
use anyhow::{Context, Result, anyhow};
use std::path::{Component, Path};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const CONTAINER_WORKDIR: &str = "/work";
const CONTAINER_BUILD_DIR: &str = "/build";

/// Build `podman run -d ...` arguments for starting a clean build/test container.
pub(crate) fn build_start_args(
    container_name: &str,
    cfg: &SandboxConfig,
    repo: &RepoContext,
    refs: &RefRepoRegistry,
) -> Result<Vec<String>> {
    let image = cfg
        .image
        .as_deref()
        .ok_or_else(|| anyhow!("Podman environment requires an image"))?;
    let network = cfg.network.as_deref().unwrap_or("none");

    validate_host_bind_path(&repo.root, "repository root")?;

    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name.to_string(),
        "--network".to_string(),
        network.to_string(),
        "-w".to_string(),
        CONTAINER_WORKDIR.to_string(),
        "-v".to_string(),
        format!(
            "{}:{CONTAINER_WORKDIR}:{}",
            repo.root.display(),
            cfg.mount.as_str()
        ),
    ];

    if let Some(build_dir) = resolve_effective_build_dir(cfg, repo) {
        validate_host_bind_path(&build_dir, "environment build_dir")?;
        args.push("-v".to_string());
        args.push(format!("{}:{CONTAINER_BUILD_DIR}:rw", build_dir.display()));
    }

    for cache in &cfg.cache_dirs {
        validate_host_bind_path(&cache.host, "environment cache_dirs.host")?;
        let mode = if cache.read_only { "ro" } else { "rw" };
        args.push("-v".to_string());
        args.push(format!(
            "{}:{}:{mode}",
            cache.host.display(),
            cache.container.display()
        ));
    }

    for (_, entry) in refs.iter() {
        if !entry.mount_in_sandbox {
            continue;
        }
        validate_host_bind_path(&entry.context().root, &format!("ref '{}'", entry.name))?;
        args.push("-v".to_string());
        args.push(format!(
            "{}:/refs/{}:ro",
            entry.context().root.display(),
            entry.name
        ));
    }

    let mut env_pairs: Vec<(&String, &String)> = cfg.env.iter().collect();
    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in env_pairs {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    // Clear any image ENTRYPOINT: `podman run <image> sleep infinity` appends
    // the command to the image entrypoint instead of replacing it, so an image
    // with its own ENTRYPOINT would run that program with `sleep infinity` as
    // arguments and likely exit right after start.
    args.push("--entrypoint".to_string());
    args.push(String::new());
    args.push(image.to_string());
    args.push("sleep".to_string());
    args.push("infinity".to_string());
    Ok(args)
}

/// Build `podman exec ...` arguments for running a command inside the container.
pub(crate) fn build_exec_args(
    container_name: &str,
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    argv: &[String],
) -> Vec<String> {
    let workdir = join_posix_rel(CONTAINER_WORKDIR, rel_cwd);
    let mut args = vec![
        "exec".to_string(),
        "-w".to_string(),
        workdir,
    ];

    let mut env_pairs: Vec<(&String, &String)> = cfg.env.iter().collect();
    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in env_pairs {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    args.push(container_name.to_string());
    args.extend(argv.iter().cloned());
    args
}

fn join_posix_rel(base: &str, rel: Option<&Path>) -> String {
    let mut out = base.trim_end_matches('/').to_string();
    if let Some(rel_path) = rel {
        for comp in rel_path.components() {
            if let Component::Normal(seg) = comp {
                out.push('/');
                out.push_str(&seg.to_string_lossy());
            }
        }
    }
    if out.is_empty() {
        "/".to_string()
    } else {
        out
    }
}

pub(crate) async fn start_container(
    container_name: &str,
    cfg: &SandboxConfig,
    repo: &RepoContext,
    refs: &RefRepoRegistry,
) -> Result<()> {
    if repo.is_worktree
        && let Some(build_dir) = resolve_effective_build_dir(cfg, repo)
    {
        std::fs::create_dir_all(&build_dir).with_context(|| {
            format!(
                "Failed to create worktree build_dir '{}'",
                build_dir.display()
            )
        })?;
    }
    let args = build_start_args(container_name, cfg, repo, refs)?;
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(60), 64 * 1024).await?;
    if out.timed_out {
        return Err(anyhow!("Timed out starting Podman environment container"));
    }
    if out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to start Podman environment container (code {:?}): {}",
            out.exit_code,
            out.stderr.trim()
        ));
    }
    Ok(())
}

pub(crate) async fn exec(
    container_name: &str,
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let args = build_exec_args(container_name, cfg, rel_cwd, req.argv);
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}

pub(crate) async fn stop_container(container_name: &str) {
    let mut cmd = Command::new("podman");
    cmd.args(["rm", "-f", container_name]);
    let _ = run_command_bounded(&mut cmd, Duration::from_secs(10), 16 * 1024).await;
}

/// Best-effort removal of a possibly stale container with the same name.
/// Used before (re)starting an owned container so leftover names from a
/// previous crashed session do not block `podman run --name`.
pub(crate) async fn remove_container_if_exists(container_name: &str) {
    stop_container(container_name).await;
}

/// Check whether a container exists and is currently running.
/// Returns `true` only when podman reports the container as running;
/// any other outcome (missing, stopped, podman error) yields `false`.
pub(crate) async fn container_running(container_name: &str) -> bool {
    let mut cmd = Command::new("podman");
    cmd.args(["inspect", "-f", "{{.State.Running}}", container_name])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(out) = run_command_bounded(&mut cmd, Duration::from_secs(10), 64).await else {
        return false;
    };
    out.exit_code == Some(0) && out.stdout.trim() == "true"
}

/// Check whether a podman error message indicates the container no longer
/// exists. Used to trigger transparent recreation of owned containers after
/// an exec fails with exit 125 "no such container".
pub(crate) fn is_missing_container_error(stderr: &str) -> bool {
    stderr.contains("no such container") || stderr.contains("no container with name or ID")
}

/// Spawn `podman wait <container_name>` as a detached child and return its
/// handle. The child exits as soon as the container stops (or is removed),
/// which lets the session observe container death event-driven instead of
/// polling. Callers must abort the returned handle when done with it.
pub(crate) fn spawn_container_waiter(container_name: &str) -> Result<tokio::process::Child> {
    let mut cmd = Command::new("podman");
    cmd.args(["wait", container_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd.spawn().context("Failed to spawn Podman container waiter")
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_podman.rs"]
mod tests;
