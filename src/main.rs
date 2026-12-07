// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

mod acp;
mod config;
mod io_util;
mod keybindings;
mod mcp;
mod repo;
mod sanitize;
mod sessions;
mod status_bar;
mod theme;
mod tui;

use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
use crate::config::{AppConfig, McpTransportMode};
use crate::repo::RepoContext;
use crate::sessions::SessionStore;
use crate::tui::runner::{ResumeTarget, TuiMcpOptions, TuiSessionOptions, TuiUiConfig};
use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "devacp",
    version,
    about = "Ratatui TUI client for ACP coding agents with an embedded git-aware MCP repository navigation server"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[command(flatten)]
    tui: TuiArgs,
}

#[derive(Debug, Args)]
struct TuiArgs {
    /// Repository or workspace directory (defaults to current directory; resolves git root)
    #[arg(long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// ACP agent preset name from config (default: agy)
    #[arg(long, value_name = "NAME")]
    agent: Option<String>,

    /// Ad-hoc ACP agent command string (e.g. "gemini --acp" or "opencode acp")
    #[arg(long, value_name = "CMD")]
    agent_cmd: Option<String>,

    /// Explicit path to devacp TOML config file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Initial ACP mode (e.g. default, accept-edits, auto, plan)
    #[arg(long, value_name = "MODE")]
    mode: Option<String>,

    /// Resume a previous devacp session (latest for repo if ID omitted)
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "ID")]
    resume: Option<String>,

    /// Disable automatic attachment of the embedded devacp-repo MCP server
    #[arg(long)]
    no_mcp: bool,

    /// Transport mode for the embedded devacp-repo MCP server
    #[arg(long, value_enum, value_name = "MODE")]
    mcp_transport: Option<McpTransportMode>,

    /// Bind address for the embedded HTTP MCP server (default: 127.0.0.1:0)
    #[arg(long, value_name = "ADDR")]
    mcp_bind: Option<String>,

    /// Advertised MCP URL template (supports {port}, e.g. http://host.containers.internal:{port}/mcp)
    #[arg(long, value_name = "URL")]
    mcp_advertise_url: Option<String>,

    /// Write diagnostic logs to a file instead of stderr
    #[arg(long, value_name = "PATH")]
    log_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the embedded MCP stdio server (`devacp-repo`) for a repository
    McpServe {
        /// Repository or workspace directory
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Optional diagnostic log file (never logs to stdout)
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
    },
    /// Verify repository discovery, ACP agent handshake, and embedded MCP attachment
    Check {
        /// Repository or workspace directory
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// ACP agent preset name from config
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,

        /// Ad-hoc ACP agent command string
        #[arg(long, value_name = "CMD")]
        agent_cmd: Option<String>,

        /// Explicit path to devacp TOML config file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Disable attachment of the embedded devacp-repo MCP server
        #[arg(long)]
        no_mcp: bool,

        /// Transport mode for the embedded devacp-repo MCP server
        #[arg(long, value_enum, value_name = "MODE")]
        mcp_transport: Option<McpTransportMode>,

        /// Bind address for the embedded HTTP MCP server
        #[arg(long, value_name = "ADDR")]
        mcp_bind: Option<String>,

        /// Advertised MCP URL template (supports {port})
        #[arg(long, value_name = "URL")]
        mcp_advertise_url: Option<String>,
    },
    /// List saved devacp sessions for the repository
    Sessions {
        /// Repository or workspace directory
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Explicit path to devacp TOML config file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Commands::McpServe { repo, log_file }) => {
            init_logging(log_file.as_deref(), true)?;
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            mcp::protocol::run_mcp_stdio(repo_ctx).await
        }
        Some(Commands::Check {
            repo,
            agent,
            agent_cmd,
            config,
            no_mcp,
            mcp_transport,
            mcp_bind,
            mcp_advertise_url,
        }) => {
            init_logging(None, false)?;
            run_check(
                repo.as_deref(),
                agent.as_deref(),
                agent_cmd.as_deref(),
                config.as_deref(),
                !no_mcp,
                mcp_transport,
                mcp_bind,
                mcp_advertise_url,
            )
            .await
        }
        Some(Commands::Sessions { repo, config }) => {
            init_logging(None, false)?;
            run_list_sessions(repo.as_deref(), config.as_deref())
        }
        None => {
            init_logging(cli.tui.log_file.as_deref(), false)?;
            let cfg = AppConfig::load(cli.tui.config.as_deref())?;
            let (agent_label, preset) =
                cfg.resolve_agent(cli.tui.agent.as_deref(), cli.tui.agent_cmd.as_deref())?;
            let repo_ctx = RepoContext::discover(cli.tui.repo.as_deref())?;
            let mcp_opts = TuiMcpOptions {
                enabled: cfg.mcp.enabled && !cli.tui.no_mcp,
                transport: cli.tui.mcp_transport.unwrap_or(cfg.mcp.transport),
                bind: cli.tui.mcp_bind.unwrap_or(cfg.mcp.bind),
                advertise_url: cli.tui.mcp_advertise_url.or(cfg.mcp.advertise_url),
            };

            let ui_cfg = TuiUiConfig {
                keybindings: cfg.keybindings,
                theme: cfg.theme,
                status_bar: cfg.status_bar,
            };

            let resume = match cli.tui.resume {
                None => ResumeTarget::None,
                Some(ref id) if id.trim().is_empty() => ResumeTarget::Latest,
                Some(id) => ResumeTarget::Id(id),
            };
            let sess_opts = TuiSessionOptions {
                config: cfg.sessions,
                resume,
                initial_mode: cli.tui.mode,
            };

            tui::runner::run_tui(
                repo_ctx,
                agent_label,
                preset,
                mcp_opts,
                ui_cfg,
                sess_opts,
            )
            .await
        }
    }
}

fn init_logging(log_file: Option<&std::path::Path>, mcp_mode: bool) -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if mcp_mode {
            EnvFilter::new("warn")
        } else {
            EnvFilter::new("info")
        }
    });

    if let Some(path) = log_file {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    } else if mcp_mode {
        // Strictly write logs to stderr in MCP stdio mode; stdout is reserved for JSON-RPC.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .try_init();
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_check(
    repo_path: Option<&std::path::Path>,
    agent: Option<&str>,
    agent_cmd: Option<&str>,
    config_path: Option<&std::path::Path>,
    enable_mcp: bool,
    mcp_transport: Option<McpTransportMode>,
    mcp_bind: Option<String>,
    mcp_advertise_url: Option<String>,
) -> Result<()> {
    let cfg = AppConfig::load(config_path)?;
    let (agent_label, preset) = cfg.resolve_agent(agent, agent_cmd)?;
    let repo_ctx = RepoContext::discover(repo_path)?;
    let mcp_enabled = cfg.mcp.enabled && enable_mcp;
    let transport_mode = mcp_transport.unwrap_or(cfg.mcp.transport);
    let bind_addr = mcp_bind.unwrap_or(cfg.mcp.bind);
    let advertise_url = mcp_advertise_url.or(cfg.mcp.advertise_url);

    println!("Repository root : {}", repo_ctx.root.display());
    println!(
        "Git repository  : {} (branch: {}, HEAD: {})",
        repo_ctx.is_git,
        repo_ctx.branch.as_deref().unwrap_or("-"),
        repo_ctx.head_short.as_deref().unwrap_or("-")
    );
    println!(
        "Agent preset    : {} ({} {})",
        agent_label,
        preset.command,
        preset.args.join(" ")
    );

    let (client, mut rx) = AcpClient::spawn(&preset, &repo_ctx.root)?;
    let stderr_lines = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let stderr_collector = Arc::clone(&stderr_lines);
    let stderr_task = tokio::spawn(async move {
        const MAX_STDERR_LINES: usize = 50;
        while let Some(ev) = rx.recv().await {
            if let AcpEvent::StderrLine(line) = ev {
                let clean = sanitize::sanitize_single_line(&line);
                if !clean.is_empty() {
                    let mut buf = stderr_collector.lock().await;
                    if buf.len() < MAX_STDERR_LINES {
                        buf.push(clean);
                    }
                }
            }
        }
    });

    let init = match client.initialize().await {
        Ok(v) => v,
        Err(err) => {
            let err = report_check_error(err, &stderr_lines).await;
            client.shutdown().await;
            stderr_task.abort();
            return Err(err);
        }
    };
    let agent_name = sanitize::sanitize_single_line(
        init.agent_info
            .as_ref()
            .map(|a| a.name.as_str())
            .unwrap_or("unknown"),
    );
    let agent_version = sanitize::sanitize_single_line(
        init.agent_info
            .as_ref()
            .and_then(|a| a.version.as_deref())
            .unwrap_or(""),
    );
    println!(
        "ACP initialized : {} {} (protocol v{})",
        agent_name,
        agent_version,
        init.protocol_version
    );

    let attached = attach_embedded_mcp(
        &repo_ctx,
        &init,
        mcp_enabled,
        transport_mode,
        &bind_addr,
        advertise_url.as_deref(),
    )
    .await?;
    match &attached.endpoint_url {
        Some(url) => println!("Embedded MCP    : {} ({})", attached.label, url),
        None => println!("Embedded MCP    : {}", attached.label),
    }

    let sess = match client.session_new(&repo_ctx, attached.servers).await {
        Ok(s) => s,
        Err(err) => {
            let err = report_check_error(err, &stderr_lines).await;
            client.shutdown().await;
            if let Some(srv) = attached.http_server {
                srv.shutdown().await;
            }
            stderr_task.abort();
            return Err(err);
        }
    };
    println!("Session created : {}", sanitize::sanitize_single_line(&sess.session_id));
    let (current_mode, available_modes) = sess.resolved_modes();
    if !available_modes.is_empty() {
        let mode_ids: Vec<String> = available_modes
            .iter()
            .map(|m| sanitize::sanitize_single_line(&m.id))
            .collect();
        println!(
            "Modes           : current={} [{}]",
            sanitize::sanitize_single_line(&current_mode),
            mode_ids.join(", ")
        );
    }
    let (current_model, available_models) = sess.resolved_models();
    if !available_models.is_empty() {
        let clean_model = if current_model.is_empty() {
            "-".to_string()
        } else {
            sanitize::sanitize_single_line(&current_model)
        };
        println!(
            "Models          : current={} ({} available)",
            clean_model,
            available_models.len()
        );
    }

    if cfg.sessions.delete_agent_session_on_exit
        && init.supports_session_delete()
        && client.session_delete(sess.session_id.clone()).await.is_ok()
    {
        println!("Agent session   : deleted (session/delete)");
    }

    client.shutdown().await;
    if let Some(srv) = attached.http_server {
        srv.shutdown().await;
    }
    stderr_task.abort();
    Ok(())
}

fn run_list_sessions(
    repo_path: Option<&std::path::Path>,
    config_path: Option<&std::path::Path>,
) -> Result<()> {
    let cfg = AppConfig::load(config_path)?;
    let repo_ctx = RepoContext::discover(repo_path)?;
    let store = SessionStore::from_config(&cfg.sessions);
    let list = store.list_for_repo(&repo_ctx.root)?;
    if list.is_empty() {
        println!("No saved sessions for {}.", repo_ctx.root.display());
        return Ok(());
    }
    println!("Saved sessions for {}:", repo_ctx.root.display());
    for s in list {
        let model = if s.model.is_empty() { "-" } else { &s.model };
        let preview = if s.preview.is_empty() {
            "(no messages)"
        } else {
            &s.preview
        };
        println!(
            "  {}  agent={}  model={}  msgs={}  \"{}\"",
            s.id, s.agent, model, s.message_count, preview
        );
    }
    Ok(())
}

async fn report_check_error(
    err: anyhow::Error,
    stderr_lines: &Arc<tokio::sync::Mutex<Vec<String>>>,
) -> anyhow::Error {
    tokio::time::sleep(Duration::from_millis(50)).await;
    let lines = stderr_lines.lock().await;
    if !lines.is_empty() {
        eprintln!("Agent stderr:");
        for line in lines.iter() {
            eprintln!("  {line}");
        }
    }
    err
}
