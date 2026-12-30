// SPDX-License-Identifier: GPL-2.0-or-later

//! Optional Podman-isolated read-only MCP worker for repository, git, and skill tools.
//!
//! Proxies `repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`,
//! and `skill` calls over bounded NDJSON stdio into a `--network=none --read-only
//! --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges
//! --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64`
//! Podman container mounting only the host `devacp` binary, `/work:ro`, `/refs/<name>:ro`,
//! `/skills:ro`, and a bounded `/tmp` tmpfs (with zero `$HOME`, `~/.ssh`, `~/.gnupg`,
//! or network access).

use crate::agents::build_config::AgentBuildConfig;
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use crate::lifecycle::{
    ContainerExit, DEFAULT_MAX_AUTO_RESTARTS, DEFAULT_RESTART_WINDOW, PodmanContainerWatcher,
    ProcessExit, ProcessWatcher, RestartBudget, format_exit_status,
};
use crate::mcp::edit::{
    PreparedFileOp, PreparedWrite, RepoEditArgs, apply_prepared_ops_blocking, prepare_repo_edit,
};
use crate::mcp::tools::{McpToolContext, ToolError, ToolExecOutput, ToolRegistry, parse_args};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::tool_display::ToolDisplay;
use crate::validate::{validate_host_bind_path, validate_safe_token};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const WORKER_TOOL_NAMES: &[&str] = &[
    "repo_inspect",
    "repo_search",
    "repo_symbols",
    "repo_read",
    "repo_git",
    "skill",
];

const WORKER_BINARY_CONTAINER_PATH: &str = "/usr/local/bin/devacp";
const WORKER_WORKDIR: &str = "/work";
const WORKER_REFS_ROOT: &str = "/refs";
const WORKER_SKILLS_DIR: &str = "/skills";
const WORKER_PING_TIMEOUT: Duration = Duration::from_secs(15);
const WORKER_CALL_TIMEOUT: Duration = Duration::from_secs(120);
const WORKER_SHUTDOWN_WAIT: Duration = Duration::from_secs(1);
const MAX_WORKER_STDERR_LINES: usize = 32;

pub(crate) fn is_worker_tool(name: &str) -> bool {
    WORKER_TOOL_NAMES.contains(&name)
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkerRequest {
    id: u64,
    #[serde(default)]
    ping: bool,
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkerResponse {
    id: u64,
    ok: bool,
    #[serde(default)]
    pong: bool,
    #[serde(default)]
    is_git: Option<bool>,
    #[serde(default)]
    git_error: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    display: Option<ToolDisplay>,
    #[serde(default)]
    error_kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Parameters for building the isolated Podman worker command line.
pub(crate) struct WorkerPodmanSpec<'a> {
    pub container_name: &'a str,
    pub image: &'a str,
    pub host_exe: &'a Path,
    pub repo: &'a RepoContext,
    pub refs: &'a RefRepoRegistry,
    pub skills_dir: Option<&'a Path>,
}

fn format_tool_error(err: ToolError) -> (&'static str, String) {
    match err {
        ToolError::UnknownTool(n) => ("unknown", n),
        ToolError::InvalidArgs(m) => ("invalid_args", m),
        ToolError::Execution(m) => ("execution", m),
    }
}

fn decode_tool_error(
    error_kind: Option<&str>,
    message: Option<String>,
    fallback: &str,
) -> ToolError {
    let msg = message.unwrap_or_else(|| fallback.to_string());
    match error_kind {
        Some("unknown") => ToolError::UnknownTool(msg),
        Some("invalid_args") => ToolError::InvalidArgs(msg),
        _ => ToolError::Execution(msg),
    }
}

fn short_container_suffix() -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(12)
        .collect()
}

fn append_common_podman_isolation_args(args: &mut Vec<String>, container_name: &str) {
    args.extend([
        "run".to_string(),
        "-i".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name.to_string(),
        "--network=none".to_string(),
        "--read-only".to_string(),
        "--read-only-tmpfs=false".to_string(),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "--security-opt=proc-opts=subset=pid".to_string(),
        "--security-opt=mask=/sys".to_string(),
        "--pids-limit=64".to_string(),
        "-e".to_string(),
        "DEVACP_MCP_WORKER=1".to_string(),
    ]);
}

/// Build `podman run ...` arguments for an isolated read-only MCP worker container.
pub(crate) fn build_worker_podman_args(spec: &WorkerPodmanSpec<'_>) -> Result<Vec<String>> {
    validate_safe_token(spec.image, "mcp_isolate_image")?;
    validate_safe_token(spec.container_name, "mcp worker container name")?;
    validate_host_bind_path(spec.host_exe, "devacp binary path")?;
    validate_host_bind_path(&spec.repo.root, "repository root")?;

    let mut args = Vec::new();
    append_common_podman_isolation_args(&mut args, spec.container_name);
    args.extend([
        "--tmpfs".to_string(),
        "/tmp:rw,noexec,nosuid,size=16m".to_string(),
        "-e".to_string(),
        "HOME=/tmp".to_string(),
        "-e".to_string(),
        "GIT_OPTIONAL_LOCKS=0".to_string(),
        "-e".to_string(),
        "GIT_CONFIG_NOSYSTEM=1".to_string(),
        "-e".to_string(),
        "GIT_CONFIG_GLOBAL=/dev/null".to_string(),
        "-e".to_string(),
        "GIT_CONFIG_COUNT=1".to_string(),
        "-e".to_string(),
        "GIT_CONFIG_KEY_0=safe.directory".to_string(),
        "-e".to_string(),
        "GIT_CONFIG_VALUE_0=*".to_string(),
        "-v".to_string(),
        format!(
            "{}:{WORKER_BINARY_CONTAINER_PATH}:ro",
            spec.host_exe.display()
        ),
        "-v".to_string(),
        format!("{}:{WORKER_WORKDIR}:ro", spec.repo.root.display()),
    ]);

    if spec.repo.is_worktree
        && let Some(common_root) = spec.repo.common_root.as_deref()
    {
        let common_git = common_root.join(".git");
        if common_git.exists() {
            validate_host_bind_path(&common_git, "worktree git common dir")?;
            args.push("-v".to_string());
            args.push(format!(
                "{}:{}:ro",
                common_git.display(),
                common_git.display()
            ));
        }
    }

    for (name, entry) in spec.refs.iter() {
        let ref_root = &entry.context().root;
        validate_host_bind_path(ref_root, &format!("reference repository '{name}'"))?;
        args.push("-v".to_string());
        args.push(format!(
            "{}:{WORKER_REFS_ROOT}/{name}:ro",
            ref_root.display()
        ));
    }

    if let Some(skills_dir) = spec.skills_dir {
        validate_host_bind_path(skills_dir, "skills_dir")?;
        args.push("-v".to_string());
        args.push(format!("{}:{WORKER_SKILLS_DIR}:ro", skills_dir.display()));
    }

    args.push("-w".to_string());
    args.push(WORKER_WORKDIR.to_string());
    args.push("--entrypoint".to_string());
    args.push(String::new());
    args.push(spec.image.to_string());

    args.extend([
        WORKER_BINARY_CONTAINER_PATH.to_string(),
        "mcp-serve".to_string(),
        "--worker".to_string(),
        "--repo".to_string(),
        WORKER_WORKDIR.to_string(),
        "--display-root".to_string(),
        spec.repo.display_root_path().to_string_lossy().into_owned(),
    ]);

    for (name, _) in spec.refs.iter() {
        args.push("--ref".to_string());
        args.push(format!("{name}={WORKER_REFS_ROOT}/{name}"));
    }

    if spec.skills_dir.is_some() {
        args.push("--skills-dir".to_string());
        args.push(WORKER_SKILLS_DIR.to_string());
    }

    Ok(args)
}

/// Parameters for building the isolated RW Podman edit-worker command line.
pub(crate) struct EditWorkerPodmanSpec<'a> {
    pub container_name: &'a str,
    pub image: &'a str,
    pub host_exe: &'a Path,
    pub repo: &'a RepoContext,
}

/// Build `podman run ...` arguments for an isolated RW MCP edit-worker container.
///
/// Mounts only the `devacp` binary (`:ro`) and `/work:rw`, with `/work/.git`
/// masked behind an empty read-only `tmpfs` (or `/dev/null:ro` for linked
/// worktrees, rejecting symlinked `.git`), no `/tmp` tmpfs, no network, no
/// `$HOME`, no `/refs`, and no `/skills`.
pub(crate) fn build_edit_worker_podman_args(
    spec: &EditWorkerPodmanSpec<'_>,
) -> Result<Vec<String>> {
    validate_safe_token(spec.image, "mcp_isolate_image")?;
    validate_safe_token(spec.container_name, "mcp edit worker container name")?;
    validate_host_bind_path(spec.host_exe, "devacp binary path")?;
    validate_host_bind_path(&spec.repo.root, "repository root")?;

    let mut args = Vec::new();
    append_common_podman_isolation_args(&mut args, spec.container_name);
    args.extend([
        "-v".to_string(),
        format!(
            "{}:{WORKER_BINARY_CONTAINER_PATH}:ro",
            spec.host_exe.display()
        ),
        "-v".to_string(),
        format!("{}:{WORKER_WORKDIR}:rw", spec.repo.root.display()),
    ]);
    crate::sandbox::podman::append_git_mask_mount(&mut args, spec.repo, WORKER_WORKDIR)?;
    args.extend([
        "-w".to_string(),
        WORKER_WORKDIR.to_string(),
        "--entrypoint".to_string(),
        String::new(),
        spec.image.to_string(),
        WORKER_BINARY_CONTAINER_PATH.to_string(),
        "mcp-serve".to_string(),
        "--edit-worker".to_string(),
        "--repo".to_string(),
        WORKER_WORKDIR.to_string(),
    ]);
    Ok(args)
}

/// Resolve the Podman image tag used for MCP worker containers (requiring
/// `podman` in `PATH` and auto-building the cached worker image when unset).
pub(crate) async fn resolve_worker_image(
    image: Option<&str>,
    container_build: &AgentBuildConfig,
    config_dir: Option<&Path>,
) -> Result<String> {
    if crate::agents::probe::find_in_path("podman").is_none() {
        return Err(anyhow!("Isolated MCP worker requires 'podman' in PATH"));
    }
    if let Some(img) = image.map(str::trim).filter(|s| !s.is_empty()) {
        Ok(img.to_string())
    } else {
        crate::container_image::ensure_mcp_worker_image(container_build, config_dir).await
    }
}

#[derive(Debug, Clone, Copy)]
enum WorkerHandshake {
    Repo { expect_git: bool },
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryPolicy {
    Idempotent,
    NonIdempotent,
}

enum RoundTripError {
    WriteFailed(String),
    ReadTransportFailed(String),
    TimedOut(String),
    Protocol(String),
}

struct LiveWorkerInstance {
    reader: Box<dyn AsyncBufRead + Unpin + Send>,
    writer: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    process_watcher: Option<ProcessWatcher>,
    podman_watcher: Option<PodmanContainerWatcher>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
    container_name: Option<String>,
}

impl LiveWorkerInstance {
    #[cfg(test)]
    fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_io_with_watchers(reader, writer, None, None)
    }

    #[cfg(test)]
    fn from_io_with_watchers<R, W>(
        reader: R,
        writer: W,
        process_watcher: Option<ProcessWatcher>,
        podman_watcher: Option<PodmanContainerWatcher>,
    ) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            reader: Box::new(reader),
            writer: Some(Box::new(writer)),
            process_watcher,
            podman_watcher,
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stderr_task: None,
            container_name: None,
        }
    }

    fn spawn_podman(container_name: String, args: &[String], label: &str) -> Result<Self> {
        let mut cmd = Command::new("podman");
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn {label} container '{container_name}'"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Failed to capture {label} stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Failed to capture {label} stdout"))?;
        let stderr = child.stderr.take();

        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_WORKER_STDERR_LINES)));
        let stderr_task = stderr.map(|err_stream| {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream);
                while let Ok(Some(line)) = read_bounded_line(&mut reader, 16 * 1024).await {
                    let clean = sanitize_single_line(&line);
                    if !clean.is_empty() {
                        let mut buf = tail.lock().await;
                        if buf.len() >= MAX_WORKER_STDERR_LINES {
                            buf.pop_front();
                        }
                        buf.push_back(clean);
                    }
                }
            })
        });

        Ok(Self {
            reader: Box::new(BufReader::new(stdout)),
            writer: Some(Box::new(stdin)),
            process_watcher: Some(ProcessWatcher::spawn(child)),
            podman_watcher: None,
            stderr_tail,
            stderr_task,
            container_name: Some(container_name),
        })
    }

    /// Start watching the Podman container backing this instance.
    ///
    /// Must only be called after the startup ping handshake succeeds so
    /// `podman wait` does not race container creation.
    fn start_podman_watcher(&mut self, label: &str) {
        let Some(name) = self.container_name.clone() else {
            return;
        };
        if self.podman_watcher.is_some() {
            return;
        }
        match PodmanContainerWatcher::spawn(name.clone()) {
            Ok(watcher) => self.podman_watcher = Some(watcher),
            Err(err) => {
                tracing::warn!(
                    "Failed to spawn Podman container watcher for {label} '{name}': {err:#}"
                );
            }
        }
    }

    fn subscribe_watchers(
        &self,
    ) -> (
        Option<watch::Receiver<Option<ProcessExit>>>,
        Option<watch::Receiver<Option<ContainerExit>>>,
    ) {
        (
            self.process_watcher.as_ref().map(ProcessWatcher::subscribe),
            self.podman_watcher
                .as_ref()
                .map(PodmanContainerWatcher::subscribe),
        )
    }

    fn is_alive(&self) -> bool {
        if self.writer.is_none() {
            return false;
        }
        if let Some(proc_watcher) = self.process_watcher.as_ref()
            && !proc_watcher.is_alive()
        {
            return false;
        }
        if let Some(podman_watcher) = self.podman_watcher.as_ref()
            && podman_watcher.is_stopped()
        {
            return false;
        }
        true
    }

    async fn teardown(mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.shutdown().await;
            drop(w);
        }
        if let Some(mut podman_watcher) = self.podman_watcher.take() {
            podman_watcher.cancel().await;
        }
        if let Some(mut proc_watcher) = self.process_watcher.take()
            && proc_watcher.wait_exit(WORKER_SHUTDOWN_WAIT).await.is_err()
        {
            proc_watcher.kill_and_wait().await;
        }
        if let Some(name) = self.container_name.as_deref() {
            crate::sandbox::podman::stop_container(name).await;
        }
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

async fn format_stderr_tail(tail: &Arc<Mutex<VecDeque<String>>>) -> String {
    let buf = tail.lock().await;
    buf.iter().cloned().collect::<Vec<_>>().join("\n")
}

async fn send_and_read_json<Req, Resp>(
    live: &mut LiveWorkerInstance,
    req: &Req,
    timeout: Duration,
    label: &str,
) -> Result<Resp, RoundTripError>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let mut line = serde_json::to_string(req)
        .map_err(|e| RoundTripError::Protocol(format!("Failed to encode {label} request: {e}")))?;
    line.push('\n');

    let Some(writer) = live.writer.as_mut() else {
        return Err(RoundTripError::WriteFailed(format!("{label} is closed")));
    };
    let reader = &mut live.reader;

    let io_res = tokio::time::timeout(timeout, async {
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| RoundTripError::WriteFailed(format!("Failed to write to {label}: {e}")))?;
        writer.flush().await.map_err(|e| {
            RoundTripError::WriteFailed(format!("Failed to flush {label} stdin: {e}"))
        })?;
        let resp_line = match read_bounded_line(reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => {
                return Err(RoundTripError::ReadTransportFailed(format!(
                    "{label} exited unexpectedly (EOF)"
                )));
            }
            Err(BoundedReadError::TooLong { max_bytes }) => {
                return Err(RoundTripError::Protocol(format!(
                    "{label} response exceeded {max_bytes} bytes"
                )));
            }
            Err(BoundedReadError::Io(e)) => {
                return Err(RoundTripError::ReadTransportFailed(format!(
                    "Failed to read {label} response: {e}"
                )));
            }
        };
        serde_json::from_str::<Resp>(resp_line.trim()).map_err(|e| {
            RoundTripError::Protocol(format!("Invalid JSON response from {label}: {e}"))
        })
    })
    .await;

    match io_res {
        Ok(res) => res,
        Err(_) => Err(RoundTripError::TimedOut(format!(
            "{label} timed out after {}s",
            timeout.as_secs()
        ))),
    }
}

fn round_trip_err_to_tool_err(err: RoundTripError) -> ToolError {
    match err {
        RoundTripError::WriteFailed(m)
        | RoundTripError::ReadTransportFailed(m)
        | RoundTripError::TimedOut(m)
        | RoundTripError::Protocol(m) => ToolError::Execution(m),
    }
}

async fn run_handshake(
    live: &mut LiveWorkerInstance,
    handshake: WorkerHandshake,
    id: u64,
    label: &str,
) -> Result<()> {
    match handshake {
        WorkerHandshake::Repo { expect_git } => {
            let req = WorkerRequest {
                id,
                ping: true,
                name: String::new(),
                args: Value::Null,
            };
            let resp: WorkerResponse = send_and_read_json(live, &req, WORKER_PING_TIMEOUT, label)
                .await
                .map_err(|e| {
                    anyhow!(
                        "MCP worker handshake failed: {}",
                        round_trip_err_to_tool_err(e)
                    )
                })?;
            if resp.id != id {
                return Err(anyhow!(
                    "MCP worker handshake returned mismatched response id (expected {id}, got {})",
                    resp.id
                ));
            }
            if !resp.ok || !resp.pong {
                return Err(anyhow!("MCP worker handshake returned unexpected response"));
            }
            if expect_git && resp.is_git == Some(false) {
                let detail = resp
                    .git_error
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("unknown git error");
                return Err(anyhow!(
                    "MCP worker container cannot inspect git repository at '{WORKER_WORKDIR}': {detail}. Ensure mcp_isolate_image has 'git' installed and read access to the repository."
                ));
            }
        }
        WorkerHandshake::Edit => {
            let req = EditWorkerRequest {
                id,
                op: EditWorkerOp::Ping,
            };
            let resp: EditWorkerResponse =
                send_and_read_json(live, &req, WORKER_PING_TIMEOUT, label)
                    .await
                    .map_err(|e| {
                        anyhow!(
                            "MCP edit worker handshake failed: {}",
                            round_trip_err_to_tool_err(e)
                        )
                    })?;
            if resp.id != id {
                return Err(anyhow!(
                    "MCP edit worker handshake returned mismatched response id (expected {id}, got {})",
                    resp.id
                ));
            }
            if !resp.ok || !resp.pong {
                return Err(anyhow!(
                    "MCP edit worker handshake returned unexpected response"
                ));
            }
        }
    }
    live.start_podman_watcher(label);
    Ok(())
}

type WorkerSpawner = Box<dyn Fn() -> Result<LiveWorkerInstance> + Send + Sync>;

struct WorkerState {
    live: Option<LiveWorkerInstance>,
    generation: u64,
    shut_down: bool,
    restart_budget: RestartBudget,
}

struct WorkerInner {
    state: Mutex<WorkerState>,
    spawner: Option<WorkerSpawner>,
    handshake: WorkerHandshake,
    label: &'static str,
    next_id: AtomicU64,
    version_tx: watch::Sender<u64>,
}

struct WorkerProcess {
    inner: Arc<WorkerInner>,
    supervisor_cancel: watch::Sender<bool>,
    supervisor_task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.supervisor_cancel.send(true);
        if let Ok(mut guard) = self.supervisor_task.try_lock()
            && let Some(task) = guard.take()
        {
            task.abort();
        }
    }
}

enum WatchEvent {
    Cancelled,
    Resubscribe,
    StoppedByCaller,
    UnexpectedExit(String),
}

async fn wait_process_exit(
    rx: Option<&mut watch::Receiver<Option<ProcessExit>>>,
    label: &str,
) -> WatchEvent {
    let Some(rx) = rx else {
        return std::future::pending().await;
    };
    let Ok(guard) = rx.wait_for(Option::is_some).await else {
        // Sender dropped without broadcasting an exit; park rather than busy-loop.
        return std::future::pending().await;
    };
    match guard.as_ref() {
        Some(ProcessExit::Exited(status)) => {
            WatchEvent::UnexpectedExit(format_exit_status(label, *status))
        }
        Some(ProcessExit::WaitError(err)) => {
            WatchEvent::UnexpectedExit(format!("{label} wait error: {err}"))
        }
        Some(ProcessExit::KilledByCaller) | None => WatchEvent::StoppedByCaller,
    }
}

async fn wait_podman_exit(rx: Option<&mut watch::Receiver<Option<ContainerExit>>>) -> WatchEvent {
    let Some(rx) = rx else {
        return std::future::pending().await;
    };
    let Ok(guard) = rx.wait_for(Option::is_some).await else {
        // Watcher exited (e.g. exhausted podman wait retries); keep watching process_watcher.
        return std::future::pending().await;
    };
    match guard.as_ref() {
        Some(ContainerExit::Stopped { reason }) => WatchEvent::UnexpectedExit(reason.clone()),
        Some(ContainerExit::Cancelled) | None => WatchEvent::StoppedByCaller,
    }
}

fn spawn_supervisor(
    inner: Arc<WorkerInner>,
    mut cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let weak: Weak<WorkerInner> = Arc::downgrade(&inner);
    let mut version_rx = inner.version_tx.subscribe();
    drop(inner);

    tokio::spawn(async move {
        let mut ignore_gen: Option<u64> = None;
        loop {
            if *cancel_rx.borrow() {
                break;
            }
            let Some(inner) = weak.upgrade() else {
                break;
            };
            let label = inner.label;
            let (seen_version, watched_gen, mut proc_rx, mut podman_rx) = {
                let state = tokio::select! {
                    guard = inner.state.lock() => guard,
                    _ = cancel_rx.wait_for(|&cancelled| cancelled) => break,
                };
                if state.shut_down {
                    break;
                }
                let seen_version = *version_rx.borrow_and_update();
                let watched_gen = state.generation;
                let (proc_rx, podman_rx) = if ignore_gen == Some(watched_gen) {
                    (None, None)
                } else {
                    state
                        .live
                        .as_ref()
                        .map_or((None, None), LiveWorkerInstance::subscribe_watchers)
                };
                (seen_version, watched_gen, proc_rx, podman_rx)
            };
            drop(inner);

            let event = if proc_rx.is_none() && podman_rx.is_none() {
                tokio::select! {
                    _ = cancel_rx.wait_for(|&cancelled| cancelled) => WatchEvent::Cancelled,
                    res = version_rx.wait_for(|&v| v != seen_version) => {
                        if res.is_err() {
                            break;
                        }
                        WatchEvent::Resubscribe
                    }
                }
            } else {
                tokio::select! {
                    _ = cancel_rx.wait_for(|&cancelled| cancelled) => WatchEvent::Cancelled,
                    res = version_rx.wait_for(|&v| v != seen_version) => {
                        if res.is_err() {
                            break;
                        }
                        WatchEvent::Resubscribe
                    }
                    ev = wait_process_exit(proc_rx.as_mut(), label) => ev,
                    ev = wait_podman_exit(podman_rx.as_mut()) => ev,
                }
            };

            match event {
                WatchEvent::Cancelled => break,
                WatchEvent::Resubscribe => {
                    ignore_gen = None;
                }
                WatchEvent::StoppedByCaller => {
                    ignore_gen = Some(watched_gen);
                }
                WatchEvent::UnexpectedExit(reason) => {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let mut state = tokio::select! {
                        guard = inner.state.lock() => guard,
                        _ = cancel_rx.wait_for(|&cancelled| cancelled) => break,
                    };
                    if state.shut_down {
                        break;
                    }
                    if state.generation != watched_gen {
                        ignore_gen = None;
                        continue;
                    }
                    if state.live.as_ref().is_some_and(LiveWorkerInstance::is_alive) {
                        continue;
                    }
                    match inner
                        .respawn_locked(&mut state, &reason, Some(&mut cancel_rx))
                        .await
                    {
                        Ok(()) => {
                            ignore_gen = None;
                        }
                        Err(err) => {
                            if *cancel_rx.borrow() || state.shut_down {
                                break;
                            }
                            tracing::warn!(
                                "{}: background auto-restart failed: {err}",
                                inner.label
                            );
                            ignore_gen = Some(watched_gen);
                        }
                    }
                }
            }
        }
    })
}

impl WorkerInner {
    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn bump_generation(&self, state: &mut WorkerState) {
        state.generation = state.generation.wrapping_add(1);
        self.version_tx.send_modify(|v| *v = v.wrapping_add(1));
    }

    async fn respawn_locked(
        &self,
        state: &mut WorkerState,
        reason: &str,
        mut cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<(), ToolError> {
        if state.shut_down || cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Err(ToolError::Execution(format!("{} is closed", self.label)));
        }
        let Some(spawner) = self.spawner.as_ref() else {
            return Err(ToolError::Execution(reason.to_string()));
        };
        if let Some(old) = state.live.take() {
            old.teardown().await;
        }
        if state.shut_down || cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Err(ToolError::Execution(format!("{} is closed", self.label)));
        }
        if !state.restart_budget.allow_now() {
            return Err(ToolError::Execution(format!(
                "{} crashed repeatedly; auto-restart paused (limit: {} restarts in {}s)",
                self.label,
                DEFAULT_MAX_AUTO_RESTARTS,
                DEFAULT_RESTART_WINDOW.as_secs()
            )));
        }
        tracing::warn!(
            "{} exited unexpectedly ({reason}); restarting...",
            self.label
        );
        let mut live = spawner().map_err(|e| {
            ToolError::Execution(format!("Failed to restart {}: {e:#}", self.label))
        })?;
        let ping_id = self.next_request_id();
        let handshake_res = if let Some(rx) = cancel_rx.as_mut() {
            tokio::select! {
                res = run_handshake(&mut live, self.handshake, ping_id, self.label) => Some(res),
                _ = rx.wait_for(|&cancelled| cancelled) => None,
            }
        } else {
            Some(run_handshake(&mut live, self.handshake, ping_id, self.label).await)
        };
        let Some(handshake_res) = handshake_res else {
            live.teardown().await;
            return Err(ToolError::Execution(format!("{} is closed", self.label)));
        };
        if let Err(err) = handshake_res {
            let stderr_msg = format_stderr_tail(&live.stderr_tail).await;
            live.teardown().await;
            let detail = if stderr_msg.is_empty() {
                format!("Failed to restart {}: {err:#}", self.label)
            } else {
                format!(
                    "Failed to restart {}: {err:#}\nWorker stderr:\n{stderr_msg}",
                    self.label
                )
            };
            return Err(ToolError::Execution(detail));
        }
        self.bump_generation(state);
        state.live = Some(live);
        Ok(())
    }
}

impl WorkerProcess {
    #[cfg(test)]
    fn from_io<R, W>(reader: R, writer: W, handshake: WorkerHandshake, label: &'static str) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (version_tx, _version_rx) = watch::channel(1u64);
        let (supervisor_cancel, _cancel_rx) = watch::channel(false);
        Self {
            inner: Arc::new(WorkerInner {
                state: Mutex::new(WorkerState {
                    live: Some(LiveWorkerInstance::from_io(reader, writer)),
                    generation: 1,
                    shut_down: false,
                    restart_budget: RestartBudget::new(
                        DEFAULT_MAX_AUTO_RESTARTS,
                        DEFAULT_RESTART_WINDOW,
                    ),
                }),
                spawner: None,
                handshake,
                label,
                next_id: AtomicU64::new(1),
                version_tx,
            }),
            supervisor_cancel,
            supervisor_task: Mutex::new(None),
        }
    }

    async fn spawn_supervised(
        spawner: WorkerSpawner,
        handshake: WorkerHandshake,
        label: &'static str,
        startup_context: String,
    ) -> Result<Self> {
        let next_id = AtomicU64::new(1);
        let mut live = spawner()?;
        let ping_id = next_id.fetch_add(1, Ordering::Relaxed);
        if let Err(err) = run_handshake(&mut live, handshake, ping_id, label)
            .await
            .context(startup_context)
        {
            let stderr_msg = format_stderr_tail(&live.stderr_tail).await;
            live.teardown().await;
            return Err(if stderr_msg.is_empty() {
                err
            } else {
                anyhow!("{err:#}\nWorker stderr:\n{stderr_msg}")
            });
        }
        let (version_tx, _version_rx) = watch::channel(1u64);
        let (supervisor_cancel, cancel_rx) = watch::channel(false);
        let inner = Arc::new(WorkerInner {
            state: Mutex::new(WorkerState {
                live: Some(live),
                generation: 1,
                shut_down: false,
                restart_budget: RestartBudget::new(
                    DEFAULT_MAX_AUTO_RESTARTS,
                    DEFAULT_RESTART_WINDOW,
                ),
            }),
            spawner: Some(spawner),
            handshake,
            label,
            next_id,
            version_tx,
        });
        let supervisor_task = spawn_supervisor(Arc::clone(&inner), cancel_rx);
        Ok(Self {
            inner,
            supervisor_cancel,
            supervisor_task: Mutex::new(Some(supervisor_task)),
        })
    }

    fn next_request_id(&self) -> u64 {
        self.inner.next_request_id()
    }

    async fn round_trip_supervised<Req, Resp>(
        &self,
        req: &Req,
        timeout: Duration,
        retry: RetryPolicy,
    ) -> Result<Resp, ToolError>
    where
        Req: Serialize,
        Resp: for<'de> Deserialize<'de>,
    {
        let mut state = self.inner.state.lock().await;
        if state.shut_down {
            return Err(ToolError::Execution(format!(
                "{} is closed",
                self.inner.label
            )));
        }
        let needs_respawn = match state.live.as_ref() {
            Some(live) => !live.is_alive(),
            None => true,
        };
        if needs_respawn {
            self.inner
                .respawn_locked(&mut state, "worker process is not running", None)
                .await?;
        }

        let mut retried = false;
        loop {
            let res = match state.live.as_mut() {
                Some(live) => send_and_read_json(live, req, timeout, self.inner.label).await,
                None => Err(RoundTripError::WriteFailed(format!(
                    "{} is closed",
                    self.inner.label
                ))),
            };
            match res {
                Ok(resp) => return Ok(resp),
                Err(RoundTripError::WriteFailed(msg)) => {
                    if !retried && self.inner.spawner.is_some() {
                        retried = true;
                        self.inner.respawn_locked(&mut state, &msg, None).await?;
                        continue;
                    }
                    self.inner.bump_generation(&mut state);
                    if let Some(old) = state.live.take() {
                        old.teardown().await;
                    }
                    return Err(ToolError::Execution(msg));
                }
                Err(RoundTripError::ReadTransportFailed(msg)) => {
                    let is_idempotent = retry == RetryPolicy::Idempotent;
                    if is_idempotent && !retried && self.inner.spawner.is_some() {
                        retried = true;
                        self.inner.respawn_locked(&mut state, &msg, None).await?;
                        continue;
                    }
                    if is_idempotent || retried || self.inner.spawner.is_none() {
                        self.inner.bump_generation(&mut state);
                    }
                    if let Some(old) = state.live.take() {
                        old.teardown().await;
                    }
                    return Err(ToolError::Execution(msg));
                }
                Err(RoundTripError::TimedOut(msg)) => {
                    // Tear down wedged worker so stale responses cannot desync future IDs.
                    self.inner.bump_generation(&mut state);
                    if let Some(old) = state.live.take() {
                        old.teardown().await;
                    }
                    return Err(ToolError::Execution(msg));
                }
                Err(RoundTripError::Protocol(msg)) => {
                    return Err(ToolError::Execution(msg));
                }
            }
        }
    }

    async fn shutdown(&self) {
        let _ = self.supervisor_cancel.send(true);
        if let Some(task) = self.supervisor_task.lock().await.take() {
            let _ = task.await;
        }
        let live = {
            let mut state = self.inner.state.lock().await;
            state.shut_down = true;
            state.live.take()
        };
        if let Some(live) = live {
            live.teardown().await;
        }
    }
}

/// Client handle to an isolated read-only MCP worker process communicating via
/// bounded NDJSON lines over stdio.
pub(crate) struct McpRepoWorker {
    proc: WorkerProcess,
}

impl fmt::Debug for McpRepoWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpRepoWorker")
            .field("label", &self.proc.inner.label)
            .finish()
    }
}

impl McpRepoWorker {
    #[cfg(test)]
    pub(crate) fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            proc: WorkerProcess::from_io(
                reader,
                writer,
                WorkerHandshake::Repo { expect_git: false },
                "Isolated MCP worker",
            ),
        }
    }

    #[cfg(test)]
    async fn from_spawner(spawner: WorkerSpawner, expect_git: bool) -> Result<Arc<Self>> {
        let proc = WorkerProcess::spawn_supervised(
            spawner,
            WorkerHandshake::Repo { expect_git },
            "Isolated MCP worker",
            "test MCP worker failed startup readiness check".to_string(),
        )
        .await?;
        Ok(Arc::new(Self { proc }))
    }

    /// Spawn an isolated Podman MCP worker using an already resolved image tag.
    pub(crate) async fn spawn_with_image(
        image: &str,
        repo: &RepoContext,
        refs: &RefRepoRegistry,
        skills_dir: Option<&Path>,
    ) -> Result<Arc<Self>> {
        let host_exe =
            std::env::current_exe().context("Cannot resolve current devacp executable path")?;
        let image_owned = image.to_string();
        let repo_owned = repo.clone();
        let refs_owned = refs.clone();
        let skills_owned = skills_dir.map(Path::to_path_buf);
        let expect_git = repo.is_git;
        let spawner: WorkerSpawner = Box::new(move || {
            let container_name = format!("devacp-mcp-{}", short_container_suffix());
            let args = build_worker_podman_args(&WorkerPodmanSpec {
                container_name: &container_name,
                image: &image_owned,
                host_exe: &host_exe,
                repo: &repo_owned,
                refs: &refs_owned,
                skills_dir: skills_owned.as_deref(),
            })?;
            LiveWorkerInstance::spawn_podman(container_name, &args, "Podman MCP worker")
        });
        let proc = WorkerProcess::spawn_supervised(
            spawner,
            WorkerHandshake::Repo { expect_git },
            "Isolated MCP worker",
            format!("MCP worker image '{image}' failed startup readiness check"),
        )
        .await?;
        Ok(Arc::new(Self { proc }))
    }

    async fn round_trip(
        &self,
        req: &WorkerRequest,
        timeout: Duration,
        retry: RetryPolicy,
    ) -> Result<WorkerResponse, ToolError> {
        let resp: WorkerResponse = self.proc.round_trip_supervised(req, timeout, retry).await?;
        if resp.id != req.id {
            return Err(ToolError::Execution(format!(
                "Isolated MCP worker returned mismatched response id (expected {}, got {})",
                req.id, resp.id
            )));
        }
        Ok(resp)
    }

    #[cfg(test)]
    pub(crate) async fn ping(&self) -> Result<()> {
        self.ping_checked(false).await
    }

    #[cfg(test)]
    pub(crate) async fn ping_checked(&self, expect_git: bool) -> Result<()> {
        let id = self.proc.next_request_id();
        let mut state = self.proc.inner.state.lock().await;
        let Some(live) = state.live.as_mut() else {
            return Err(anyhow!("MCP worker handshake failed: worker is closed"));
        };
        run_handshake(
            live,
            WorkerHandshake::Repo { expect_git },
            id,
            self.proc.inner.label,
        )
        .await
    }

    pub(crate) async fn call_tool(
        &self,
        name: &str,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        let id = self.proc.next_request_id();
        let req = WorkerRequest {
            id,
            ping: false,
            name: name.to_string(),
            args,
        };
        let resp = self
            .round_trip(&req, WORKER_CALL_TIMEOUT, RetryPolicy::Idempotent)
            .await?;
        if resp.ok {
            let text = resp.text.unwrap_or_default();
            let display = resp.display.unwrap_or_else(|| ToolDisplay::minimal(name));
            Ok(ToolExecOutput::simple(text, display))
        } else {
            Err(decode_tool_error(
                resp.error_kind.as_deref(),
                resp.message,
                "Isolated MCP worker tool error",
            ))
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.proc.shutdown().await;
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum EditWorkerOp {
    Ping,
    Prepare {
        args: Value,
    },
    Apply {
        ops: Vec<PreparedFileOp>,
        checkpoint_id: Option<u64>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct EditWorkerRequest {
    id: u64,
    #[serde(flatten)]
    op: EditWorkerOp,
}

#[derive(Debug, Serialize, Deserialize)]
struct EditWorkerResponse {
    id: u64,
    ok: bool,
    #[serde(default)]
    pong: bool,
    #[serde(default)]
    prepared: Option<PreparedWrite>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    error_kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Client handle to an isolated RW Podman MCP edit worker communicating via
/// bounded NDJSON lines over stdio.
pub(crate) struct McpEditWorker {
    proc: WorkerProcess,
}

impl fmt::Debug for McpEditWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpEditWorker")
            .field("label", &self.proc.inner.label)
            .finish()
    }
}

impl McpEditWorker {
    #[cfg(test)]
    pub(crate) fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            proc: WorkerProcess::from_io(
                reader,
                writer,
                WorkerHandshake::Edit,
                "Isolated MCP edit worker",
            ),
        }
    }

    #[cfg(test)]
    async fn from_spawner(spawner: WorkerSpawner) -> Result<Arc<Self>> {
        let proc = WorkerProcess::spawn_supervised(
            spawner,
            WorkerHandshake::Edit,
            "Isolated MCP edit worker",
            "test MCP edit worker failed startup readiness check".to_string(),
        )
        .await?;
        Ok(Arc::new(Self { proc }))
    }

    /// Spawn an isolated RW Podman edit-worker container mounting `/work:rw`
    /// with `/work/.git` masked (read-only empty `tmpfs` or `/dev/null:ro`).
    pub(crate) async fn spawn_with_image(image: &str, repo: &RepoContext) -> Result<Arc<Self>> {
        let host_exe =
            std::env::current_exe().context("Cannot resolve current devacp executable path")?;
        let image_owned = image.to_string();
        let repo_owned = repo.clone();
        let spawner: WorkerSpawner = Box::new(move || {
            let container_name = format!("devacp-mcp-edit-{}", short_container_suffix());
            let args = build_edit_worker_podman_args(&EditWorkerPodmanSpec {
                container_name: &container_name,
                image: &image_owned,
                host_exe: &host_exe,
                repo: &repo_owned,
            })?;
            LiveWorkerInstance::spawn_podman(container_name, &args, "Podman MCP edit worker")
        });
        let proc = WorkerProcess::spawn_supervised(
            spawner,
            WorkerHandshake::Edit,
            "Isolated MCP edit worker",
            format!("MCP edit worker image '{image}' failed startup readiness check"),
        )
        .await?;
        Ok(Arc::new(Self { proc }))
    }

    async fn round_trip(
        &self,
        req: &EditWorkerRequest,
        timeout: Duration,
        retry: RetryPolicy,
    ) -> Result<EditWorkerResponse, ToolError> {
        let resp: EditWorkerResponse = self.proc.round_trip_supervised(req, timeout, retry).await?;
        if resp.id != req.id {
            return Err(ToolError::Execution(format!(
                "Isolated MCP edit worker returned mismatched response id (expected {}, got {})",
                req.id, resp.id
            )));
        }
        Ok(resp)
    }

    #[cfg(test)]
    pub(crate) async fn ping(&self) -> Result<()> {
        let id = self.proc.next_request_id();
        let mut state = self.proc.inner.state.lock().await;
        let Some(live) = state.live.as_mut() else {
            return Err(anyhow!(
                "MCP edit worker handshake failed: worker is closed"
            ));
        };
        run_handshake(live, WorkerHandshake::Edit, id, self.proc.inner.label).await
    }

    pub(crate) async fn prepare_edit(&self, args: Value) -> Result<PreparedWrite, ToolError> {
        let req = EditWorkerRequest {
            id: self.proc.next_request_id(),
            op: EditWorkerOp::Prepare { args },
        };
        let resp = self
            .round_trip(&req, WORKER_CALL_TIMEOUT, RetryPolicy::Idempotent)
            .await?;
        if resp.ok {
            resp.prepared.ok_or_else(|| {
                ToolError::Execution(
                    "Isolated MCP edit worker returned empty prepare payload".into(),
                )
            })
        } else {
            Err(decode_tool_error(
                resp.error_kind.as_deref(),
                resp.message,
                "Isolated MCP edit worker prepare error",
            ))
        }
    }

    pub(crate) async fn apply_edit(
        &self,
        ops: Vec<PreparedFileOp>,
        checkpoint_id: Option<u64>,
    ) -> Result<String, ToolError> {
        let req = EditWorkerRequest {
            id: self.proc.next_request_id(),
            op: EditWorkerOp::Apply { ops, checkpoint_id },
        };
        let resp = self
            .round_trip(&req, WORKER_CALL_TIMEOUT, RetryPolicy::NonIdempotent)
            .await?;
        if resp.ok {
            Ok(resp.text.unwrap_or_default())
        } else {
            Err(decode_tool_error(
                resp.error_kind.as_deref(),
                resp.message,
                "Isolated MCP edit worker apply error",
            ))
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.proc.shutdown().await;
    }
}

/// Run the isolated read-only MCP worker loop over process stdin/stdout.
pub(crate) async fn run_worker_stdio(
    repo: Arc<RepoContext>,
    tool_ctx: McpToolContext,
) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_worker_stdio_io(stdin, stdout, repo, tool_ctx).await
}

/// Run the isolated read-only MCP worker loop over arbitrary async streams.
pub(crate) async fn run_worker_stdio_io<R, W>(
    mut reader: R,
    mut writer: W,
    repo: Arc<RepoContext>,
    tool_ctx: McpToolContext,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let repo_is_git = repo.is_git;
    let repo_root = repo.root.clone();
    let registry = Arc::new(ToolRegistry::with_tool_context(repo, tool_ctx));
    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(()),
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let err_resp = WorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: None,
                    display: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Request line exceeded {max_bytes} bytes")),
                };
                write_json_line(&mut writer, &err_resp, "MCP worker").await?;
                continue;
            }
            Err(BoundedReadError::Io(e)) => {
                return Err(anyhow!("Worker stdin I/O error: {e}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: WorkerRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = WorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: None,
                    display: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Invalid worker request JSON: {e}")),
                };
                write_json_line(&mut writer, &err_resp, "MCP worker").await?;
                continue;
            }
        };

        let resp = if req.ping {
            let git_error = (!repo_is_git)
                .then(|| crate::repo::probe_git_error(&repo_root))
                .flatten();
            WorkerResponse {
                id: req.id,
                ok: true,
                pong: true,
                is_git: Some(repo_is_git),
                git_error,
                text: None,
                display: None,
                error_kind: None,
                message: None,
            }
        } else if !is_worker_tool(&req.name) {
            WorkerResponse {
                id: req.id,
                ok: false,
                pong: false,
                is_git: None,
                git_error: None,
                text: None,
                display: None,
                error_kind: Some("unknown".to_string()),
                message: Some(req.name),
            }
        } else {
            let reg = Arc::clone(&registry);
            let tool_name = req.name;
            let args = req.args;
            let res =
                tokio::task::spawn_blocking(move || reg.call_local_tool_exec(&tool_name, args))
                    .await
                    .unwrap_or_else(|e| {
                        Err(ToolError::Execution(format!(
                            "Worker tool task panicked: {e}"
                        )))
                    });
            match res {
                Ok(exec) => WorkerResponse {
                    id: req.id,
                    ok: true,
                    pong: false,
                    is_git: None,
                    git_error: None,
                    text: Some(exec.text),
                    display: Some(exec.display),
                    error_kind: None,
                    message: None,
                },
                Err(err) => {
                    let (kind, msg) = format_tool_error(err);
                    WorkerResponse {
                        id: req.id,
                        ok: false,
                        pong: false,
                        is_git: None,
                        git_error: None,
                        text: None,
                        display: None,
                        error_kind: Some(kind.to_string()),
                        message: Some(msg),
                    }
                }
            }
        };

        write_json_line(&mut writer, &resp, "MCP worker").await?;
    }
}

/// Run the isolated RW MCP edit-worker loop over process stdin/stdout.
pub(crate) async fn run_edit_worker_stdio(repo: Arc<RepoContext>) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_edit_worker_stdio_io(stdin, stdout, repo).await
}

/// Run the isolated RW MCP edit-worker loop over arbitrary async streams.
pub(crate) async fn run_edit_worker_stdio_io<R, W>(
    mut reader: R,
    mut writer: W,
    repo: Arc<RepoContext>,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(()),
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let err_resp = EditWorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    prepared: None,
                    text: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Request line exceeded {max_bytes} bytes")),
                };
                write_json_line(&mut writer, &err_resp, "MCP edit worker").await?;
                continue;
            }
            Err(BoundedReadError::Io(e)) => {
                return Err(anyhow!("Edit worker stdin I/O error: {e}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: EditWorkerRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = EditWorkerResponse {
                    id: 0,
                    ok: false,
                    pong: false,
                    prepared: None,
                    text: None,
                    error_kind: Some("invalid_args".to_string()),
                    message: Some(format!("Invalid edit worker request JSON: {e}")),
                };
                write_json_line(&mut writer, &err_resp, "MCP edit worker").await?;
                continue;
            }
        };

        let resp = match req.op {
            EditWorkerOp::Ping => EditWorkerResponse {
                id: req.id,
                ok: true,
                pong: true,
                prepared: None,
                text: None,
                error_kind: None,
                message: None,
            },
            EditWorkerOp::Prepare { args } => {
                let repo_owned = Arc::clone(&repo);
                let res = tokio::task::spawn_blocking(move || {
                    let parsed: RepoEditArgs = parse_args(args)?;
                    prepare_repo_edit(&repo_owned, parsed)
                })
                .await
                .unwrap_or_else(|e| {
                    Err(ToolError::Execution(format!(
                        "Edit worker prepare task panicked: {e}"
                    )))
                });
                match res {
                    Ok(prepared) => EditWorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        prepared: Some(prepared),
                        text: None,
                        error_kind: None,
                        message: None,
                    },
                    Err(err) => {
                        let (kind, msg) = format_tool_error(err);
                        EditWorkerResponse {
                            id: req.id,
                            ok: false,
                            pong: false,
                            prepared: None,
                            text: None,
                            error_kind: Some(kind.to_string()),
                            message: Some(msg),
                        }
                    }
                }
            }
            EditWorkerOp::Apply { ops, checkpoint_id } => {
                let repo_owned = Arc::clone(&repo);
                let res = tokio::task::spawn_blocking(move || {
                    apply_prepared_ops_blocking(&repo_owned, ops, checkpoint_id)
                })
                .await
                .unwrap_or_else(|e| {
                    Err(ToolError::Execution(format!(
                        "Edit worker apply task panicked: {e}"
                    )))
                });
                match res {
                    Ok(text) => EditWorkerResponse {
                        id: req.id,
                        ok: true,
                        pong: false,
                        prepared: None,
                        text: Some(text),
                        error_kind: None,
                        message: None,
                    },
                    Err(err) => {
                        let (kind, msg) = format_tool_error(err);
                        EditWorkerResponse {
                            id: req.id,
                            ok: false,
                            pong: false,
                            prepared: None,
                            text: None,
                            error_kind: Some(kind.to_string()),
                            message: Some(msg),
                        }
                    }
                }
            }
        };

        write_json_line(&mut writer, &resp, "MCP edit worker").await?;
    }
}

async fn write_json_line<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    resp: &T,
    label: &str,
) -> Result<()> {
    let mut encoded = serde_json::to_string(resp)
        .with_context(|| format!("Failed to serialize {label} response"))?;
    encoded.push('\n');
    writer
        .write_all(encoded.as_bytes())
        .await
        .with_context(|| format!("Failed to write {label} response"))?;
    writer
        .flush()
        .await
        .with_context(|| format!("Failed to flush {label} stdout"))?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_worker.rs"]
mod tests;
