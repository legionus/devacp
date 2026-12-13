// SPDX-License-Identifier: GPL-2.0-or-later

//! Reproducible build and test environment configuration and lifecycle drivers.

pub mod jobs;
pub mod local;
pub mod podman;
pub mod ssh;

use crate::io_util::read_bounded_stream;
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::util::random_hex;
use crate::validate::{
    sanitize_container_label, validate_env_map, validate_host_bind_path, validate_identifier,
    validate_no_control_chars, validate_safe_token,
};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SandboxDriverKind {
    Local,
    Podman,
    Ssh,
}

impl SandboxDriverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Podman => "podman",
            Self::Ssh => "ssh",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMountMode {
    #[default]
    Rw,
    Ro,
}

impl SandboxMountMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxCacheMount {
    pub host: PathBuf,
    pub container: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxConfig {
    #[serde(default)]
    pub description: Option<String>,
    pub driver: SandboxDriverKind,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub container: Option<String>,
    #[serde(default)]
    pub mount: SandboxMountMode,
    #[serde(default)]
    pub build_dir: Option<PathBuf>,
    #[serde(default)]
    pub cache_dirs: Vec<SandboxCacheMount>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl SandboxConfig {
    /// Validate environment configuration and ensure driver-specific invariants hold.
    pub fn validate(&self, name: &str) -> Result<()> {
        validate_identifier(name, "Environment name")?;
        validate_env_map(&self.env, &format!("environment '{name}'"))?;

        match self.driver {
            SandboxDriverKind::Podman => {
                if self.host.is_some() || self.workdir.is_some() {
                    return Err(anyhow!(
                        "Podman environment '{name}' cannot set SSH fields ('host' or 'workdir')"
                    ));
                }
                match (self.image.as_deref(), self.container.as_deref()) {
                    (Some(_), Some(_)) => {
                        return Err(anyhow!(
                            "Podman environment '{name}' cannot set both 'image' and 'container'"
                        ));
                    }
                    (None, None) => {
                        return Err(anyhow!(
                            "Podman environment '{name}' must set either 'image' or 'container'"
                        ));
                    }
                    (Some(img), None) => {
                        validate_safe_token(img, &format!("image of environment '{name}'"))?;
                    }
                    (None, Some(cont)) => {
                        validate_safe_token(cont, &format!("container of environment '{name}'"))?;
                    }
                }
                if let Some(net) = self.network.as_deref() {
                    validate_safe_token(net, &format!("network of environment '{name}'"))?;
                }
                if let Some(build_dir) = self.build_dir.as_ref() {
                    validate_host_bind_path(
                        build_dir,
                        &format!("build_dir of environment '{name}'"),
                    )?;
                }
                for cache in &self.cache_dirs {
                    validate_host_bind_path(
                        &cache.host,
                        &format!("cache_dirs.host of environment '{name}'"),
                    )?;
                    validate_container_mount_target(
                        &cache.container,
                        &format!("cache_dirs.container of environment '{name}'"),
                    )?;
                }
            }
            SandboxDriverKind::Ssh => {
                if self.image.is_some()
                    || self.container.is_some()
                    || self.build_dir.is_some()
                    || !self.cache_dirs.is_empty()
                    || self.network.is_some()
                {
                    return Err(anyhow!(
                        "SSH environment '{name}' cannot set Podman-only fields"
                    ));
                }
                let host = self.host.as_deref().ok_or_else(|| {
                    anyhow!("SSH environment '{name}' must specify 'host'")
                })?;
                validate_safe_token(host, &format!("host of environment '{name}'"))?;
                if let Some(wd) = self.workdir.as_deref() {
                    if wd.trim().is_empty() {
                        return Err(anyhow!(
                            "SSH workdir of environment '{name}' cannot be empty"
                        ));
                    }
                    validate_no_control_chars(
                        wd,
                        &format!("workdir of environment '{name}'"),
                    )?;
                }
            }
            SandboxDriverKind::Local => {
                if self.image.is_some()
                    || self.container.is_some()
                    || !self.cache_dirs.is_empty()
                    || self.network.is_some()
                    || self.host.is_some()
                    || self.workdir.is_some()
                {
                    return Err(anyhow!(
                        "Local environment '{name}' cannot set Podman or SSH fields"
                    ));
                }
            }
        }
        Ok(())
    }
}

fn validate_container_mount_target(path: &Path, label: &str) -> Result<()> {
    let raw = path
        .to_str()
        .ok_or_else(|| anyhow!("{label} must be valid UTF-8"))?;
    if raw.trim().is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    validate_no_control_chars(raw, label)?;
    if raw.contains(':') || raw.contains(',') {
        return Err(anyhow!("{label} ('{raw}') must not contain ':' or ','"));
    }
    if !path.is_absolute() || path == Path::new("/") {
        return Err(anyhow!(
            "{label} ('{raw}') must be an absolute non-root container path"
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(anyhow!("{label} ('{raw}') must not contain '..'"));
    }
    Ok(())
}

/// Compute the effective host `build_dir` for `repo`, isolating linked git
/// worktrees under `<build_dir>/<worktree_slug>` so parallel patchsets do not
/// share or overwrite build artifacts.
pub fn resolve_effective_build_dir(cfg: &SandboxConfig, repo: &RepoContext) -> Option<PathBuf> {
    cfg.build_dir.as_ref().map(|base| {
        if repo.is_worktree {
            base.join(repo.worktree_slug())
        } else {
            base.clone()
        }
    })
}

#[derive(Debug, Clone, Copy)]
pub struct ExecRequest<'a> {
    pub argv: &'a [String],
    pub rel_cwd: Option<&'a Path>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxState {
    Idle,
    PodmanRunning {
        container_name: String,
        owned: bool,
    },
    Ready,
}

/// Event-driven liveness tracking for an owned Podman container.
///
/// A detached `podman wait <name>` child exits as soon as the container stops
/// or is removed (OOM, manual `podman rm`, podman restart, ...). The waiter
/// task flips [`SandboxSession::running`] to false immediately, so the status bar
/// never claims a dead container is active, and resets the session state to
/// `Idle` so the next `exec` transparently recreates the container.
struct ContainerWatcher {
    /// Set once the waiter observed the container exit; prevents the shutdown
    /// path from racing with the watcher on the same child handle.
    exited: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

pub struct SandboxSession {
    name: String,
    config: Arc<SandboxConfig>,
    repo: Arc<RepoContext>,
    refs: Arc<RefRepoRegistry>,
    state: SandboxState,
    /// Lock-free mirror of `state != Idle` so the TUI can read it while an
    /// `sandbox_exec` call holds the session mutex.
    running: Arc<AtomicBool>,
    /// Liveness watcher for the currently running owned container, if any.
    watcher: Option<ContainerWatcher>,
}

impl SandboxSession {
    pub fn new(
        name: String,
        config: Arc<SandboxConfig>,
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
    ) -> Self {
        Self {
            name,
            config,
            repo,
            refs,
            state: SandboxState::Idle,
            running: Arc::new(AtomicBool::new(false)),
            watcher: None,
        }
    }

    /// Shared handle reflecting whether the environment is currently alive.
    pub fn running_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.running)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn driver_kind(&self) -> SandboxDriverKind {
        self.config.driver
    }

    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        !matches!(self.state, SandboxState::Idle)
    }

    /// Execute a command inside the configured environment, lazily starting it if needed.
    pub async fn exec(&mut self, req: ExecRequest<'_>) -> Result<ExecOutput> {
        if req.argv.is_empty() || req.argv[0].trim().is_empty() {
            return Err(anyhow!("Command argv cannot be empty"));
        }
        for arg in req.argv {
            validate_no_control_chars(arg, "command argument")?;
        }

        let rel_cwd = match req.rel_cwd {
            Some(cwd) => Some(validate_rel_cwd(&self.repo, cwd)?),
            None => None,
        };

        self.ensure_started().await?;

        match (&self.config.driver, &self.state) {
            (SandboxDriverKind::Local, _) => {
                local::exec(&self.config, &self.repo, rel_cwd.as_deref(), req).await
            }
            (SandboxDriverKind::Podman, SandboxState::PodmanRunning { container_name, owned }) => {
                // External containers are not ours to recreate: verify liveness
                // before exec so a stopped user container yields a clear error
                // instead of a raw podman exit 125. Owned containers are kept
                // alive by the watcher task, so no check is needed here.
                if !owned && !podman::container_running(container_name).await {
                    let msg = format!(
                        "Podman container '{container_name}' for environment '{}' is not running",
                        self.name
                    );
                    self.mark_dead();
                    return Err(anyhow!(msg));
                }
                let owned = *owned;
                let container_name = container_name.clone();
                let out = podman::exec(&container_name, &self.config, rel_cwd.as_deref(), req).await?;
                // `run_command_bounded` reports a nonzero podman exit as Ok,
                // so detect failure cases here instead of via Err. Two owned
                // container failures require recreation:
                // - exit 125 "no such container": the container died between
                //   the liveness check and the exec (or the watcher missed it);
                // - timed_out: only the host-side `podman exec` client was
                //   killed, so the command keeps running inside the container
                //   and can exhaust memory/CPU for subsequent invocations.
                let needs_recreate = owned
                    && (out.timed_out
                        || (out.exit_code == Some(125)
                            && podman::is_missing_container_error(&out.stderr)));
                if needs_recreate {
                    // `podman rm -f` kills leftover processes from the failed
                    // command and is a no-op when the container is already gone.
                    podman::stop_container(&container_name).await;
                    self.mark_dead();
                    self.ensure_started().await?;
                    if out.timed_out {
                        // Report the timeout; the fresh container is ready for
                        // the next exec.
                        return Ok(out);
                    }
                    let SandboxState::PodmanRunning { container_name, .. } = &self.state else {
                        return Err(anyhow!(
                            "Podman environment '{}' failed to re-enter running state",
                            self.name
                        ));
                    };
                    return podman::exec(container_name, &self.config, rel_cwd.as_deref(), req).await;
                }
                Ok(out)
            }
            (SandboxDriverKind::Ssh, _) => {
                ssh::exec(&self.config, rel_cwd.as_deref(), req).await
            }
            (SandboxDriverKind::Podman, _) => {
                Err(anyhow!("Podman environment '{}' failed to enter running state", self.name))
            }
        }
    }

    /// Stop and clean up any owned container started by this session.
    pub async fn shutdown(&mut self) {
        let prev = std::mem::replace(&mut self.state, SandboxState::Idle);
        self.running.store(false, Ordering::Relaxed);
        if let Some(watcher) = self.watcher.take() {
            // Mark exited first so the watcher task does not race with us on
            // state/flag updates, then stop waiting on it.
            watcher.exited.store(true, Ordering::Relaxed);
            watcher.task.abort();
            let _ = watcher.task.await;
        }
        if let SandboxState::PodmanRunning {
            container_name,
            owned: true,
        } = prev
        {
            podman::stop_container(&container_name).await;
        }
    }

    async fn ensure_started(&mut self) -> Result<()> {
        // A dead owned container (watcher already fired) must be recreated
        // transparently instead of failing every exec with podman exit 125.
        if let SandboxState::PodmanRunning { .. } = &self.state {
            if self.watcher.as_ref().is_some_and(|w| w.exited.load(Ordering::Relaxed)) {
                self.mark_dead();
            } else {
                return Ok(());
            }
        }
        if !matches!(self.state, SandboxState::Idle) {
            return Ok(());
        }

        match self.config.driver {
            SandboxDriverKind::Local | SandboxDriverKind::Ssh => {
                self.state = SandboxState::Ready;
            }
            SandboxDriverKind::Podman => {
                if let Some(existing) = self.config.container.as_ref() {
                    self.state = SandboxState::PodmanRunning {
                        container_name: existing.clone(),
                        owned: false,
                    };
                } else {
                    let suffix = random_hex(6)?;
                    let container_name = format!(
                        "devacp-env-{}-{}-{suffix}",
                        sanitize_container_label(&self.name),
                        std::process::id()
                    );
                    // Best-effort cleanup of a stale container with the same
                    // name (e.g. left over from a crashed previous session).
                    podman::remove_container_if_exists(&container_name).await;
                    podman::start_container(
                        &container_name,
                        &self.config,
                        &self.repo,
                        &self.refs,
                    )
                    .await?;
                    self.state = SandboxState::PodmanRunning {
                        container_name: container_name.clone(),
                        owned: true,
                    };
                    self.spawn_watcher(&container_name);
                }
            }
        }
        self.running.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Spawn the detached `podman wait` watcher for an owned container.
    fn spawn_watcher(&mut self, container_name: &str) {
        let exited = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&self.running);
        let mut child = match podman::spawn_container_waiter(container_name) {
            Ok(child) => child,
            Err(err) => {
                // Without a watcher the status bar could go stale again; keep
                // the session honest by treating the env as not running until
                // the next exec re-checks liveness.
                tracing::warn!(
                    "Failed to spawn Podman container waiter for '{container_name}': {err:#}"
                );
                return;
            }
        };
        let exited_for_task = Arc::clone(&exited);
        // `kill_on_drop` is already set on the child, so aborting the task
        // (shutdown path) also kills the lingering `podman wait` process.
        let task = tokio::spawn(async move {
            let _ = child.wait().await;
            if exited_for_task.load(Ordering::Relaxed) {
                // Shutdown already handled this container; do not touch state.
                return;
            }
            // Mark the watcher as fired so `ensure_started` recreates the
            // container on the next exec, and clear the running flag so the
            // status bar goes idle immediately.
            exited_for_task.store(true, Ordering::Relaxed);
            running.store(false, Ordering::Relaxed);
        });
        self.watcher = Some(ContainerWatcher { exited, task });
    }

    /// Reset session state after the owned container was observed dead: drop
    /// the watcher and clear the running flag so the status bar goes idle.
    fn mark_dead(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.exited.store(true, Ordering::Relaxed);
            watcher.task.abort();
        }
        self.state = SandboxState::Idle;
        self.running.store(false, Ordering::Relaxed);
    }
}

fn validate_rel_cwd(repo: &RepoContext, cwd: &Path) -> Result<PathBuf> {
    let raw = cwd
        .to_str()
        .ok_or_else(|| anyhow!("Working directory must be valid UTF-8"))?;
    validate_no_control_chars(raw, "working directory")?;
    if cwd.is_absolute() {
        return Err(anyhow!(
            "Environment working directory '{raw}' must be relative to the repository root"
        ));
    }
    let resolved = repo.resolve_safe_path(raw)?;
    if repo.is_git_internal_path(&resolved) {
        return Err(anyhow!(
            "Environment working directory '{raw}' cannot target .git internals"
        ));
    }
    let rel = resolved
        .strip_prefix(&repo.root)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    Ok(rel)
}

/// Spawn `cmd` with null stdin and bounded concurrent stdout/stderr capture,
/// enforcing `timeout` and killing the child on timeout or drop.
pub(crate) async fn run_command_bounded(
    cmd: &mut Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<ExecOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().context("Failed to spawn environment command")?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Command stdout pipe unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Command stderr pipe unavailable"))?;

    let stdout_task = tokio::spawn(async move { read_bounded_stream(&mut stdout, max_output_bytes).await });
    let stderr_task = tokio::spawn(async move { read_bounded_stream(&mut stderr, max_output_bytes).await });

    let (exit_code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(res) => {
            let status = res.context("Failed waiting for environment command")?;
            (status.code(), false)
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            (None, true)
        }
    };

    let grace = Duration::from_millis(500);
    let (out_bytes, out_trunc) = match tokio::time::timeout(grace, stdout_task).await {
        Ok(Ok(Ok(pair))) => pair,
        _ => (Vec::new(), false),
    };
    let (err_bytes, err_trunc) = match tokio::time::timeout(grace, stderr_task).await {
        Ok(Ok(Ok(pair))) => pair,
        _ => (Vec::new(), false),
    };

    Ok(ExecOutput {
        exit_code,
        timed_out,
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
        truncated: out_trunc || err_trunc,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox.rs"]
mod tests;
