// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared Podman `Containerfile` rendering, temporary build context, and
//! image-build execution helpers reused across agent builds, sandbox prepare,
//! and isolated MCP worker images.

use crate::agents::build_config::AgentBuildConfig;
use crate::io_util::{BoundedReadError, read_bounded_line};
use crate::sandbox::{
    CommandRunOptions, format_command_failure, format_exit_code, inspect, run_command_with_options,
};
use crate::sanitize::sanitize_single_line;
use crate::util::{sha256_hex, xdg_path};
use crate::validate::validate_safe_token;
use anyhow::{Context, Result, anyhow};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

pub(crate) const MAX_CONTAINERFILE_BYTES: u64 = 256 * 1024;
pub(crate) const MAX_BUILD_LOG_LINE_BYTES: usize = 16 * 1024;
pub(crate) const MCP_WORKER_IMAGE_REPO: &str = "localhost/devacp-mcp-worker";
pub(crate) const MCP_WORKER_LABEL_KEY: &str = "local.devacp.mcp_worker";
const MCP_WORKER_BUILD_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainerfileSource {
    Generated,
    Custom(PathBuf),
}

impl ContainerfileSource {
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Generated => "generated from recipe".to_string(),
            Self::Custom(path) => format!("custom ({})", path.display()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenderedContainerfile {
    pub content: String,
    pub source: ContainerfileSource,
    pub hash: String,
}

/// Destination log file for streaming or cached `podman build` output.
/// Stored under `$XDG_STATE_HOME/devacp/agent-builds/` so `devacp system df`
/// and `devacp system prune` manage it automatically.
pub(crate) fn build_log_path(name: &str) -> PathBuf {
    xdg_path(
        "XDG_STATE_HOME",
        &[".local", "state"],
        &["devacp", "agent-builds", &format!("{name}.log")],
    )
    .unwrap_or_else(|| PathBuf::from(format!("/tmp/devacp-agent-build-{name}.log")))
}

/// Load `<dir>/Containerfile.<name>` if present, enforcing
/// [`MAX_CONTAINERFILE_BYTES`] and returning its SHA-256 content hash.
pub(crate) fn load_custom_containerfile(
    dir: &Path,
    name: &str,
) -> Result<Option<RenderedContainerfile>> {
    let custom = dir.join(format!("Containerfile.{name}"));
    if !custom.is_file() {
        return Ok(None);
    }
    let meta = std::fs::metadata(&custom)
        .with_context(|| format!("Failed to stat custom Containerfile '{}'", custom.display()))?;
    if meta.len() > MAX_CONTAINERFILE_BYTES {
        return Err(anyhow!(
            "Custom Containerfile '{}' exceeds maximum size ({MAX_CONTAINERFILE_BYTES} bytes)",
            custom.display()
        ));
    }
    let content = std::fs::read_to_string(&custom)
        .with_context(|| format!("Failed to read custom Containerfile '{}'", custom.display()))?;
    let hash = sha256_hex(content.as_bytes());
    Ok(Some(RenderedContainerfile {
        content,
        source: ContainerfileSource::Custom(custom),
        hash,
    }))
}

/// Render a `RUN <install_cmd>` line after validating every package token.
pub(crate) fn render_install_step(
    install_cmd: &str,
    packages: &BTreeSet<String>,
) -> Result<String> {
    let mut pkg_list = Vec::with_capacity(packages.len());
    for pkg in packages {
        validate_safe_token(pkg, "container package")?;
        pkg_list.push(pkg.as_str());
    }
    let joined = pkg_list.join(" ");
    let cmd = install_cmd.replace("{packages}", &joined);
    Ok(format!("RUN {cmd}\n"))
}

/// RAII temporary directory used as an isolated `podman build` context.
pub(crate) struct TempBuildDir(PathBuf);

impl TempBuildDir {
    pub(crate) fn create(prefix: &str) -> Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("devacp-build-{}-{}", prefix, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).with_context(|| {
            format!(
                "Failed to create temporary build context '{}'",
                dir.display()
            )
        })?;
        Ok(Self(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn open_build_log(path: &Path) -> Option<Arc<Mutex<std::fs::File>>> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .ok()
        .map(|f| Arc::new(Mutex::new(f)))
}

pub(crate) async fn pump_build_stream<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    log: Option<Arc<Mutex<std::fs::File>>>,
    line_tx: mpsc::Sender<String>,
) {
    let mut buf = BufReader::new(reader);
    loop {
        match read_bounded_line(&mut buf, MAX_BUILD_LOG_LINE_BYTES).await {
            Ok(Some(raw)) => {
                if let Some(ref f) = log
                    && let Ok(mut guard) = f.lock()
                {
                    let _ = guard.write_all(raw.as_bytes());
                    let _ = guard.flush();
                }
                let clean = sanitize_single_line(&raw);
                if !clean.is_empty() && line_tx.send(clean).await.is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(BoundedReadError::TooLong { max_bytes }) => {
                if line_tx
                    .send(format!(
                        "[output line exceeded {max_bytes} bytes; truncated]"
                    ))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
            Err(BoundedReadError::Io(err)) => {
                let _ = line_tx.send(format!("[output read error: {err}]")).await;
                break;
            }
        }
    }
}

/// Cohesive options for invoking `podman build`.
#[derive(Debug)]
pub(crate) struct PodmanBuildSpec<'a> {
    pub tag: &'a str,
    pub containerfile_content: &'a str,
    pub labels: Vec<(String, String)>,
    pub context_prefix: &'a str,
    pub log_path: &'a Path,
    pub pull_always: bool,
    pub pull_never: bool,
    pub no_cache: bool,
    pub layers: bool,
    pub force_rm: bool,
    pub format_docker: bool,
    pub platform: Option<&'a str>,
}

/// Construct the argument list passed to `podman build`.
pub(crate) fn build_podman_build_args(
    spec: &PodmanBuildSpec<'_>,
    containerfile_path: &Path,
    build_dir: &Path,
) -> Vec<String> {
    let mut args = vec!["build".to_string()];
    if spec.pull_always {
        args.push("--pull=always".to_string());
    } else if spec.pull_never {
        args.push("--pull=never".to_string());
    }
    if spec.no_cache {
        args.push("--no-cache".to_string());
    }
    if let Some(p) = spec.platform {
        args.push("--platform".to_string());
        args.push(p.to_string());
    }
    args.push("--tag".to_string());
    args.push(spec.tag.to_string());
    for (k, v) in &spec.labels {
        args.push("--label".to_string());
        args.push(format!("{k}={v}"));
    }
    args.push("--file".to_string());
    args.push(containerfile_path.to_string_lossy().into_owned());
    if spec.layers {
        args.push("--layers".to_string());
    }
    if spec.force_rm {
        args.push("--force-rm".to_string());
    }
    if spec.format_docker {
        args.push("--format=docker".to_string());
    }
    args.push(build_dir.to_string_lossy().into_owned());
    args
}

/// Run `podman build` inside an isolated empty context directory, streaming
/// sanitized output lines to `line_tx` and writing raw output to `spec.log_path`.
pub(crate) async fn run_podman_build_streaming(
    spec: &PodmanBuildSpec<'_>,
    line_tx: mpsc::Sender<String>,
    cancel_rx: Option<oneshot::Receiver<()>>,
) -> Result<()> {
    let temp = TempBuildDir::create(spec.context_prefix)?;
    let containerfile_path = temp.path().join("Containerfile");
    std::fs::write(&containerfile_path, spec.containerfile_content).with_context(|| {
        format!(
            "Failed to write Containerfile to '{}'",
            containerfile_path.display()
        )
    })?;

    let log_file = open_build_log(spec.log_path);
    let args = build_podman_build_args(spec, &containerfile_path, temp.path());

    let mut child = Command::new("podman")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Failed to spawn 'podman build' (is podman installed?)")?;

    let stdout_task = child
        .stdout
        .take()
        .map(|s| tokio::spawn(pump_build_stream(s, log_file.clone(), line_tx.clone())));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| tokio::spawn(pump_build_stream(s, log_file.clone(), line_tx.clone())));

    let status = if let Some(cancel) = cancel_rx {
        tokio::select! {
            res = child.wait() => res.context("Failed waiting for podman build")?,
            _ = cancel => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(t) = stdout_task {
                    t.abort();
                }
                if let Some(t) = stderr_task {
                    t.abort();
                }
                return Err(anyhow!("Build cancelled by user"));
            }
        }
    } else {
        child
            .wait()
            .await
            .context("Failed waiting for podman build")?
    };

    let drain = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let out = async {
            if let Some(mut t) = stdout_task
                && tokio::time::timeout_at(deadline, &mut t).await.is_err()
            {
                t.abort();
            }
        };
        let err = async {
            if let Some(mut t) = stderr_task
                && tokio::time::timeout_at(deadline, &mut t).await.is_err()
            {
                t.abort();
            }
        };
        tokio::join!(out, err);
    };
    drain.await;

    if !status.success() {
        return Err(anyhow!(
            "podman build for '{}' failed (exit {}). Log: {}",
            spec.context_prefix,
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string()),
            spec.log_path.display()
        ));
    }
    Ok(())
}

/// Ensure a cached Podman image tagged `spec.tag` exists locally, building it
/// with bounded output and logging to `spec.log_path` on a cache miss.
pub(crate) async fn ensure_cached_podman_image(
    spec: &PodmanBuildSpec<'_>,
    timeout: Option<Duration>,
) -> Result<()> {
    if crate::sandbox::podman::image_exists(spec.tag).await {
        return Ok(());
    }

    let temp = TempBuildDir::create(spec.context_prefix)?;
    let containerfile_path = temp.path().join("Containerfile");
    std::fs::write(&containerfile_path, spec.containerfile_content).with_context(|| {
        format!(
            "Failed to write temporary Containerfile '{}'",
            containerfile_path.display()
        )
    })?;

    if let Some(parent) = spec.log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = inspect::reset_log_file(spec.log_path);
    inspect::append_log_header(spec.log_path, &format!("=== podman build {} ===", spec.tag));

    let args = build_podman_build_args(spec, &containerfile_path, temp.path());
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    let out = run_command_with_options(
        &mut cmd,
        CommandRunOptions {
            timeout,
            max_output_bytes: 64 * 1024,
            log_file: Some(spec.log_path),
        },
    )
    .await?;
    if out.timed_out {
        return Err(anyhow!(
            "Timed out after {}s building Podman image '{}' (log: {})",
            timeout.map_or(0, |d| d.as_secs()),
            spec.tag,
            spec.log_path.display()
        ));
    }
    if out.exit_code != Some(0) {
        let code = format_exit_code(out.exit_code);
        return Err(anyhow!(
            "{}",
            format_command_failure(
                &format!(
                    "Failed to build Podman image '{}' (exit {code}, log: {})",
                    spec.tag,
                    spec.log_path.display()
                ),
                &out
            )
        ));
    }
    Ok(())
}

/// Resolve either a user-provided `<containerfiles_dir>/Containerfile.mcp-worker`
/// or render a minimal `Containerfile` with `git` from `cfg`.
pub(crate) fn resolve_mcp_worker_containerfile(
    cfg: &AgentBuildConfig,
    config_dir: Option<&Path>,
) -> Result<RenderedContainerfile> {
    cfg.validate()?;
    if let Some(dir) = cfg.effective_containerfiles_dir(config_dir)
        && let Some(custom) = load_custom_containerfile(&dir, "mcp-worker")?
    {
        return Ok(custom);
    }

    let mut pkgs = BTreeSet::new();
    pkgs.insert("git".to_string());
    let install_run = render_install_step(&cfg.install_cmd, &pkgs)?;
    let content = format!(
        "FROM {}\n\nENV DEBIAN_FRONTEND=noninteractive\n{install_run}",
        cfg.base_image
    );
    let hash = sha256_hex(content.as_bytes());
    Ok(RenderedContainerfile {
        content,
        source: ContainerfileSource::Generated,
        hash,
    })
}

/// Compute a deterministic image tag `localhost/devacp-mcp-worker:<hash16>`.
pub(crate) fn mcp_worker_image_tag(rendered: &RenderedContainerfile) -> String {
    let short: String = rendered.hash.chars().take(16).collect();
    format!("{MCP_WORKER_IMAGE_REPO}:{short}")
}

/// Ensure the cached `localhost/devacp-mcp-worker:<hash16>` image exists locally,
/// building it on first use from `cfg` (or custom `Containerfile.mcp-worker`).
pub(crate) async fn ensure_mcp_worker_image(
    cfg: &AgentBuildConfig,
    config_dir: Option<&Path>,
) -> Result<String> {
    let rendered = resolve_mcp_worker_containerfile(cfg, config_dir)?;
    let tag = mcp_worker_image_tag(&rendered);
    let log_path = build_log_path("mcp-worker");
    let spec = PodmanBuildSpec {
        tag: &tag,
        containerfile_content: &rendered.content,
        labels: vec![
            (MCP_WORKER_LABEL_KEY.to_string(), "true".to_string()),
            ("local.devacp.recipe.hash".to_string(), rendered.hash),
        ],
        context_prefix: "mcp-worker",
        log_path: &log_path,
        pull_always: false,
        pull_never: false,
        no_cache: false,
        layers: true,
        force_rm: true,
        format_docker: true,
        platform: None,
    };
    ensure_cached_podman_image(&spec, Some(MCP_WORKER_BUILD_TIMEOUT)).await?;
    Ok(tag)
}

#[cfg(test)]
#[path = "../tests/unit/container_image.rs"]
mod tests;
