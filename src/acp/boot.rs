// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::client::AcpClient;
use crate::acp::launcher::{
    AgentLaunchSpec, build_agent_launch_spec, effective_podman_network, ensure_agent_dirs_exist,
};
use crate::acp::types::{AcpEvent, InitializeResult, McpHttpHeader, McpServerSpec};
use crate::agents::build_config::AgentBuildConfig;
use crate::config::{AgentPreset, AgentRuntime, McpAccessMode, McpTransportMode};
use crate::mcp::http::EmbeddedHttpMcp;
use crate::mcp::tools::{McpStoreContext, McpToolContext};
use crate::mcp::worker::{McpEditWorker, McpRepoWorker, resolve_worker_image};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use anyhow::{Context, Result, anyhow};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::mpsc;

pub(crate) struct BootedAgent {
    pub client: Arc<AcpClient>,
    pub event_rx: mpsc::UnboundedReceiver<AcpEvent>,
    pub init: InitializeResult,
    pub attached: AttachedMcp,
}

const PODMAN_HTTP_BIND: &str = "0.0.0.0:0";
const PODMAN_HTTP_ADVERTISE_URL: &str = "http://host.containers.internal:{port}/mcp";

fn podman_http_bind_and_advertise<'a>(
    network: Option<&str>,
    mcp_bind: &'a str,
    mcp_advertise_url: Option<&'a str>,
) -> (&'a str, Option<&'a str>) {
    if effective_podman_network(network) == "host" {
        return (mcp_bind, mcp_advertise_url);
    }
    let bind = if mcp_bind == "127.0.0.1:0" && mcp_advertise_url.is_none() {
        PODMAN_HTTP_BIND
    } else {
        mcp_bind
    };
    let adv = mcp_advertise_url.or(Some(PODMAN_HTTP_ADVERTISE_URL));
    (bind, adv)
}

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    authority == "127.0.0.1"
        || authority.starts_with("127.0.0.1:")
        || authority == "localhost"
        || authority.starts_with("localhost:")
        || authority == "[::1]"
        || authority.starts_with("[::1]:")
}

fn http_server_compatible_for_podman(srv: &EmbeddedHttpMcp, network: Option<&str>) -> bool {
    if effective_podman_network(network) == "host" {
        !srv.url.contains("host.containers.internal")
    } else {
        srv.bind_addr.ip().is_unspecified() && !is_loopback_http_url(&srv.url)
    }
}

fn http_server_compatible_for_host(
    srv: &EmbeddedHttpMcp,
    explicit_advertise_url: Option<&str>,
) -> bool {
    if explicit_advertise_url.is_some() {
        true
    } else {
        !srv.url.contains("host.containers.internal")
    }
}

fn http_server_compatible_for_ssh(
    srv: &EmbeddedHttpMcp,
    explicit_advertise_url: Option<&str>,
) -> bool {
    if explicit_advertise_url.is_some() {
        !srv.url.contains("host.containers.internal")
    } else {
        !srv.url.contains("host.containers.internal") && is_loopback_http_url(&srv.url)
    }
}

async fn shutdown_opt_server(srv: Option<EmbeddedHttpMcp>) {
    if let Some(s) = srv {
        s.shutdown().await;
    }
}

async fn spawn_and_initialize_spec_cancellable(
    spec: &AgentLaunchSpec,
    cancel_rx: Option<&mut tokio::sync::watch::Receiver<bool>>,
) -> Result<(
    Arc<AcpClient>,
    mpsc::UnboundedReceiver<AcpEvent>,
    InitializeResult,
)> {
    if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
        return Err(anyhow!("Agent startup cancelled"));
    }
    let (client, mut event_rx) = AcpClient::spawn_spec(spec)?;
    let init_res = match cancel_rx {
        Some(rx) => {
            let init_fut = client.initialize();
            tokio::pin!(init_fut);
            let mut cancel_open = true;
            let outcome = loop {
                tokio::select! {
                    res = &mut init_fut => break Some(res),
                    wait_res = rx.wait_for(|&c| c), if cancel_open => {
                        if wait_res.is_ok() {
                            break None;
                        }
                        cancel_open = false;
                    }
                }
            };
            match outcome {
                Some(res) => res,
                None => {
                    client.shutdown().await;
                    return Err(anyhow!("Agent startup cancelled"));
                }
            }
        }
        None => client.initialize().await,
    };
    match init_res {
        Ok(init) => {
            client.start_podman_watcher().await;
            tracing::debug!(
                "Initialized ACP client '{}' (negotiated v{})",
                spec.program,
                client.version().as_u32()
            );
            Ok((client, event_rx, init))
        }
        Err(err) => {
            let stderr_tail = drain_recent_stderr(&mut event_rx);
            client.shutdown().await;
            Err(append_stderr_context(err, &stderr_tail))
        }
    }
}

/// Embedded MCP attachment configuration passed when booting an ACP agent.
pub(crate) struct McpAttachOptions<'a> {
    pub enabled: bool,
    pub transport: McpTransportMode,
    pub bind: &'a str,
    pub advertise_url: Option<&'a str>,
    pub isolate_image: Option<&'a str>,
    pub container_build: Option<&'a AgentBuildConfig>,
    pub tool_ctx: McpToolContext,
    pub config_path: Option<&'a std::path::Path>,
}

struct StartHttpWorkerArgs<'a> {
    repo: Arc<RepoContext>,
    bind: &'a str,
    advertise_url: Option<&'a str>,
    isolate_image: Option<&'a str>,
    container_build: Option<&'a AgentBuildConfig>,
    config_dir: Option<&'a std::path::Path>,
    tool_ctx: McpToolContext,
}

async fn start_http_with_worker(mut args: StartHttpWorkerArgs<'_>) -> Result<EmbeddedHttpMcp> {
    let need_ro = args.tool_ctx.worker.is_none();
    let need_rw =
        args.tool_ctx.access_mode == McpAccessMode::Edit && args.tool_ctx.edit_worker.is_none();
    let mut spawned_ro = None;
    let mut spawned_rw = None;
    if need_ro || need_rw {
        let default_build = AgentBuildConfig::default();
        let build_cfg = args.container_build.unwrap_or(&default_build);
        let target_image =
            resolve_worker_image(args.isolate_image, build_cfg, args.config_dir).await?;
        if need_ro {
            let worker = McpRepoWorker::spawn_with_image(
                &target_image,
                &args.repo,
                &args.tool_ctx.refs,
                args.tool_ctx.skills.root(),
            )
            .await?;
            spawned_ro = Some(Arc::clone(&worker));
            args.tool_ctx.worker = Some(worker);
        }
        if need_rw {
            match McpEditWorker::spawn_with_image(&target_image, &args.repo).await {
                Ok(edit_worker) => {
                    spawned_rw = Some(Arc::clone(&edit_worker));
                    args.tool_ctx.edit_worker = Some(edit_worker);
                }
                Err(err) => {
                    if let Some(w) = spawned_ro {
                        w.shutdown().await;
                    }
                    return Err(err);
                }
            }
        }
    }
    match EmbeddedHttpMcp::start_with_context(
        args.repo,
        args.bind,
        args.advertise_url,
        args.tool_ctx,
    )
    .await
    {
        Ok(srv) => Ok(srv),
        Err(err) => {
            if let Some(ew) = spawned_rw {
                ew.shutdown().await;
            }
            if let Some(w) = spawned_ro {
                w.shutdown().await;
            }
            Err(err)
        }
    }
}

pub(crate) async fn boot_agent_with_mcp(
    repo: Arc<RepoContext>,
    agent_label: &str,
    preset: &AgentPreset,
    mcp: McpAttachOptions<'_>,
) -> Result<BootedAgent> {
    boot_agent_reusing_mcp_cancellable(repo, agent_label, preset, mcp, None, None).await
}

/// Boot an ACP agent and reuse a compatible already-running embedded HTTP MCP
/// server (when switching agents on the same repository) instead of tearing
/// down and re-binding its listener.
#[cfg(test)]
pub(crate) async fn boot_agent_reusing_mcp(
    repo: Arc<RepoContext>,
    agent_label: &str,
    preset: &AgentPreset,
    mcp: McpAttachOptions<'_>,
    existing_server: Option<EmbeddedHttpMcp>,
) -> Result<BootedAgent> {
    boot_agent_reusing_mcp_cancellable(repo, agent_label, preset, mcp, existing_server, None).await
}

/// Cancellable variant of [`boot_agent_reusing_mcp`].
pub(crate) async fn boot_agent_reusing_mcp_cancellable(
    repo: Arc<RepoContext>,
    agent_label: &str,
    preset: &AgentPreset,
    mcp: McpAttachOptions<'_>,
    existing_server: Option<EmbeddedHttpMcp>,
    cancel_rx: Option<&mut tokio::sync::watch::Receiver<bool>>,
) -> Result<BootedAgent> {
    if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
        shutdown_opt_server(existing_server).await;
        return Err(anyhow!("Agent startup cancelled"));
    }
    if let Err(err) = ensure_agent_dirs_exist(preset) {
        shutdown_opt_server(existing_server).await;
        return Err(err);
    }
    if mcp.enabled {
        match preset.runtime {
            AgentRuntime::Podman => {
                if matches!(mcp.transport, McpTransportMode::Stdio) {
                    shutdown_opt_server(existing_server).await;
                    return Err(anyhow!(
                        "Stdio MCP transport is not supported for Podman agents; use auto or http"
                    ));
                }
                if preset.network.as_deref() == Some("none") {
                    shutdown_opt_server(existing_server).await;
                    return Err(anyhow!(
                        "HTTP MCP transport cannot be used with Podman --network=none; configure a network or pass --no-mcp"
                    ));
                }
                let spec = match build_agent_launch_spec(agent_label, preset, &repo.root, None) {
                    Ok(s) => s,
                    Err(err) => {
                        shutdown_opt_server(existing_server).await;
                        return Err(err);
                    }
                };
                let (client, event_rx, init) =
                    match spawn_and_initialize_spec_cancellable(&spec, cancel_rx).await {
                        Ok(v) => v,
                        Err(err) => {
                            shutdown_opt_server(existing_server).await;
                            return Err(err);
                        }
                    };
                if matches!(mcp.transport, McpTransportMode::Auto) && !init.supports_http_mcp() {
                    client.shutdown().await;
                    shutdown_opt_server(existing_server).await;
                    return Err(anyhow!(
                        "Podman agent '{agent_label}' does not advertise HTTP MCP support (mcpCapabilities.http); pass --no-mcp or run it on the host"
                    ));
                }
                let srv = match existing_server {
                    Some(srv)
                        if http_server_compatible_for_podman(&srv, preset.network.as_deref()) =>
                    {
                        srv
                    }
                    old => {
                        shutdown_opt_server(old).await;
                        let (eff_bind, eff_adv) = podman_http_bind_and_advertise(
                            preset.network.as_deref(),
                            mcp.bind,
                            mcp.advertise_url,
                        );
                        match start_http_with_worker(StartHttpWorkerArgs {
                            repo,
                            bind: eff_bind,
                            advertise_url: eff_adv,
                            isolate_image: mcp.isolate_image,
                            container_build: mcp.container_build,
                            config_dir: mcp.config_path.and_then(std::path::Path::parent),
                            tool_ctx: mcp.tool_ctx,
                        })
                        .await
                        {
                            Ok(s) => s,
                            Err(err) => {
                                client.shutdown().await;
                                return Err(err);
                            }
                        }
                    }
                };
                return Ok(BootedAgent {
                    client,
                    event_rx,
                    init,
                    attached: attached_from_http(srv),
                });
            }
            AgentRuntime::Ssh => {
                if matches!(mcp.transport, McpTransportMode::Stdio) {
                    shutdown_opt_server(existing_server).await;
                    return Err(anyhow!(
                        "Stdio MCP transport is not supported for SSH agents; use auto or http"
                    ));
                }
                let srv = match existing_server {
                    Some(srv) if http_server_compatible_for_ssh(&srv, mcp.advertise_url) => srv,
                    old => {
                        shutdown_opt_server(old).await;
                        start_http_with_worker(StartHttpWorkerArgs {
                            repo: Arc::clone(&repo),
                            bind: mcp.bind,
                            advertise_url: mcp.advertise_url,
                            isolate_image: mcp.isolate_image,
                            container_build: mcp.container_build,
                            config_dir: mcp.config_path.and_then(std::path::Path::parent),
                            tool_ctx: mcp.tool_ctx,
                        })
                        .await?
                    }
                };
                let forward_port = if mcp.advertise_url.is_none() {
                    Some(srv.bind_addr.port())
                } else {
                    None
                };
                let spec =
                    match build_agent_launch_spec(agent_label, preset, &repo.root, forward_port) {
                        Ok(s) => s,
                        Err(err) => {
                            srv.shutdown().await;
                            return Err(err);
                        }
                    };
                let (client, event_rx, init) =
                    match spawn_and_initialize_spec_cancellable(&spec, cancel_rx).await {
                        Ok(v) => v,
                        Err(err) => {
                            srv.shutdown().await;
                            return Err(err);
                        }
                    };
                if matches!(mcp.transport, McpTransportMode::Auto) && !init.supports_http_mcp() {
                    client.shutdown().await;
                    srv.shutdown().await;
                    return Err(anyhow!(
                        "SSH agent '{agent_label}' does not advertise HTTP MCP support (mcpCapabilities.http); pass --no-mcp or use a different runtime"
                    ));
                }
                return Ok(BootedAgent {
                    client,
                    event_rx,
                    init,
                    attached: attached_from_http(srv),
                });
            }
            AgentRuntime::Ollama => {}
        }
    }

    let spec = match build_agent_launch_spec(agent_label, preset, &repo.root, None) {
        Ok(s) => s,
        Err(err) => {
            shutdown_opt_server(existing_server).await;
            return Err(err);
        }
    };
    let (client, event_rx, init) =
        match spawn_and_initialize_spec_cancellable(&spec, cancel_rx).await {
            Ok(v) => v,
            Err(err) => {
                shutdown_opt_server(existing_server).await;
                return Err(err);
            }
        };
    let attached = match reuse_or_attach_mcp(repo, &init, mcp, existing_server).await {
        Ok(v) => v,
        Err(err) => {
            client.shutdown().await;
            return Err(err);
        }
    };

    Ok(BootedAgent {
        client,
        event_rx,
        init,
        attached,
    })
}

const MAX_STDERR_CONTEXT_LINES: usize = 40;

fn drain_recent_stderr(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> Vec<String> {
    let mut lines = VecDeque::with_capacity(MAX_STDERR_CONTEXT_LINES);
    while let Ok(ev) = rx.try_recv() {
        if let AcpEvent::StderrLine(line) = ev {
            let clean = crate::sanitize::sanitize_single_line(&line);
            if !clean.is_empty() {
                if lines.len() >= MAX_STDERR_CONTEXT_LINES {
                    lines.pop_front();
                }
                lines.push_back(clean);
            }
        }
    }
    lines.into_iter().collect()
}

fn append_stderr_context(err: anyhow::Error, stderr_lines: &[String]) -> anyhow::Error {
    if stderr_lines.is_empty() {
        err
    } else {
        anyhow!("{err:#}\n\nAgent stderr:\n{}", stderr_lines.join("\n"))
    }
}

pub(crate) struct AttachedMcp {
    pub servers: Vec<McpServerSpec>,
    pub server: Option<EmbeddedHttpMcp>,
    pub label: String,
    pub endpoint_url: Option<String>,
    pub call_count: Option<Arc<AtomicU64>>,
}

fn attached_from_http(srv: EmbeddedHttpMcp) -> AttachedMcp {
    let url = srv.url.clone();
    let descriptor = McpServerSpec::Http {
        name: "devacp-repo".to_string(),
        url: url.clone(),
        headers: vec![McpHttpHeader {
            name: "Authorization".to_string(),
            value: format!("Bearer {}", srv.bearer_token()),
        }],
    };
    let call_count = Some(srv.call_count_handle());
    AttachedMcp {
        servers: vec![descriptor],
        server: Some(srv),
        label: "http".to_string(),
        endpoint_url: Some(url),
        call_count,
    }
}

#[cfg(test)]
pub(crate) async fn attach_embedded_mcp(
    repo: Arc<RepoContext>,
    init: &InitializeResult,
    mcp: McpAttachOptions<'_>,
) -> Result<AttachedMcp> {
    reuse_or_attach_mcp(repo, init, mcp, None).await
}

async fn reuse_or_attach_mcp(
    repo: Arc<RepoContext>,
    init: &InitializeResult,
    mcp: McpAttachOptions<'_>,
    existing_server: Option<EmbeddedHttpMcp>,
) -> Result<AttachedMcp> {
    if !mcp.enabled {
        shutdown_opt_server(existing_server).await;
        return Ok(AttachedMcp {
            servers: Vec::new(),
            server: None,
            label: "off".to_string(),
            endpoint_url: None,
            call_count: None,
        });
    }

    let use_http = match mcp.transport {
        McpTransportMode::Http => true,
        McpTransportMode::Stdio => false,
        McpTransportMode::Auto => init.supports_http_mcp(),
    };

    if use_http {
        let srv = match existing_server {
            Some(srv) if http_server_compatible_for_host(&srv, mcp.advertise_url) => srv,
            old => {
                shutdown_opt_server(old).await;
                start_http_with_worker(StartHttpWorkerArgs {
                    repo,
                    bind: mcp.bind,
                    advertise_url: mcp.advertise_url,
                    isolate_image: mcp.isolate_image,
                    container_build: mcp.container_build,
                    config_dir: mcp.config_path.and_then(std::path::Path::parent),
                    tool_ctx: mcp.tool_ctx,
                })
                .await?
            }
        };
        return Ok(attached_from_http(srv));
    }

    shutdown_opt_server(existing_server).await;
    let agent_label = mcp
        .tool_ctx
        .store
        .as_ref()
        .map(McpStoreContext::current_agent_label);
    Ok(AttachedMcp {
        servers: vec![build_embedded_mcp_descriptor(
            &repo,
            mcp.config_path,
            agent_label.as_deref(),
            &mcp.tool_ctx.refs,
            mcp.tool_ctx.access_mode,
            mcp.isolate_image,
        )?],
        server: None,
        label: "stdio".to_string(),
        endpoint_url: None,
        call_count: None,
    })
}

pub(crate) fn build_embedded_mcp_descriptor(
    repo: &RepoContext,
    config_path: Option<&std::path::Path>,
    agent_label: Option<&str>,
    refs: &RefRepoRegistry,
    access_mode: McpAccessMode,
    isolate_image: Option<&str>,
) -> Result<McpServerSpec> {
    let exe = std::env::current_exe().context("Cannot resolve current devacp executable path")?;
    let mut args = vec![
        "mcp-serve".to_string(),
        "--repo".to_string(),
        repo.root.to_string_lossy().into_owned(),
    ];
    if let Some(cfg) = config_path {
        args.push("--config".to_string());
        args.push(cfg.to_string_lossy().into_owned());
    }
    if let Some(agent) = agent_label
        && !agent.is_empty()
    {
        args.push("--agent".to_string());
        args.push(agent.to_string());
    }
    if access_mode == McpAccessMode::Edit {
        args.push("--mcp-access".to_string());
        args.push("edit".to_string());
    }
    if let Some(img) = isolate_image.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--mcp-isolate-image".to_string());
        args.push(img.to_string());
    }
    for (_, entry) in refs.iter() {
        args.push("--ref".to_string());
        args.push(format!("{}={}", entry.name, entry.context().root.display()));
    }
    Ok(McpServerSpec::Stdio {
        name: "devacp-repo".to_string(),
        command: exe.to_string_lossy().into_owned(),
        args,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/acp_boot.rs"]
mod tests;
