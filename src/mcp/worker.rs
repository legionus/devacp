// SPDX-License-Identifier: GPL-2.0-or-later

//! Optional Podman-isolated read-only MCP worker for repository, git, and skill tools.
//!
//! Proxies `repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`,
//! and `skill` calls over bounded NDJSON stdio into a `--network=none --read-only`
//! Podman container mounting only the host `devacp` binary, `/work:ro`, `/refs/<name>:ro`,
//! and `/skills:ro` (with zero `$HOME`, `~/.ssh`, `~/.gnupg`, or network access).

use crate::agents::build_config::AgentBuildConfig;
use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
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
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "--pids-limit=64".to_string(),
        "--tmpfs".to_string(),
        "/tmp:rw,noexec,nosuid,size=16m".to_string(),
        "-e".to_string(),
        "HOME=/tmp".to_string(),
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
/// Mounts only the `devacp` binary (`:ro`), `/work:rw`, and `/work/.git:ro`
/// (rejecting symlinked `.git`), with no network, no `$HOME`, no `/refs`, and
/// no `/skills`.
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
    crate::sandbox::podman::append_git_ro_mount(&mut args, spec.repo, WORKER_WORKDIR)?;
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

struct WorkerTransport {
    reader: Box<dyn AsyncBufRead + Unpin + Send>,
    writer: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    child: Option<Child>,
}

struct WorkerProcess {
    transport: Mutex<WorkerTransport>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
    container_name: Option<String>,
    next_id: AtomicU64,
}

impl WorkerProcess {
    #[cfg(test)]
    fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            transport: Mutex::new(WorkerTransport {
                reader: Box::new(reader),
                writer: Some(Box::new(writer)),
                child: None,
            }),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stderr_task: None,
            container_name: None,
            next_id: AtomicU64::new(1),
        }
    }

    fn spawn_podman_process(container_name: String, args: &[String], label: &str) -> Result<Self> {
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
            transport: Mutex::new(WorkerTransport {
                reader: Box::new(BufReader::new(stdout)),
                writer: Some(Box::new(stdin)),
                child: Some(child),
            }),
            stderr_tail,
            stderr_task,
            container_name: Some(container_name),
            next_id: AtomicU64::new(1),
        })
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn format_stderr_tail(&self) -> String {
        let buf = self.stderr_tail.lock().await;
        buf.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    async fn round_trip_json<Req, Resp>(
        &self,
        req: &Req,
        timeout: Duration,
        label: &str,
    ) -> Result<Resp, ToolError>
    where
        Req: Serialize,
        Resp: for<'de> Deserialize<'de>,
    {
        let mut line = serde_json::to_string(req)
            .map_err(|e| ToolError::Execution(format!("Failed to encode {label} request: {e}")))?;
        line.push('\n');

        let mut transport = self.transport.lock().await;
        let WorkerTransport { reader, writer, .. } = &mut *transport;
        let Some(writer) = writer.as_mut() else {
            return Err(ToolError::Execution(format!("{label} is closed")));
        };

        let io_res = tokio::time::timeout(timeout, async {
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("Failed to write to {label}: {e}"))?;
            writer
                .flush()
                .await
                .map_err(|e| format!("Failed to flush {label} stdin: {e}"))?;
            let resp_line = match read_bounded_line(reader, MAX_LINE_BYTES).await {
                Ok(Some(l)) => l,
                Ok(None) => return Err(format!("{label} exited unexpectedly (EOF)")),
                Err(BoundedReadError::TooLong { max_bytes }) => {
                    return Err(format!("{label} response exceeded {max_bytes} bytes"));
                }
                Err(BoundedReadError::Io(e)) => {
                    return Err(format!("Failed to read {label} response: {e}"));
                }
            };
            serde_json::from_str::<Resp>(resp_line.trim())
                .map_err(|e| format!("Invalid JSON response from {label}: {e}"))
        })
        .await;

        match io_res {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(msg)) => Err(ToolError::Execution(msg)),
            Err(_) => Err(ToolError::Execution(format!(
                "{label} timed out after {}s",
                timeout.as_secs()
            ))),
        }
    }

    async fn shutdown(&self) {
        let (writer, child) = {
            let mut transport = self.transport.lock().await;
            (transport.writer.take(), transport.child.take())
        };
        if let Some(mut w) = writer {
            let _ = w.shutdown().await;
            drop(w);
        }
        if let Some(mut c) = child
            && tokio::time::timeout(WORKER_SHUTDOWN_WAIT, c.wait())
                .await
                .is_err()
        {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        if let Some(name) = self.container_name.as_deref() {
            crate::sandbox::podman::stop_container(name).await;
        }
        if let Some(task) = self.stderr_task.as_ref() {
            task.abort();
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
            .field("container_name", &self.proc.container_name)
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
            proc: WorkerProcess::from_io(reader, writer),
        }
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
        let container_name = format!("devacp-mcp-{}", short_container_suffix());
        let args = build_worker_podman_args(&WorkerPodmanSpec {
            container_name: &container_name,
            image,
            host_exe: &host_exe,
            repo,
            refs,
            skills_dir,
        })?;
        let proc = WorkerProcess::spawn_podman_process(container_name, &args, "Podman MCP worker")?;
        let worker = Self { proc };
        if let Err(err) = worker
            .ping_checked(repo.is_git)
            .await
            .with_context(|| format!("MCP worker image '{image}' failed startup readiness check"))
        {
            let stderr_msg = worker.proc.format_stderr_tail().await;
            worker.shutdown().await;
            return Err(if stderr_msg.is_empty() {
                err
            } else {
                anyhow!("{err:#}\nWorker stderr:\n{stderr_msg}")
            });
        }
        Ok(Arc::new(worker))
    }

    async fn round_trip(
        &self,
        req: &WorkerRequest,
        timeout: Duration,
    ) -> Result<WorkerResponse, ToolError> {
        let resp: WorkerResponse = self
            .proc
            .round_trip_json(req, timeout, "Isolated MCP worker")
            .await?;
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

    pub(crate) async fn ping_checked(&self, expect_git: bool) -> Result<()> {
        let id = self.proc.next_request_id();
        let req = WorkerRequest {
            id,
            ping: true,
            name: String::new(),
            args: Value::Null,
        };
        let resp = self
            .round_trip(&req, WORKER_PING_TIMEOUT)
            .await
            .map_err(|e| anyhow!("MCP worker handshake failed: {e}"))?;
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
        Ok(())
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
        let resp = self.round_trip(&req, WORKER_CALL_TIMEOUT).await?;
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
            .field("container_name", &self.proc.container_name)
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
            proc: WorkerProcess::from_io(reader, writer),
        }
    }

    /// Spawn an isolated RW Podman edit-worker container mounting `/work:rw`
    /// and `/work/.git:ro`.
    pub(crate) async fn spawn_with_image(image: &str, repo: &RepoContext) -> Result<Arc<Self>> {
        let host_exe =
            std::env::current_exe().context("Cannot resolve current devacp executable path")?;
        let container_name = format!("devacp-mcp-edit-{}", short_container_suffix());
        let args = build_edit_worker_podman_args(&EditWorkerPodmanSpec {
            container_name: &container_name,
            image,
            host_exe: &host_exe,
            repo,
        })?;
        let proc =
            WorkerProcess::spawn_podman_process(container_name, &args, "Podman MCP edit worker")?;
        let worker = Self { proc };
        if let Err(err) = worker.ping().await.with_context(|| {
            format!("MCP edit worker image '{image}' failed startup readiness check")
        }) {
            let stderr_msg = worker.proc.format_stderr_tail().await;
            worker.shutdown().await;
            return Err(if stderr_msg.is_empty() {
                err
            } else {
                anyhow!("{err:#}\nEdit worker stderr:\n{stderr_msg}")
            });
        }
        Ok(Arc::new(worker))
    }

    async fn round_trip(
        &self,
        req: &EditWorkerRequest,
        timeout: Duration,
    ) -> Result<EditWorkerResponse, ToolError> {
        let resp: EditWorkerResponse = self
            .proc
            .round_trip_json(req, timeout, "Isolated MCP edit worker")
            .await?;
        if resp.id != req.id {
            return Err(ToolError::Execution(format!(
                "Isolated MCP edit worker returned mismatched response id (expected {}, got {})",
                req.id, resp.id
            )));
        }
        Ok(resp)
    }

    pub(crate) async fn ping(&self) -> Result<()> {
        let req = EditWorkerRequest {
            id: self.proc.next_request_id(),
            op: EditWorkerOp::Ping,
        };
        let resp = self
            .round_trip(&req, WORKER_PING_TIMEOUT)
            .await
            .map_err(|e| anyhow!("MCP edit worker handshake failed: {e}"))?;
        if !resp.ok || !resp.pong {
            return Err(anyhow!(
                "MCP edit worker handshake returned unexpected response"
            ));
        }
        Ok(())
    }

    pub(crate) async fn prepare_edit(&self, args: Value) -> Result<PreparedWrite, ToolError> {
        let req = EditWorkerRequest {
            id: self.proc.next_request_id(),
            op: EditWorkerOp::Prepare { args },
        };
        let resp = self.round_trip(&req, WORKER_CALL_TIMEOUT).await?;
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
        let resp = self.round_trip(&req, WORKER_CALL_TIMEOUT).await?;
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
