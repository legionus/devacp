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
mod util;

use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
use crate::config::{AppConfig, McpConfig, McpTransportMode};
use crate::repo::RepoContext;
use crate::sessions::{SessionSort, SessionStore, build_threaded_rows};
use crate::tui::runner::{
    ResumeTarget, TuiMcpOptions, TuiSessionOptions, TuiStartMode, TuiUiConfig,
};
use crate::util::{format_unix_datetime, truncate_chars};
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
struct CommonAgentArgs {
    /// Repository or workspace directory (filters Sessions Index; defaults to CWD for new/check)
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
}

impl CommonAgentArgs {
    fn resolve_mcp_options(&self, cfg: &McpConfig) -> TuiMcpOptions {
        TuiMcpOptions {
            enabled: cfg.enabled && !self.no_mcp,
            transport: self.mcp_transport.unwrap_or(cfg.transport),
            bind: self.mcp_bind.clone().unwrap_or_else(|| cfg.bind.clone()),
            advertise_url: self
                .mcp_advertise_url
                .clone()
                .or_else(|| cfg.advertise_url.clone()),
        }
    }
}

#[derive(Debug, Args)]
struct TuiArgs {
    #[command(flatten)]
    common: CommonAgentArgs,

    /// Initial ACP mode (e.g. default, accept-edits, auto, plan)
    #[arg(long, value_name = "MODE")]
    mode: Option<String>,

    /// Resume a previous devacp session (latest for repo if ID omitted)
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "ID")]
    resume: Option<String>,

    /// Write diagnostic logs to a file instead of stderr
    #[arg(long, value_name = "PATH")]
    log_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start a new interactive chat session directly (skipping the Sessions Index)
    New(TuiArgs),
    /// Run the embedded MCP stdio server (`devacp-repo`) for a repository
    McpServe {
        /// Repository or workspace directory
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Explicit path to devacp TOML config file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Optional diagnostic log file (never logs to stdout)
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
    },
    /// Verify repository discovery, ACP agent handshake, and embedded MCP attachment
    Check {
        #[command(flatten)]
        common: CommonAgentArgs,
    },
    /// List saved devacp sessions (or export a session to JSONL)
    Sessions {
        /// Repository or workspace directory (omit to list across all repositories)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// List sessions across all repositories
        #[arg(long)]
        all: bool,

        /// Mutt-style limit query (supports ~a, ~r, ~m, ~b, and free text)
        #[arg(long, value_name = "QUERY")]
        query: Option<String>,

        /// Export matching session ID (or unique prefix) as JSONL to stdout
        #[arg(long, value_name = "ID")]
        export: Option<String>,

        /// Explicit path to devacp TOML config file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Commands::New(args)) => launch_tui(args, true).await,
        Some(Commands::McpServe {
            repo,
            config,
            log_file,
        }) => {
            init_logging(log_file.as_deref(), true)?;
            let cfg = AppConfig::load(config.as_deref())?;
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            let store = if cfg.sessions.enabled {
                SessionStore::from_config(&cfg.sessions).ok()
            } else {
                None
            };
            mcp::protocol::run_mcp_stdio(repo_ctx, store).await
        }
        Some(Commands::Check { common }) => {
            init_logging(None, false)?;
            run_check(common).await
        }
        Some(Commands::Sessions {
            repo,
            all,
            query,
            export,
            config,
        }) => {
            init_logging(None, false)?;
            run_list_sessions(
                repo.as_deref(),
                all,
                query.as_deref(),
                export.as_deref(),
                config.as_deref(),
            )
        }
        None => launch_tui(cli.tui, false).await,
    }
}

async fn launch_tui(args: TuiArgs, force_new: bool) -> Result<()> {
    init_logging(args.log_file.as_deref(), false)?;
    let cfg = AppConfig::load(args.common.config.as_deref())?;
    let (agent_label, preset) =
        cfg.resolve_agent(args.common.agent.as_deref(), args.common.agent_cmd.as_deref())?;
    let explicit_repo = match args.common.repo.as_deref() {
        Some(p) => Some(RepoContext::discover(Some(p))?),
        None => None,
    };
    let cwd_repo = RepoContext::discover(None).ok();
    let mcp_opts = args.common.resolve_mcp_options(&cfg.mcp);

    let ui_cfg = TuiUiConfig {
        keybindings: cfg.keybindings,
        theme: cfg.theme,
        status_bar: cfg.status_bar,
    };

    let start = if force_new {
        let repo = match explicit_repo {
            Some(r) => r,
            None => RepoContext::discover(None)?,
        };
        TuiStartMode::NewSession { repo }
    } else if let Some(ref raw_resume) = args.resume {
        let target = if raw_resume.trim().is_empty() {
            ResumeTarget::Latest
        } else {
            ResumeTarget::Id(raw_resume.clone())
        };
        TuiStartMode::ResumeSession {
            repo: explicit_repo,
            target,
        }
    } else {
        TuiStartMode::Index {
            initial_repo: explicit_repo,
        }
    };

    let sess_opts = TuiSessionOptions {
        config: cfg.sessions,
        start,
        initial_mode: args.mode,
        cwd_repo,
        config_path: args.common.config,
    };

    tui::runner::run_tui(agent_label, preset, mcp_opts, ui_cfg, sess_opts).await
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

async fn run_check(common: CommonAgentArgs) -> Result<()> {
    let cfg = AppConfig::load(common.config.as_deref())?;
    let (agent_label, preset) =
        cfg.resolve_agent(common.agent.as_deref(), common.agent_cmd.as_deref())?;
    let repo_ctx = RepoContext::discover(common.repo.as_deref())?;
    let mcp_opts = common.resolve_mcp_options(&cfg.mcp);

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

    let mcp_store = if cfg.sessions.enabled {
        SessionStore::from_config(&cfg.sessions).ok()
    } else {
        None
    };

    let attached = attach_embedded_mcp(
        &repo_ctx,
        &init,
        mcp_opts.enabled,
        mcp_opts.transport,
        &mcp_opts.bind,
        mcp_opts.advertise_url.as_deref(),
        mcp_store,
        common.config.as_deref(),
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
    all: bool,
    query: Option<&str>,
    export: Option<&str>,
    config_path: Option<&std::path::Path>,
) -> Result<()> {
    let cfg = AppConfig::load(config_path)?;
    let store = SessionStore::from_config(&cfg.sessions)?;
    let repo_ctx = if all {
        None
    } else if let Some(p) = repo_path {
        Some(RepoContext::discover(Some(p))?)
    } else {
        None
    };

    if let Some(export_query) = export {
        let sid = store.resolve_session(
            repo_ctx.as_ref().map(|r| r.root.as_path()),
            Some(export_query),
        )?;
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        return store.export_jsonl(&sid, &mut handle);
    }

    let list = store.list_sessions(
        repo_ctx.as_ref().map(|r| r.root.as_path()),
        query.unwrap_or(""),
    )?;
    if list.is_empty() {
        match &repo_ctx {
            Some(r) => println!("No saved sessions for {}.", r.root.display()),
            None => println!("No saved sessions."),
        }
        return Ok(());
    }

    let rows = build_threaded_rows(list, SessionSort::Threads);
    println!(
        "{:<19} {:<16} {:<14} {:<18} {:>4}  SUBJECT",
        "ID", "UPDATED", "REPO", "AGENT/MODEL", "MSGS"
    );
    for row in rows {
        let s = &row.summary;
        let agent_model = if s.model.is_empty() {
            s.agent.clone()
        } else {
            format!("{}/{}", s.agent, s.model)
        };
        let tag_suffix = if s.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", s.tags.join(","))
        };
        println!(
            "{:<19} {:<16} {:<14} {:<18} {:>4}  {}{}{}",
            s.id,
            format_unix_datetime(s.updated_ts),
            truncate_chars(&s.repo_name, 14),
            truncate_chars(&agent_model, 18),
            s.message_count,
            row.tree_prefix,
            s.display_subject(),
            tag_suffix,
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
