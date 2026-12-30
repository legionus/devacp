// SPDX-License-Identifier: GPL-2.0-or-later

//! Reproducible build and test environment configuration and lifecycle drivers.

pub(crate) mod inspect;
pub(crate) mod iso9660;
pub(crate) mod jobs;
pub(crate) mod podman;
pub(crate) mod qemu;
pub(crate) mod ssh;

use crate::io_util::{bytes_to_string_lossy, read_bounded_stream_to_log_cancellable};
use crate::lifecycle::{
    ContainerExit, DEFAULT_MAX_AUTO_RESTARTS, DEFAULT_RESTART_WINDOW, PodmanContainerWatcher,
    RestartBudget,
};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::validate::{
    validate_env_map, validate_host_bind_path, validate_identifier, validate_no_control_chars,
    validate_safe_token,
};
use anyhow::{Context, Result, anyhow};
use schemars::JsonSchema;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

/// Runtime lifecycle state of an active sandbox session.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SandboxLiveState {
    #[default]
    Idle = 0,
    Starting = 1,
    Active = 2,
    /// Startup failed (container/VM creation or prepare error). Persists until
    /// the next start attempt or shutdown so the status bar keeps showing the failure.
    Error = 3,
}

impl SandboxLiveState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Active => "active",
            Self::Error => "error",
        }
    }

    pub(crate) fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Starting,
            2 => Self::Active,
            3 => Self::Error,
            _ => Self::Idle,
        }
    }
}

/// Lock-free shared handle mirroring [`SandboxSession`] liveness so the TUI
/// can render status updates without contending on the session mutex.
#[derive(Clone, Debug)]
pub(crate) struct AtomicSandboxState(Arc<AtomicU8>);

impl AtomicSandboxState {
    pub(crate) fn new(initial: SandboxLiveState) -> Self {
        Self(Arc::new(AtomicU8::new(initial as u8)))
    }

    pub(crate) fn load(&self) -> SandboxLiveState {
        SandboxLiveState::from_u8(self.0.load(Ordering::Relaxed))
    }

    pub(crate) fn store(&self, state: SandboxLiveState) {
        self.0.store(state as u8, Ordering::Relaxed);
    }
}

/// Runtime-resolved `(os, arch)` metadata for an active sandbox session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SandboxPlatform {
    pub os: Option<String>,
    pub arch: Option<String>,
}

impl SandboxPlatform {
    pub(crate) fn from_config(cfg: &SandboxConfig) -> Self {
        Self {
            os: cfg.effective_os().map(str::to_string),
            arch: cfg.effective_arch().map(str::to_string),
        }
    }

    pub(crate) fn format_label(&self) -> Option<String> {
        format_platform(self.os.as_deref(), self.arch.as_deref())
    }
}

/// Shared handle mirroring a sandbox session's resolved `(os, arch)` so the
/// TUI and MCP tools can read updates discovered at startup without blocking
/// on the session mutex.
#[derive(Clone, Debug)]
pub(crate) struct SharedSandboxPlatform(Arc<std::sync::RwLock<SandboxPlatform>>);

impl SharedSandboxPlatform {
    pub(crate) fn new(initial: SandboxPlatform) -> Self {
        Self(Arc::new(std::sync::RwLock::new(initial)))
    }

    pub(crate) fn load(&self) -> SandboxPlatform {
        self.0.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub(crate) fn store(&self, next: SandboxPlatform) {
        if let Ok(mut g) = self.0.write() {
            *g = next;
        }
    }
}

/// Error payload emitted when an active sandbox fails to start asynchronously.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxStartError {
    pub name: String,
    pub message: String,
}

/// Shared handle to the currently active sandbox (hot-swapped via `Ctrl+S`).
/// Shared handle to the currently active sandbox (hot-swapped via `Ctrl+S`).
pub(crate) type SharedSandbox = Arc<tokio::sync::RwLock<Option<ActiveSandbox>>>;

/// Create a new [`SharedSandbox`] slot holding `initial`.
pub(crate) fn new_shared_sandbox(initial: Option<ActiveSandbox>) -> SharedSandbox {
    Arc::new(tokio::sync::RwLock::new(initial))
}

/// Bundle of an active sandbox session, its background job registry,
/// immutable metadata (`name`, `driver`, `allow_root`), and lock-free live state handle.
pub(crate) struct ActiveSandbox {
    pub name: String,
    pub driver: SandboxDriverKind,
    pub allow_root: bool,
    pub skills_dir: Option<PathBuf>,
    pub session: Arc<Mutex<SandboxSession>>,
    pub jobs: Arc<jobs::SandboxJobRegistry>,
    pub live_state: AtomicSandboxState,
    pub platform: SharedSandboxPlatform,
    start_task: Option<tokio::task::JoinHandle<()>>,
}

impl ActiveSandbox {
    pub(crate) fn new(
        name: String,
        config: Arc<SandboxConfig>,
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
        skills_dir: Option<PathBuf>,
    ) -> Self {
        let driver = config.driver;
        let allow_root = config.allow_root;
        let sess = SandboxSession::new(name.clone(), config, repo, refs, skills_dir.clone());
        let live_state = sess.state_handle();
        let platform = sess.platform_handle();
        Self {
            name,
            driver,
            allow_root,
            skills_dir,
            session: Arc::new(Mutex::new(sess)),
            jobs: Arc::new(jobs::SandboxJobRegistry::new()),
            live_state,
            platform,
            start_task: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_test_local(
        name: String,
        config: Arc<SandboxConfig>,
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
        skills_dir: Option<PathBuf>,
    ) -> Self {
        let driver = config.driver;
        let allow_root = config.allow_root;
        let sess =
            SandboxSession::new_test_local(name.clone(), config, repo, refs, skills_dir.clone());
        let live_state = sess.state_handle();
        let platform = sess.platform_handle();
        Self {
            name,
            driver,
            allow_root,
            skills_dir,
            session: Arc::new(Mutex::new(sess)),
            jobs: Arc::new(jobs::SandboxJobRegistry::new()),
            live_state,
            platform,
            start_task: None,
        }
    }

    /// Eagerly start the underlying sandbox in a background task so slow
    /// runtimes (e.g. VMs) warm up before the first `sandbox_exec` call.
    ///
    /// Also supervises unexpected container/VM exits in the background and
    /// proactively restarts owned sandboxes under a [`RestartBudget`].
    pub(crate) fn spawn_eager_start(&mut self, err_tx: Option<mpsc::Sender<SandboxStartError>>) {
        if let Some(prev) = self.start_task.take() {
            prev.abort();
        }
        self.live_state.store(SandboxLiveState::Starting);
        let session = Arc::clone(&self.session);
        let live_state = self.live_state.clone();
        let name = self.name.clone();
        let (exit_tx, mut exit_rx) = mpsc::channel::<()>(4);
        self.start_task = Some(tokio::spawn(async move {
            let start_res = {
                let mut guard = session.lock().await;
                guard.set_unexpected_exit_tx(Some(exit_tx));
                guard.start().await
            };
            if let Err(err) = start_res {
                live_state.store(SandboxLiveState::Error);
                if let Some(tx) = err_tx {
                    let _ = tx
                        .send(SandboxStartError {
                            name,
                            message: format!("{err:#}"),
                        })
                        .await;
                }
                return;
            }

            let mut budget = RestartBudget::new(DEFAULT_MAX_AUTO_RESTARTS, DEFAULT_RESTART_WINDOW);
            while exit_rx.recv().await.is_some() {
                let mut guard = session.lock().await;
                while exit_rx.try_recv().is_ok() {}
                if guard.is_running() {
                    live_state.store(SandboxLiveState::Active);
                    continue;
                }
                if !budget.allow_now() {
                    live_state.store(SandboxLiveState::Error);
                    if let Some(ref tx) = err_tx {
                        let _ = tx
                            .send(SandboxStartError {
                                name: name.clone(),
                                message: "Sandbox exited repeatedly; automatic restart paused. Retry manually or run a command to restart.".to_string(),
                            })
                            .await;
                    }
                    break;
                }
                tracing::warn!("Sandbox '{name}' exited unexpectedly; restarting in background...");
                live_state.store(SandboxLiveState::Starting);
                let restart_res = guard.start().await;
                while exit_rx.try_recv().is_ok() {}
                drop(guard);
                if let Err(err) = restart_res {
                    live_state.store(SandboxLiveState::Error);
                    if let Some(ref tx) = err_tx {
                        let _ = tx
                            .send(SandboxStartError {
                                name: name.clone(),
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                    break;
                }
            }
        }));
    }

    /// Abort any background startup/exec tasks and shut down the sandbox.
    pub(crate) async fn shutdown(mut self) {
        if let Some(task) = self.start_task.take() {
            task.abort();
            let _ = task.await;
        }
        self.jobs.abort_all().await;
        self.session.lock().await.shutdown().await;
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SandboxDriverKind {
    #[default]
    Podman,
    Ssh,
    Qemu,
}

impl SandboxDriverKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Ssh => "ssh",
            Self::Qemu => "qemu",
        }
    }
}

/// Execution identity for sandbox `prepare` steps, `sandbox_exec`, and interactive shells.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SandboxExecUser {
    User,
    Root,
}

impl SandboxExecUser {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Root => "root",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "root" => Ok(Self::Root),
            other => Err(anyhow!(
                "Invalid execution user '{other}': expected 'user' or 'root'"
            )),
        }
    }

    pub(crate) fn is_root(self) -> bool {
        matches!(self, Self::Root)
    }
}

/// Single `prepare <root|user> "<cmd>"` step executed inside a sandbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PrepareStep {
    pub user: SandboxExecUser,
    pub command: String,
}

impl PrepareStep {
    pub(crate) fn new(user: SandboxExecUser, command: impl Into<String>) -> Self {
        Self {
            user,
            command: command.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QemuAccel {
    #[default]
    Kvm,
    Hvf,
    Tcg,
}

impl QemuAccel {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Kvm => "kvm",
            Self::Hvf => "hvf",
            Self::Tcg => "tcg",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QemuShareBackend {
    VirtioFs,
    #[serde(rename = "9p")]
    Plan9,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SandboxMountMode {
    #[default]
    Rw,
    Ro,
}

impl SandboxMountMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SandboxCacheMount {
    pub host: PathBuf,
    pub container: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

/// Default per-step timeout for `sandbox_prepare` commands (`0` = no timeout).
pub(crate) const DEFAULT_PREPARE_TIMEOUT_SEC: u64 = 0;

fn default_commit_changes() -> bool {
    true
}

fn default_auto_pull() -> bool {
    true
}

fn default_prepare_timeout_sec() -> u64 {
    DEFAULT_PREPARE_TIMEOUT_SEC
}

/// Shell command used to run `sandbox_prepare` strings inside a sandbox.
/// Accepts either a command string (`"/bin/bash"` or `"/bin/bash -ec"`) or
/// an argv list (`["/bin/bash", "-euo", "pipefail", "-c"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxShell {
    pub program: String,
    pub args: Vec<String>,
}

impl SandboxShell {
    pub(crate) fn default_posix() -> Self {
        Self {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string()],
        }
    }

    pub(crate) fn parse_str(raw: &str) -> Result<Self> {
        let (program, args) = crate::config::parse_command_words(raw, "sandbox_shell")?;
        let mut shell = Self { program, args };
        if shell.args.is_empty() {
            shell.args.push("-c".to_string());
        }
        Ok(shell)
    }

    pub(crate) fn from_parts(mut parts: Vec<String>) -> Result<Self> {
        if parts.is_empty() {
            return Err(anyhow!("sandbox_shell cannot be empty"));
        }
        for part in &parts {
            validate_no_control_chars(part, "sandbox_shell")?;
        }
        let program = parts.remove(0);
        if program.trim().is_empty() {
            return Err(anyhow!("sandbox_shell program cannot be empty"));
        }
        if parts.is_empty() {
            parts.push("-c".to_string());
        }
        Ok(Self {
            program,
            args: parts,
        })
    }

    pub(crate) fn argv_for_command(&self, cmd: &str) -> Vec<String> {
        let mut argv = Vec::with_capacity(2 + self.args.len());
        argv.push(self.program.clone());
        argv.extend(self.args.iter().cloned());
        argv.push(cmd.to_string());
        argv
    }

    pub(crate) fn validate(&self, label: &str) -> Result<()> {
        if self.program.trim().is_empty() {
            return Err(anyhow!("{label} program cannot be empty"));
        }
        validate_no_control_chars(&self.program, label)?;
        for arg in &self.args {
            validate_no_control_chars(arg, label)?;
        }
        Ok(())
    }
}

impl Serialize for SandboxShell {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut parts = Vec::with_capacity(1 + self.args.len());
        parts.push(self.program.as_str());
        parts.extend(self.args.iter().map(String::as_str));
        parts.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SandboxShell {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct SandboxShellVisitor;

        impl<'de> Visitor<'de> for SandboxShellVisitor {
            type Value = SandboxShell;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a shell command string or non-empty list of arguments")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                SandboxShell::parse_str(v).map_err(de::Error::custom)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut parts = Vec::new();
                while let Some(elem) = seq.next_element::<String>()? {
                    parts.push(elem);
                }
                SandboxShell::from_parts(parts).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(SandboxShellVisitor)
    }
}

/// Validate `sandbox_prepare` step command strings. Multiline commands (`\n`, `\r`,
/// `\t`) are permitted while NUL and other ASCII/Unicode control characters are
/// rejected.
pub(crate) fn validate_prepare_commands(steps: &[PrepareStep], label: &str) -> Result<()> {
    for (idx, step) in steps.iter().enumerate() {
        let cmd = &step.command;
        if cmd.trim().is_empty() {
            return Err(anyhow!("{label}[{idx}] cannot be empty"));
        }
        if cmd
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(anyhow!(
                "{label}[{idx}] contains disallowed control characters"
            ));
        }
    }
    Ok(())
}

/// Canonical host architecture name using OCI/Go conventions (`x86_64` -> `amd64`,
/// `aarch64` -> `arm64`, etc.).
pub(crate) fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "riscv64" => "riscv64",
        "s390x" => "s390x",
        "arm" => "arm",
        "powerpc64" => {
            if cfg!(target_endian = "little") {
                "ppc64le"
            } else {
                "ppc64"
            }
        }
        other => other,
    }
}

/// Canonical host OS name using OCI/Go lowercase conventions (`macos` -> `darwin`).
pub(crate) fn host_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

fn validate_platform_token(raw: &str, label: &str) -> Result<String> {
    validate_no_control_chars(raw, label)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    if trimmed.starts_with('-') || trimmed.chars().any(char::is_whitespace) {
        return Err(anyhow!(
            "Invalid {label} '{trimmed}': must not start with '-' or contain whitespace"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut chars = lower.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !first_ok || !rest_ok {
        return Err(anyhow!(
            "Invalid {label} '{trimmed}': expected alphanumeric characters, '_', or '-'"
        ));
    }
    Ok(lower)
}

/// Normalize a sandbox architecture string to canonical OCI/Go naming.
pub(crate) fn normalize_sandbox_arch(raw: &str) -> Result<String> {
    let lower = validate_platform_token(raw, "sandbox arch")?;
    let canonical = match lower.as_str() {
        "x86_64" | "x64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        "i386" | "i686" | "x86" | "386" => "386",
        "riscv64" | "riscv64gc" => "riscv64",
        "ppc64le" | "powerpc64le" => "ppc64le",
        "s390x" => "s390x",
        "armv7l" | "armv7" | "arm" => "arm",
        other => return Ok(other.to_string()),
    };
    Ok(canonical.to_string())
}

/// Normalize a sandbox OS string to canonical lowercase OCI/Go naming.
pub(crate) fn normalize_sandbox_os(raw: &str) -> Result<String> {
    let lower = validate_platform_token(raw, "sandbox os")?;
    let canonical = match lower.as_str() {
        "macos" | "darwin" => "darwin",
        other => return Ok(other.to_string()),
    };
    Ok(canonical.to_string())
}

/// Format an optional `(os, arch)` pair as `os/arch`, `os`, `arch`, or `None`.
pub(crate) fn format_platform(os: Option<&str>, arch: Option<&str>) -> Option<String> {
    match (os, arch) {
        (Some(o), Some(a)) => Some(format!("{o}/{a}")),
        (Some(o), None) => Some(o.to_string()),
        (None, Some(a)) => Some(a.to_string()),
        (None, None) => None,
    }
}

/// Inspect `repo.root/.git` without following symlinks so Podman and QEMU
/// sandboxes reject symlinked `.git` entries consistently.
pub(crate) fn inspect_repo_dot_git(
    repo: &RepoContext,
) -> Result<Option<(PathBuf, std::fs::Metadata)>> {
    let dot_git = repo.root.join(".git");
    let meta = match std::fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(anyhow!(
                "Failed to inspect repository .git '{}': {e}",
                dot_git.display()
            ));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(anyhow!(
            "Refusing to mount symlinked '.git' ('{}')",
            dot_git.display()
        ));
    }
    Ok(Some((dot_git, meta)))
}

/// Protection mode for the repository's `.git` metadata inside owned Podman
/// and QEMU sandboxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SandboxGitProtection {
    /// Leave `.git` mounted with the same mode as `/work`.
    #[default]
    Off,
    /// Overlay `.git` read-only over `/work/.git` when `/work` is `rw`.
    Ro,
    /// Mask `/work/.git` with an empty read-only tmpfs (or `/dev/null` for a
    /// linked worktree `.git` file).
    Mask,
}

impl SandboxGitProtection {
    pub(crate) fn parse_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Ok(Self::Off),
            "ro" | "readonly" | "read_only" => Ok(Self::Ro),
            "mask" | "hide" => Ok(Self::Mask),
            other => Err(anyhow!(
                "Invalid protect_git '{other}': expected 'off', 'ro', or 'mask'"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SandboxConfig {
    #[serde(default)]
    pub description: Option<String>,
    pub driver: SandboxDriverKind,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub container: Option<String>,
    #[serde(default)]
    pub mount: SandboxMountMode,
    #[serde(default)]
    pub protect_git: Option<SandboxGitProtection>,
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
    #[serde(default)]
    pub sandbox_prepare: Vec<PrepareStep>,
    #[serde(default)]
    pub sandbox_shell: Option<SandboxShell>,
    #[serde(default = "default_commit_changes")]
    pub commit_changes: bool,
    #[serde(default = "default_auto_pull")]
    pub auto_pull: bool,
    #[serde(default = "default_prepare_timeout_sec")]
    pub prepare_timeout_sec: u64,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub image_sha256: Option<String>,
    #[serde(default)]
    pub memory_mb: Option<u32>,
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default)]
    pub disk_size_gb: Option<u32>,
    #[serde(default)]
    pub accel: Option<QemuAccel>,
    #[serde(default)]
    pub share_backend: Option<QemuShareBackend>,
    #[serde(default)]
    pub allow_root: bool,
    #[serde(default)]
    pub virtiofsd_bin: Option<PathBuf>,
    #[serde(default)]
    pub qemu_bin: Option<PathBuf>,
    #[serde(default)]
    pub firmware: Option<PathBuf>,
    #[serde(default)]
    pub ssh_user: Option<String>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            description: None,
            driver: SandboxDriverKind::Podman,
            os: None,
            arch: None,
            image: None,
            container: None,
            mount: SandboxMountMode::Rw,
            protect_git: None,
            build_dir: None,
            cache_dirs: Vec::new(),
            network: None,
            host: None,
            workdir: None,
            env: HashMap::new(),
            sandbox_prepare: Vec::new(),
            sandbox_shell: None,
            commit_changes: default_commit_changes(),
            auto_pull: default_auto_pull(),
            prepare_timeout_sec: default_prepare_timeout_sec(),
            image_url: None,
            image_sha256: None,
            memory_mb: None,
            cpus: None,
            disk_size_gb: None,
            accel: None,
            share_backend: None,
            allow_root: false,
            virtiofsd_bin: None,
            qemu_bin: None,
            firmware: None,
            ssh_user: None,
        }
    }
}

impl SandboxConfig {
    /// Optional per-step timeout for `sandbox_prepare` commands (`None` when `0`).
    pub(crate) fn prepare_step_timeout(&self) -> Option<Duration> {
        (self.prepare_timeout_sec > 0).then(|| Duration::from_secs(self.prepare_timeout_sec))
    }

    /// Finite timeout for non-prepare infrastructure waits (image pulls, VM boot),
    /// clamping `prepare_timeout_sec` when set or falling back to `default_secs`.
    pub(crate) fn bounded_infra_timeout(&self, min: u64, max: u64, default_secs: u64) -> Duration {
        let secs = if self.prepare_timeout_sec > 0 {
            self.prepare_timeout_sec.clamp(min, max)
        } else {
            default_secs
        };
        Duration::from_secs(secs)
    }

    /// Effective OS of the sandbox, falling back to `"linux"` for `qemu`.
    pub(crate) fn effective_os(&self) -> Option<&str> {
        if let Some(os) = self.os.as_deref() {
            return Some(os);
        }
        match self.driver {
            SandboxDriverKind::Qemu => Some("linux"),
            SandboxDriverKind::Podman | SandboxDriverKind::Ssh => None,
        }
    }

    /// Effective architecture of the sandbox, falling back to host arch for
    /// `qemu`.
    pub(crate) fn effective_arch(&self) -> Option<&str> {
        if let Some(arch) = self.arch.as_deref() {
            return Some(arch);
        }
        match self.driver {
            SandboxDriverKind::Qemu => Some(host_arch()),
            SandboxDriverKind::Podman | SandboxDriverKind::Ssh => None,
        }
    }

    /// Formatted effective platform (`os/arch`, `os`, or `arch`).
    pub(crate) fn effective_platform(&self) -> Option<String> {
        format_platform(self.effective_os(), self.effective_arch())
    }

    /// Effective `.git` protection mode: defaults to `Ro` for owned Podman
    /// (`driver == Podman && container.is_none()`) and QEMU sandboxes, and
    /// `Off` otherwise.
    pub(crate) fn effective_protect_git(&self) -> SandboxGitProtection {
        match self.protect_git {
            Some(mode) => mode,
            None if (self.driver == SandboxDriverKind::Podman && self.container.is_none())
                || self.driver == SandboxDriverKind::Qemu =>
            {
                SandboxGitProtection::Ro
            }
            None => SandboxGitProtection::Off,
        }
    }

    /// Shell used to run `sandbox_prepare` commands (`["/bin/sh", "-c"]` by default).
    pub(crate) fn effective_shell(&self) -> SandboxShell {
        self.sandbox_shell
            .clone()
            .unwrap_or_else(SandboxShell::default_posix)
    }

    /// Return a copy of this sandbox layered with project-level `sandbox_prepare`
    /// commands (appended after the preset's commands) and optional overrides.
    pub(crate) fn with_prepare_overrides(
        &self,
        name: &str,
        extra_prepare: &[PrepareStep],
        shell: Option<&SandboxShell>,
        commit_changes: Option<bool>,
        prepare_timeout_sec: Option<u64>,
    ) -> Result<Self> {
        let mut merged = self.clone();
        if !extra_prepare.is_empty() {
            merged.sandbox_prepare.extend(extra_prepare.iter().cloned());
        }
        if let Some(sh) = shell {
            merged.sandbox_shell = Some(sh.clone());
        }
        if let Some(cc) = commit_changes {
            merged.commit_changes = cc;
        }
        if let Some(timeout) = prepare_timeout_sec {
            merged.prepare_timeout_sec = timeout;
        }
        merged.validate(name)?;
        Ok(merged)
    }

    fn has_qemu_only_fields(&self) -> bool {
        self.image_url.is_some()
            || self.image_sha256.is_some()
            || self.memory_mb.is_some()
            || self.cpus.is_some()
            || self.disk_size_gb.is_some()
            || self.accel.is_some()
            || self.share_backend.is_some()
            || self.virtiofsd_bin.is_some()
            || self.qemu_bin.is_some()
            || self.firmware.is_some()
            || self.ssh_user.is_some()
    }

    fn validate_build_and_cache(&self, name: &str) -> Result<()> {
        if let Some(build_dir) = self.build_dir.as_ref() {
            validate_host_bind_path(build_dir, &format!("build_dir of environment '{name}'"))?;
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
        Ok(())
    }

    /// Validate environment configuration and ensure driver-specific invariants hold.
    pub(crate) fn validate(&self, name: &str) -> Result<()> {
        validate_identifier(name, "Environment name")?;
        validate_env_map(&self.env, &format!("environment '{name}'"))?;
        if let Some(os) = self.os.as_deref() {
            normalize_sandbox_os(os)
                .map_err(|e| anyhow!("Invalid os of environment '{name}': {e}"))?;
        }
        if let Some(arch) = self.arch.as_deref() {
            normalize_sandbox_arch(arch)
                .map_err(|e| anyhow!("Invalid arch of environment '{name}': {e}"))?;
        }
        if let Some(shell) = self.sandbox_shell.as_ref() {
            shell.validate(&format!("sandbox_shell of environment '{name}'"))?;
        }
        validate_prepare_commands(
            &self.sandbox_prepare,
            &format!("sandbox_prepare of environment '{name}'"),
        )?;

        match self.driver {
            SandboxDriverKind::Podman => {
                if self.host.is_some() || self.workdir.is_some() || self.has_qemu_only_fields() {
                    return Err(anyhow!(
                        "Podman environment '{name}' cannot set SSH or QEMU fields"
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
                        if self
                            .protect_git
                            .is_some_and(|m| m != SandboxGitProtection::Off)
                        {
                            return Err(anyhow!(
                                "Podman environment '{name}' cannot set 'protect_git' with external 'container'"
                            ));
                        }
                    }
                }
                if let Some(net) = self.network.as_deref() {
                    validate_safe_token(net, &format!("network of environment '{name}'"))?;
                }
                self.validate_build_and_cache(name)?;
            }
            SandboxDriverKind::Qemu => {
                if self.container.is_some() || self.host.is_some() || self.workdir.is_some() {
                    return Err(anyhow!(
                        "QEMU environment '{name}' cannot set 'container', 'host', or 'workdir'"
                    ));
                }
                if self.image.is_none() && self.image_url.is_none() {
                    return Err(anyhow!(
                        "QEMU environment '{name}' must specify 'image', 'image_url', or both"
                    ));
                }
                if let Some(img) = self.image.as_deref() {
                    if img.trim().is_empty() {
                        return Err(anyhow!("image of environment '{name}' cannot be empty"));
                    }
                    validate_no_control_chars(img, &format!("image of environment '{name}'"))?;
                }
                if let Some(url) = self.image_url.as_deref() {
                    validate_no_control_chars(url, &format!("image_url of environment '{name}'"))?;
                    if url.chars().any(char::is_whitespace)
                        || (!url.starts_with("https://") && !url.starts_with("http://"))
                    {
                        return Err(anyhow!(
                            "Invalid image_url of environment '{name}': must be an http:// or https:// URL without whitespace"
                        ));
                    }
                }
                if let Some(sha) = self.image_sha256.as_deref()
                    && (sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Err(anyhow!(
                        "Invalid image_sha256 of environment '{name}': expected 64 hexadecimal characters"
                    ));
                }
                if let Some(net) = self.network.as_deref()
                    && !matches!(net, "none" | "user")
                {
                    return Err(anyhow!(
                        "Invalid network '{net}' of QEMU environment '{name}': expected 'none' or 'user'"
                    ));
                }
                if let Some(mem) = self.memory_mb
                    && !(256..=1_048_576).contains(&mem)
                {
                    return Err(anyhow!(
                        "Invalid memory_mb ({mem}) of QEMU environment '{name}': expected 256..=1048576"
                    ));
                }
                if let Some(cpus) = self.cpus
                    && !(1..=256).contains(&cpus)
                {
                    return Err(anyhow!(
                        "Invalid cpus ({cpus}) of QEMU environment '{name}': expected 1..=256"
                    ));
                }
                if let Some(gb) = self.disk_size_gb
                    && !(1..=2048).contains(&gb)
                {
                    return Err(anyhow!(
                        "Invalid disk_size_gb ({gb}) of QEMU environment '{name}': expected 1..=2048"
                    ));
                }
                for (path_opt, label) in [
                    (self.virtiofsd_bin.as_ref(), "virtiofsd_bin"),
                    (self.qemu_bin.as_ref(), "qemu_bin"),
                    (self.firmware.as_ref(), "firmware"),
                ] {
                    if let Some(p) = path_opt {
                        let s = p.to_str().ok_or_else(|| {
                            anyhow!("{label} of environment '{name}' must be valid UTF-8")
                        })?;
                        if s.trim().is_empty() {
                            return Err(anyhow!("{label} of environment '{name}' cannot be empty"));
                        }
                        validate_no_control_chars(s, &format!("{label} of environment '{name}'"))?;
                    }
                }
                let guest_os = qemu::QemuGuestOs::from_config(self)
                    .map_err(|e| anyhow!("QEMU environment '{name}': {e}"))?;
                guest_os
                    .effective_share_backend(self.share_backend)
                    .map_err(|e| anyhow!("QEMU environment '{name}': {e}"))?;
                if let Some(arch) = self.effective_arch() {
                    if self.qemu_bin.is_none() && qemu::QemuArch::parse(arch).is_none() {
                        return Err(anyhow!(
                            "Unsupported QEMU arch '{arch}' for environment '{name}': expected 'amd64', 'arm64', or 'riscv64' (or set qemu_bin)"
                        ));
                    }
                    if let Some(parsed_arch) = qemu::QemuArch::parse(arch) {
                        parsed_arch
                            .effective_accel(self.accel)
                            .map_err(|e| anyhow!("QEMU environment '{name}': {e}"))?;
                    }
                }
                if let Some(user) = self.ssh_user.as_deref() {
                    validate_identifier(user, &format!("ssh_user of environment '{name}'"))?;
                    if user == "root" {
                        return Err(anyhow!(
                            "ssh_user of environment '{name}' cannot be 'root'; root access is managed separately"
                        ));
                    }
                }
                self.validate_build_and_cache(name)?;
            }
            SandboxDriverKind::Ssh => {
                if self
                    .protect_git
                    .is_some_and(|m| m != SandboxGitProtection::Off)
                {
                    return Err(anyhow!(
                        "Option 'protect_git' is only supported on owned Podman and QEMU sandboxes (environment '{name}')"
                    ));
                }
                if self.image.is_some()
                    || self.container.is_some()
                    || self.build_dir.is_some()
                    || !self.cache_dirs.is_empty()
                    || self.network.is_some()
                    || self.allow_root
                    || self.has_qemu_only_fields()
                {
                    return Err(anyhow!(
                        "SSH environment '{name}' cannot set Podman, QEMU, or allow_root fields"
                    ));
                }
                if self.sandbox_prepare.iter().any(|s| s.user.is_root()) {
                    return Err(anyhow!(
                        "SSH environment '{name}' does not support 'prepare root' steps"
                    ));
                }
                let host = self
                    .host
                    .as_deref()
                    .ok_or_else(|| anyhow!("SSH environment '{name}' must specify 'host'"))?;
                validate_safe_token(host, &format!("host of environment '{name}'"))?;
                if let Some(wd) = self.workdir.as_deref() {
                    if wd.trim().is_empty() {
                        return Err(anyhow!(
                            "SSH workdir of environment '{name}' cannot be empty"
                        ));
                    }
                    validate_no_control_chars(wd, &format!("workdir of environment '{name}'"))?;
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
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(anyhow!("{label} ('{raw}') must not contain '..'"));
    }
    Ok(())
}

/// Compute the effective host `build_dir` for `repo`, isolating linked git
/// worktrees under `<build_dir>/<worktree_slug>` so parallel patchsets do not
/// share or overwrite build artifacts.
pub(crate) fn resolve_effective_build_dir(
    cfg: &SandboxConfig,
    repo: &RepoContext,
) -> Option<PathBuf> {
    cfg.build_dir.as_ref().map(|base| {
        if repo.is_worktree {
            base.join(repo.worktree_slug())
        } else {
            base.clone()
        }
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ExecRequest<'a> {
    pub argv: &'a [String],
    pub rel_cwd: Option<&'a Path>,
    pub run_as: SandboxExecUser,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

enum SandboxState {
    Idle,
    PodmanRunning { container_name: String, owned: bool },
    QemuRunning(Box<qemu::QemuInstance>),
    Ready,
}

pub(crate) struct SandboxSession {
    name: String,
    config: Arc<SandboxConfig>,
    repo: Arc<RepoContext>,
    refs: Arc<RefRepoRegistry>,
    skills_dir: Option<PathBuf>,
    state: SandboxState,
    /// Lock-free mirror of session liveness so the TUI can read it while a
    /// `sandbox_exec` call holds the session mutex.
    live_state: AtomicSandboxState,
    /// Shared resolved `(os, arch)` updated after runtime inspection (Podman).
    platform: SharedSandboxPlatform,
    /// Liveness watcher for the currently running Podman container, if any.
    watcher: Option<PodmanContainerWatcher>,
    /// Observer forwarding unexpected container exits to `live_state` and
    /// optional proactive-restart supervisor.
    watcher_task: Option<tokio::task::JoinHandle<()>>,
    /// Channel notified when an owned container/VM exits unexpectedly (only set
    /// when eager supervision is active in edit mode).
    unexpected_exit_tx: Option<mpsc::Sender<()>>,
    /// Live `runtime.json` guard for Podman / SSH sandboxes.
    runtime_guard: Option<inspect::RuntimeInfoGuard>,
    /// Test-only flag routing `exec`/`start` to a bounded host helper without
    /// exposing a local driver in production builds.
    #[cfg(test)]
    test_local_exec: bool,
}

impl SandboxSession {
    pub(crate) fn new(
        name: String,
        config: Arc<SandboxConfig>,
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
        skills_dir: Option<PathBuf>,
    ) -> Self {
        let platform = SharedSandboxPlatform::new(SandboxPlatform::from_config(&config));
        Self {
            name,
            config,
            repo,
            refs,
            skills_dir,
            state: SandboxState::Idle,
            live_state: AtomicSandboxState::new(SandboxLiveState::Idle),
            platform,
            watcher: None,
            watcher_task: None,
            unexpected_exit_tx: None,
            runtime_guard: None,
            #[cfg(test)]
            test_local_exec: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_test_local(
        name: String,
        config: Arc<SandboxConfig>,
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
        skills_dir: Option<PathBuf>,
    ) -> Self {
        let mut sess = Self::new(name, config, repo, refs, skills_dir);
        sess.test_local_exec = true;
        sess
    }

    pub(crate) fn set_unexpected_exit_tx(&mut self, tx: Option<mpsc::Sender<()>>) {
        self.unexpected_exit_tx = tx;
    }

    pub(crate) fn platform_handle(&self) -> SharedSandboxPlatform {
        self.platform.clone()
    }

    fn merge_inspected_platform(&self, inspected: (Option<String>, Option<String>)) {
        let mut next = self.platform.load();
        let (img_os, img_arch) = inspected;
        if let Some(os) = img_os {
            next.os = Some(os);
        }
        if let Some(arch) = img_arch {
            next.arch = Some(arch);
        }
        self.platform.store(next);
    }

    fn publish_runtime(&mut self, phase: &str, endpoint: inspect::SandboxEndpoint) {
        let Ok(state_dir) = inspect::ensure_sandbox_state_dir(&self.name) else {
            return;
        };
        let info = inspect::SandboxRuntimeInfo {
            name: self.name.clone(),
            pid: std::process::id(),
            phase: phase.to_string(),
            repo_root: self.repo.root.clone(),
            state_dir,
            endpoint,
        };
        if let Ok(guard) = inspect::RuntimeInfoGuard::register(&info) {
            self.runtime_guard = Some(guard);
        }
    }

    /// Shared handle reflecting whether the sandbox is idle, starting, or active.
    pub(crate) fn state_handle(&self) -> AtomicSandboxState {
        self.live_state.clone()
    }

    /// Ensure the underlying sandbox runtime is started.
    pub(crate) async fn start(&mut self) -> Result<()> {
        self.ensure_started().await
    }

    #[cfg(test)]
    pub(crate) fn podman_container_name(&self) -> Option<&str> {
        match &self.state {
            SandboxState::PodmanRunning { container_name, .. } => Some(container_name.as_str()),
            _ => None,
        }
    }

    /// Execute a command inside the configured environment, lazily starting it if needed.
    pub(crate) async fn exec(&mut self, req: ExecRequest<'_>) -> Result<ExecOutput> {
        if req.argv.first().is_none_or(|arg| arg.trim().is_empty()) {
            return Err(anyhow!("Command argv cannot be empty"));
        }
        for arg in req.argv {
            validate_no_control_chars(arg, "command argument")?;
        }

        if req.run_as.is_root() {
            match self.config.driver {
                SandboxDriverKind::Ssh => {
                    return Err(anyhow!(
                        "SSH sandbox '{}' does not support running commands as root",
                        self.name
                    ));
                }
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu if !self.config.allow_root => {
                    return Err(anyhow!(
                        "Sandbox '{}' does not allow root execution (set allow_root = true)",
                        self.name
                    ));
                }
                SandboxDriverKind::Podman | SandboxDriverKind::Qemu => {}
            }
        }

        let rel_cwd = match req.rel_cwd {
            Some(cwd) => Some(validate_rel_cwd(&self.repo, cwd)?),
            None => None,
        };

        self.ensure_started().await?;

        #[cfg(test)]
        if self.test_local_exec {
            return exec_test_local(&self.config, &self.repo, rel_cwd.as_deref(), req).await;
        }

        match (&self.config.driver, &self.state) {
            (
                SandboxDriverKind::Podman,
                SandboxState::PodmanRunning {
                    container_name,
                    owned,
                },
            ) => {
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
                let out =
                    podman::exec(&container_name, &self.config, rel_cwd.as_deref(), req).await?;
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
                    // Clear state before removing the container so the exit
                    // watcher does not fire a spurious unexpected-exit event.
                    self.mark_dead();
                    // `podman rm -f` kills leftover processes from the failed
                    // command and is a no-op when the container is already gone.
                    podman::stop_container(&container_name).await;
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
                    return podman::exec(container_name, &self.config, rel_cwd.as_deref(), req)
                        .await;
                }
                Ok(out)
            }
            (SandboxDriverKind::Ssh, _) => ssh::exec(&self.config, rel_cwd.as_deref(), req).await,
            (SandboxDriverKind::Qemu, SandboxState::QemuRunning(_)) => {
                let (out, needs_recreate) = {
                    let SandboxState::QemuRunning(inst) = &mut self.state else {
                        return Err(anyhow!(
                            "QEMU environment '{}' failed to enter running state",
                            self.name
                        ));
                    };
                    let out = inst.exec(&self.config, rel_cwd.as_deref(), req).await?;
                    let needs_recreate = out.timed_out || !inst.is_alive();
                    (out, needs_recreate)
                };
                if needs_recreate {
                    self.shutdown().await;
                    self.ensure_started().await?;
                    if out.timed_out {
                        return Ok(out);
                    }
                    let SandboxState::QemuRunning(inst) = &self.state else {
                        return Err(anyhow!(
                            "QEMU environment '{}' failed to re-enter running state",
                            self.name
                        ));
                    };
                    return inst.exec(&self.config, rel_cwd.as_deref(), req).await;
                }
                Ok(out)
            }
            (SandboxDriverKind::Qemu, _) => Err(anyhow!(
                "QEMU environment '{}' failed to enter running state",
                self.name
            )),
            (SandboxDriverKind::Podman, _) => Err(anyhow!(
                "Podman environment '{}' failed to enter running state",
                self.name
            )),
        }
    }

    /// Stop and clean up any owned container or QEMU VM started by this session.
    pub(crate) async fn shutdown(&mut self) {
        self.runtime_guard = None;
        let prev = std::mem::replace(&mut self.state, SandboxState::Idle);
        self.live_state.store(SandboxLiveState::Idle);
        if let Some(task) = self.watcher_task.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(mut watcher) = self.watcher.take() {
            watcher.cancel().await;
        }
        match prev {
            SandboxState::PodmanRunning {
                container_name,
                owned: true,
            } => {
                podman::stop_container(&container_name).await;
            }
            SandboxState::QemuRunning(mut inst) => {
                inst.shutdown().await;
            }
            _ => {}
        }
    }

    /// Clean up orphaned processes in an owned Podman container or QEMU VM
    /// after a running job is cancelled, then recreate a fresh instance so
    /// subsequent commands see a clean environment. No-op for host, SSH, or
    /// external containers.
    pub(crate) async fn reset_after_cancel(&mut self) {
        if matches!(
            self.state,
            SandboxState::PodmanRunning { owned: true, .. } | SandboxState::QemuRunning(_)
        ) {
            self.shutdown().await;
            let _ = self.ensure_started().await;
        }
    }

    async fn run_prepare_commands(&self, container_name: Option<&str>) -> Result<()> {
        if self.config.sandbox_prepare.is_empty() {
            return Ok(());
        }
        let shell = self.config.effective_shell();
        let timeout = self.config.prepare_step_timeout();
        let prepare_log = inspect::ensure_sandbox_state_dir(&self.name)
            .map(|dir| inspect::sandbox_prepare_log(&dir))
            .ok();
        if let Some(ref path) = prepare_log {
            let _ = inspect::reset_log_file(path);
        }
        let total_steps = self.config.sandbox_prepare.len();
        for (idx, step) in self.config.sandbox_prepare.iter().enumerate() {
            if let Some(ref path) = prepare_log {
                inspect::append_log_header(
                    path,
                    &format!(
                        "=== [step {}/{} {}] {} ===",
                        idx + 1,
                        total_steps,
                        step.user.as_str(),
                        step.command
                    ),
                );
            }
            let argv = shell.argv_for_command(&step.command);
            let opts = CommandRunOptions {
                timeout,
                max_output_bytes: 64 * 1024,
                log_file: prepare_log.as_deref(),
            };
            let out = match (self.config.driver, container_name) {
                (SandboxDriverKind::Podman, Some(cname)) => {
                    podman::exec_prepare(cname, &self.config, step.user, &argv, opts).await?
                }
                (SandboxDriverKind::Ssh, _) => {
                    if step.user.is_root() {
                        return Err(anyhow!(
                            "SSH sandbox '{}' does not support 'prepare root' steps",
                            self.name
                        ));
                    }
                    ssh::exec_prepare(&self.config, &argv, opts).await?
                }
                (SandboxDriverKind::Qemu, _) => {
                    return Err(anyhow!(
                        "QEMU prepare commands are handled during session startup for '{}'",
                        self.name
                    ));
                }
                (SandboxDriverKind::Podman, None) => {
                    return Err(anyhow!(
                        "Missing container name while preparing Podman sandbox '{}'",
                        self.name
                    ));
                }
            };
            if out.timed_out {
                return Err(anyhow!(
                    "sandbox_prepare step {} in '{}' timed out after {}s",
                    idx + 1,
                    self.name,
                    timeout.map_or(0, |d| d.as_secs())
                ));
            }
            if out.exit_code != Some(0) {
                let code = format_exit_code(out.exit_code);
                let log_hint = prepare_log
                    .as_ref()
                    .map(|p| format!(", log: {}", p.display()))
                    .unwrap_or_default();
                return Err(anyhow!(
                    "{}",
                    format_command_failure(
                        &format!(
                            "sandbox_prepare step {} in '{}' failed (exit {code}{log_hint})",
                            idx + 1,
                            self.name
                        ),
                        &out
                    )
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn is_running(&self) -> bool {
        match &self.state {
            SandboxState::Ready => true,
            SandboxState::PodmanRunning { .. } => !self
                .watcher
                .as_ref()
                .is_some_and(PodmanContainerWatcher::is_stopped),
            SandboxState::QemuRunning(inst) => inst.is_alive(),
            SandboxState::Idle => false,
        }
    }

    async fn ensure_started(&mut self) -> Result<()> {
        // A dead container (watcher already observed stop) must be recreated
        // transparently (or cleared for external containers) instead of failing
        // every exec with podman exit 125.
        if let SandboxState::PodmanRunning { .. } = &self.state {
            if self
                .watcher
                .as_ref()
                .is_some_and(PodmanContainerWatcher::is_stopped)
            {
                self.mark_dead();
            } else {
                self.live_state.store(SandboxLiveState::Active);
                return Ok(());
            }
        }
        let qemu_alive = if let SandboxState::QemuRunning(inst) = &self.state {
            Some(inst.is_alive())
        } else {
            None
        };
        match qemu_alive {
            Some(true) => {
                self.live_state.store(SandboxLiveState::Active);
                return Ok(());
            }
            Some(false) => self.shutdown().await,
            None => {}
        }
        if !matches!(self.state, SandboxState::Idle) {
            self.live_state.store(SandboxLiveState::Active);
            return Ok(());
        }

        #[cfg(test)]
        if self.test_local_exec {
            self.state = SandboxState::Ready;
            self.live_state.store(SandboxLiveState::Active);
            return Ok(());
        }

        match self.config.driver {
            SandboxDriverKind::Ssh => {
                if let Some(host) = self.config.host.clone() {
                    self.publish_runtime(
                        "running",
                        inspect::SandboxEndpoint::Ssh {
                            host,
                            workdir: self.config.workdir.clone(),
                        },
                    );
                }
                if !self.config.sandbox_prepare.is_empty() {
                    self.live_state.store(SandboxLiveState::Starting);
                    if let Err(err) = self.run_prepare_commands(None).await {
                        self.runtime_guard = None;
                        self.live_state.store(SandboxLiveState::Error);
                        return Err(err);
                    }
                }
                self.state = SandboxState::Ready;
                self.live_state.store(SandboxLiveState::Active);
            }
            SandboxDriverKind::Qemu => {
                self.live_state.store(SandboxLiveState::Starting);
                let mut inst = match qemu::QemuInstance::start_session(
                    &self.name,
                    &self.config,
                    &self.repo,
                    &self.refs,
                    self.skills_dir.as_deref(),
                )
                .await
                {
                    Ok(inst) => inst,
                    Err(err) => {
                        self.live_state.store(SandboxLiveState::Error);
                        return Err(err);
                    }
                };
                if !self.config.commit_changes
                    && !self.config.sandbox_prepare.is_empty()
                    && let Err(err) = inst.run_prepare_steps(&self.name, &self.config, true).await
                {
                    inst.shutdown().await;
                    self.live_state.store(SandboxLiveState::Error);
                    return Err(err);
                }
                inst.attach_exit_observer(self.live_state.clone(), self.unexpected_exit_tx.clone());
                self.state = SandboxState::QemuRunning(Box::new(inst));
                self.live_state.store(SandboxLiveState::Active);
            }
            SandboxDriverKind::Podman => {
                if let Some(existing) = self.config.container.clone() {
                    if !self.config.sandbox_prepare.is_empty() {
                        self.live_state.store(SandboxLiveState::Starting);
                        if !podman::container_running(&existing).await {
                            self.live_state.store(SandboxLiveState::Error);
                            return Err(anyhow!(
                                "Podman container '{existing}' for environment '{}' is not running",
                                self.name
                            ));
                        }
                        if let Err(err) = self.run_prepare_commands(Some(&existing)).await {
                            self.live_state.store(SandboxLiveState::Error);
                            return Err(err);
                        }
                    }
                    self.state = SandboxState::PodmanRunning {
                        container_name: existing.clone(),
                        owned: false,
                    };
                    self.publish_runtime(
                        "running",
                        inspect::SandboxEndpoint::Podman {
                            container_name: existing.clone(),
                            workdir: "/work".to_string(),
                        },
                    );
                    if let Ok(inspected) = podman::inspect_container_platform(&existing).await {
                        self.merge_inspected_platform(inspected);
                    }
                    // Observe external containers for live status bar accuracy
                    // only — never notify proactive restart.
                    let _ = self.spawn_watcher(&existing, false);
                    self.live_state.store(SandboxLiveState::Active);
                } else {
                    self.live_state.store(SandboxLiveState::Starting);
                    let image_override =
                        if !self.config.sandbox_prepare.is_empty() && self.config.commit_changes {
                            match podman::ensure_prepared_image(&self.name, &self.config).await {
                                Ok(tag) => Some(tag),
                                Err(err) => {
                                    self.live_state.store(SandboxLiveState::Error);
                                    return Err(err);
                                }
                            }
                        } else {
                            None
                        };
                    let container_name = format!("devacp-sandbox-{}", Uuid::new_v4());
                    if let Err(err) = podman::start_container(
                        &container_name,
                        &self.config,
                        &self.repo,
                        &self.refs,
                        self.skills_dir.as_deref(),
                        image_override.as_deref(),
                    )
                    .await
                    {
                        self.live_state.store(SandboxLiveState::Error);
                        return Err(err);
                    }
                    // Record ownership immediately so aborting/dropping startup
                    // during inspect or prepare still removes the container.
                    self.state = SandboxState::PodmanRunning {
                        container_name: container_name.clone(),
                        owned: true,
                    };
                    self.publish_runtime(
                        "running",
                        inspect::SandboxEndpoint::Podman {
                            container_name: container_name.clone(),
                            workdir: "/work".to_string(),
                        },
                    );
                    if let Some(started_img) =
                        image_override.as_deref().or(self.config.image.as_deref())
                        && let Ok(inspected) = podman::inspect_image_platform(started_img).await
                    {
                        self.merge_inspected_platform(inspected);
                    }
                    if image_override.is_none()
                        && let Err(err) = self.run_prepare_commands(Some(&container_name)).await
                    {
                        self.mark_dead();
                        podman::stop_container(&container_name).await;
                        self.live_state.store(SandboxLiveState::Error);
                        return Err(err);
                    }
                    let live = if self.spawn_watcher(&container_name, true) {
                        SandboxLiveState::Active
                    } else {
                        SandboxLiveState::Idle
                    };
                    self.live_state.store(live);
                }
            }
        }
        Ok(())
    }

    /// Spawn the detached `podman wait` watcher for a container.
    /// Returns `true` when the waiter spawned cleanly.
    fn spawn_watcher(&mut self, container_name: &str, owned: bool) -> bool {
        if let Some(prev_task) = self.watcher_task.take() {
            prev_task.abort();
        }
        let watcher = match PodmanContainerWatcher::spawn(container_name.to_string()) {
            Ok(watcher) => watcher,
            Err(err) => {
                tracing::warn!(
                    "Failed to spawn Podman container waiter for '{container_name}': {err:#}"
                );
                return false;
            }
        };
        let mut rx = watcher.subscribe();
        let live_state = self.live_state.clone();
        let notify_tx = owned.then(|| self.unexpected_exit_tx.clone()).flatten();
        self.watcher_task = Some(tokio::spawn(async move {
            let Ok(guard) = rx.wait_for(Option::is_some).await else {
                return;
            };
            if matches!(*guard, Some(ContainerExit::Stopped { .. })) {
                live_state.store(SandboxLiveState::Idle);
                if let Some(tx) = notify_tx {
                    let _ = tx.try_send(());
                }
            }
        }));
        self.watcher = Some(watcher);
        true
    }

    /// Reset session state after the container was observed dead: drop the
    /// watcher and clear the live state so the status bar goes idle.
    fn mark_dead(&mut self) {
        self.runtime_guard = None;
        if let Some(task) = self.watcher_task.take() {
            task.abort();
        }
        let _ = self.watcher.take();
        self.state = SandboxState::Idle;
        self.live_state.store(SandboxLiveState::Idle);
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

pub(crate) struct CommandRunOptions<'a> {
    pub timeout: Option<Duration>,
    pub max_output_bytes: usize,
    pub log_file: Option<&'a Path>,
}

/// Spawn `cmd` with null stdin and bounded concurrent stdout/stderr capture,
/// enforcing `timeout` and killing the child on timeout or drop.
pub(crate) async fn run_command_bounded(
    cmd: &mut Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<ExecOutput> {
    run_command_with_options(
        cmd,
        CommandRunOptions {
            timeout: Some(timeout),
            max_output_bytes,
            log_file: None,
        },
    )
    .await
}

/// Spawn `cmd` with null stdin, optional execution deadline, bounded in-memory
/// capture, and optional live teeing into a log file.
pub(crate) async fn run_command_with_options(
    cmd: &mut Command,
    opts: CommandRunOptions<'_>,
) -> Result<ExecOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let log_sink = match opts.log_file {
        Some(p) => crate::io_util::open_async_log_append(p).await,
        None => None,
    };

    let mut child = cmd.spawn().context("Failed to spawn environment command")?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Command stdout pipe unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Command stderr pipe unavailable"))?;

    let (out_stop_tx, out_stop_rx) = tokio::sync::oneshot::channel();
    let (err_stop_tx, err_stop_rx) = tokio::sync::oneshot::channel();
    let out_log = log_sink.as_ref().map(Arc::clone);
    let err_log = log_sink;
    let max_bytes = opts.max_output_bytes;
    let stdout_task = tokio::spawn(async move {
        read_bounded_stream_to_log_cancellable(&mut stdout, max_bytes, out_log, Some(out_stop_rx))
            .await
    });
    let stderr_task = tokio::spawn(async move {
        read_bounded_stream_to_log_cancellable(&mut stderr, max_bytes, err_log, Some(err_stop_rx))
            .await
    });

    let (exit_code, timed_out) = match opts.timeout {
        Some(limit) => match tokio::time::timeout(limit, child.wait()).await {
            Ok(res) => {
                let status = res.context("Failed waiting for environment command")?;
                (status.code(), false)
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                (None, true)
            }
        },
        None => {
            let status = child
                .wait()
                .await
                .context("Failed waiting for environment command")?;
            (status.code(), false)
        }
    };

    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let ((out_bytes, out_trunc), (err_bytes, err_trunc)) = tokio::join!(
        finish_reader_task(stdout_task, out_stop_tx, deadline),
        finish_reader_task(stderr_task, err_stop_tx, deadline),
    );

    Ok(ExecOutput {
        exit_code,
        timed_out,
        stdout: bytes_to_string_lossy(out_bytes),
        stderr: bytes_to_string_lossy(err_bytes),
        truncated: out_trunc || err_trunc,
    })
}

async fn finish_reader_task(
    mut task: tokio::task::JoinHandle<std::io::Result<(Vec<u8>, bool)>>,
    stop_tx: tokio::sync::oneshot::Sender<()>,
    deadline: tokio::time::Instant,
) -> (Vec<u8>, bool) {
    match tokio::time::timeout_at(deadline, &mut task).await {
        Ok(Ok(Ok(pair))) => pair,
        Ok(_) => (Vec::new(), false),
        Err(_) => {
            let _ = stop_tx.send(());
            match tokio::time::timeout(Duration::from_millis(100), &mut task).await {
                Ok(Ok(Ok(pair))) => pair,
                Ok(_) => (Vec::new(), false),
                Err(_) => {
                    task.abort();
                    (Vec::new(), true)
                }
            }
        }
    }
}

/// Format an optional process exit code for user-facing error messages.
pub(crate) fn format_exit_code(code: Option<i32>) -> String {
    code.map_or_else(|| "unknown".to_string(), |c| c.to_string())
}

/// Format a failed command header with trimmed stderr (or stdout fallback)
/// separated onto its own paragraph so multi-line logs stay readable.
pub(crate) fn format_command_failure(header: &str, out: &ExecOutput) -> String {
    let detail = if out.stderr.trim().is_empty() {
        out.stdout.trim()
    } else {
        out.stderr.trim()
    };
    if detail.is_empty() {
        header.to_string()
    } else {
        format!("{header}:\n\n{detail}")
    }
}

/// Compute a 16-hex-char cache key from a base image fingerprint/id,
/// effective shell, and ordered `sandbox_prepare` steps (including role).
pub(crate) fn prepared_cache_key(
    base_id: &str,
    shell: &SandboxShell,
    steps: &[PrepareStep],
) -> String {
    fn push(hasher: &mut crate::util::Sha256, s: &str) {
        hasher.update(&(s.len() as u64).to_le_bytes());
        hasher.update(s.as_bytes());
    }

    let mut hasher = crate::util::Sha256::new();
    push(&mut hasher, base_id);
    push(&mut hasher, &shell.program);
    hasher.update(&(shell.args.len() as u64).to_le_bytes());
    for arg in &shell.args {
        push(&mut hasher, arg);
    }
    hasher.update(&(steps.len() as u64).to_le_bytes());
    for step in steps {
        push(&mut hasher, step.user.as_str());
        push(&mut hasher, &step.command);
    }
    let hex = hasher.finalize_hex();
    hex.get(..16).unwrap_or(&hex).to_string()
}

#[cfg(test)]
async fn exec_test_local(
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

#[cfg(test)]
#[path = "../../tests/unit/sandbox.rs"]
mod tests;
