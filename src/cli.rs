// SPDX-License-Identifier: GPL-2.0-or-later

use crate::{acp, agents, cli_format, config, mcp, sandbox, sanitize, system, tui, util, worktree};

use crate::acp::boot::{McpAttachOptions, boot_agent_with_mcp};
use crate::acp::client::AcpEvent;
use crate::config::{AppConfig, McpAccessMode, McpConfig, McpTransportMode};
use crate::mcp::tools::{McpStoreContext, McpToolContext};
use crate::refs::{RefRepoRegistry, parse_ref_cli_arg};
use crate::repo::RepoContext;
use crate::sessions::{
    MemorySaveParams, MemorySource, MemorySummary, SessionSort, SessionStore, build_threaded_rows,
};
use crate::tui::runner::{ProjectRuntimeDefaults, TuiMcpOptions, TuiSessionOptions, TuiUiConfig};
use crate::util::{format_unix_datetime, truncate_chars};
use anyhow::{Context, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use std::io::Read;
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

    /// ACP agent preset name from config (default: opencode)
    #[arg(long, value_name = "NAME")]
    agent: Option<String>,

    /// Explicit path to devacprc configuration file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Disable automatic attachment of the embedded devacp-repo MCP server
    #[arg(long)]
    no_mcp: bool,

    /// Transport mode for the embedded devacp-repo MCP server
    #[arg(long, value_enum, value_name = "MODE")]
    mcp_transport: Option<McpTransportMode>,

    /// Access mode for the embedded devacp-repo MCP server (readonly or edit)
    #[arg(long, value_enum, value_name = "ACCESS")]
    mcp_access: Option<McpAccessMode>,

    /// Bind address for the embedded HTTP MCP server (default: 127.0.0.1:0)
    #[arg(long, value_name = "ADDR")]
    mcp_bind: Option<String>,

    /// Advertised MCP URL template (supports {port}, e.g. http://host.containers.internal:{port}/mcp)
    #[arg(long, value_name = "URL")]
    mcp_advertise_url: Option<String>,

    /// Container image (with `git`) used for the isolated MCP worker
    #[arg(long, value_name = "IMAGE")]
    mcp_isolate_image: Option<String>,

    /// Attach read-only reference repository (repeatable, format: NAME=PATH)
    #[arg(long = "ref", value_name = "NAME=PATH")]
    refs: Vec<String>,

    /// Reproducible build/test sandbox preset name from discovered sandbox presets
    #[arg(long = "sandbox", value_name = "NAME")]
    sandbox: Option<String>,
}

impl CommonAgentArgs {
    fn resolve_mcp_options(
        &self,
        cfg: &McpConfig,
        loop_guard: &crate::loop_guard::LoopGuardConfig,
    ) -> TuiMcpOptions {
        TuiMcpOptions {
            enabled: cfg.enabled && !self.no_mcp,
            transport: self.mcp_transport.unwrap_or(cfg.transport),
            access: self.mcp_access.unwrap_or(cfg.access),
            bind: self.mcp_bind.clone().unwrap_or_else(|| cfg.bind.clone()),
            advertise_url: self
                .mcp_advertise_url
                .clone()
                .or_else(|| cfg.advertise_url.clone()),
            isolate_image: self
                .mcp_isolate_image
                .clone()
                .or_else(|| cfg.isolate_image.clone()),
            loop_guard: loop_guard.clone(),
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

    /// Start in the mutt-style Sessions Index instead of opening the current repository directly
    #[arg(long)]
    index: bool,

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

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Optional agent preset label for memory attribution
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,

        /// Optional diagnostic log file (never logs to stdout)
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,

        /// Attach read-only reference repository (repeatable, format: NAME=PATH)
        #[arg(long = "ref", value_name = "NAME=PATH")]
        refs: Vec<String>,

        /// Access mode for the embedded devacp-repo MCP server (readonly or edit)
        #[arg(long, value_enum, value_name = "ACCESS")]
        mcp_access: Option<McpAccessMode>,

        /// Container image (with `git`) used for the isolated MCP worker
        #[arg(long, value_name = "IMAGE")]
        mcp_isolate_image: Option<String>,

        /// Internal mode for the containerized read-only MCP worker process
        #[arg(long, hide = true)]
        worker: bool,

        /// Internal mode for the containerized RW MCP edit-worker process
        #[arg(long, hide = true)]
        edit_worker: bool,

        /// Internal skills directory path for worker mode
        #[arg(long, hide = true, value_name = "PATH")]
        skills_dir: Option<PathBuf>,

        /// Internal host repository path displayed in repo_inspect(overview)
        #[arg(long, hide = true, value_name = "PATH")]
        display_root: Option<PathBuf>,
    },
    /// Verify repository discovery, ACP agent handshake, and embedded MCP attachment
    Check {
        #[command(flatten)]
        common: CommonAgentArgs,

        /// Run ACP authenticate before creating a session (optional method ID; defaults to first advertised method)
        #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "METHOD_ID")]
        authenticate: Option<String>,
    },
    /// Run an agent preset's interactive terminal login command (configured via `login_args`)
    Login {
        /// ACP agent preset name from config (default: default_agent)
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Optional repository path
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,
    },
    /// List saved devacp sessions (or export a session to JSONL)
    Sessions {
        #[command(flatten)]
        list: SessionsListArgs,

        /// Explicit list form (`devacp sessions list`) for consistency with other list commands
        #[command(subcommand)]
        action: Option<SessionsCommands>,
    },
    /// Manage persistent repository-scoped memory notes
    Memory {
        #[command(subcommand)]
        action: MemoryCommands,
    },
    /// Manage linked git worktrees for parallel patchsets
    Ws {
        #[command(subcommand)]
        action: WsCommands,
    },
    /// Open an interactive shell or inspect logs for active/prepared sandboxes
    Sandbox {
        #[command(subcommand)]
        action: SandboxCommands,
    },
    /// Inspect built-in ACP agent recipes and build/upgrade Podman agent images
    Agent {
        #[command(subcommand)]
        action: AgentCommands,
    },
    /// Inspect disk usage and prune stale logs, containers, images, and VM caches
    System {
        #[command(subcommand)]
        action: SystemCommands,
    },
}

#[derive(Debug, Subcommand)]
enum SystemCommands {
    /// Show disk usage across devacp logs, containers, images, and VM caches
    Df {
        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Output format template (placeholders: type, total, active, size, size_bytes, reclaimable, reclaimable_bytes, reclaimable_count; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },
    /// Remove unused devacp job logs, sandbox/build logs, stopped containers, and optional caches
    Prune(SystemPruneArgs),
}

#[derive(Debug, Args)]
struct SystemPruneArgs {
    /// Show what would be removed without deleting anything
    #[arg(long)]
    dry_run: bool,

    /// Skip interactive confirmation prompt
    #[arg(short, long)]
    force: bool,

    /// Also prune heavy caches (sandbox-images, agent-images, vm-snapshots, vm-images)
    #[arg(long)]
    all: bool,

    /// Restrict pruning to specific categories (repeatable)
    #[arg(long, value_enum, value_name = "CATEGORY")]
    only: Vec<system::SystemCategory>,

    /// Prune dangling sandbox job output logs
    #[arg(long)]
    job_logs: bool,

    /// Prune dead sandbox logs and agent build logs
    #[arg(long)]
    logs: bool,

    /// Prune stopped devacp-agent-* and devacp-sandbox-* Podman containers
    #[arg(long)]
    containers: bool,

    /// Prune orphaned QEMU run disks and temp dirs
    #[arg(long)]
    vm_runs: bool,

    /// Prune unused localhost/devacp-prepared:* Podman images
    #[arg(long)]
    sandbox_images: bool,

    /// Prune unused localhost/devacp-agent-* Podman images
    #[arg(long)]
    agent_images: bool,

    /// Prune prepared QEMU qcow2 snapshots
    #[arg(long)]
    vm_snapshots: bool,

    /// Prune downloaded/unpacked QEMU base VM images
    #[arg(long)]
    vm_images: bool,

    /// Only prune items older than DURATION (e.g. 24h, 7d, 2w)
    #[arg(long, value_name = "DURATION")]
    older_than: Option<String>,

    /// Explicit path to devacprc configuration file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

#[derive(Debug, Args, Clone)]
struct SessionsListArgs {
    /// Repository or workspace directory (omit to list across all repositories)
    #[arg(long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// List sessions across all repositories
    #[arg(long)]
    all: bool,

    /// Mutt-style limit query (supports ~a, ~r, ~m, ~b, ~t, and free text)
    #[arg(long, value_name = "QUERY")]
    query: Option<String>,

    /// Export matching session ID (or unique prefix) as JSONL to stdout
    #[arg(long, value_name = "ID")]
    export: Option<String>,

    /// Output format template, e.g. "{id}\t{subject}" (placeholders: id, repo, root, branch, agent, model, mode, title, subject, tags, created, last_update, messages; {{ and }} escape braces; \t \n \r \\ are escapes)
    #[arg(long, value_name = "FORMAT")]
    format: Option<String>,

    /// Explicit path to devacprc configuration file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum SessionsCommands {
    /// List saved sessions (same options as bare `devacp sessions`)
    List(SessionsListArgs),
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    /// List configured agent presets and built-in ACP recipes with availability
    List {
        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Output format template, e.g. "{name}\t{status}" (placeholders: name, runtime, status, source, command; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },
    /// Show details and manual host install command for a built-in ACP recipe
    Show {
        /// Recipe identifier (e.g. opencode, agy, claude, codex, gemini)
        name: String,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Build or upgrade a Podman container image for a built-in ACP recipe
    Build {
        /// Recipe identifier (e.g. opencode, agy, claude, codex, gemini)
        name: String,

        /// Rebuild without layer cache and pull the latest base image
        #[arg(long)]
        upgrade: bool,

        /// Do not write/update the generated <name>-podman.rc preset file
        #[arg(long)]
        no_save: bool,

        /// Print the resolved Containerfile to stdout and exit without building
        #[arg(long)]
        print_containerfile: bool,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum SandboxLogSource {
    All,
    Prepare,
    Console,
    Qemu,
}

#[derive(Debug, Subcommand)]
enum SandboxCommands {
    /// Open an interactive shell inside a running (or preparing) sandbox
    Shell {
        /// Sandbox preset name (omit if only one live sandbox is running)
        name: Option<String>,

        /// Connect as root (QEMU root SSH key or Podman `-u 0`)
        #[arg(long)]
        root: bool,
    },
    /// Show or follow logs (prepare.log, console.log, qemu.stderr.log) for a sandbox
    Logs {
        /// Sandbox preset name (omit if only one sandbox exists)
        name: Option<String>,

        /// Follow log output as new lines are written
        #[arg(short = 'f', long)]
        follow: bool,

        /// Which log file to display
        #[arg(long, value_enum, default_value = "all")]
        source: SandboxLogSource,
    },
    /// List known sandboxes, their live status, and log directories
    List {
        /// Output format template, e.g. "{name}\t{status}" (placeholders: name, status, driver, repo, pid, logs; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum WsCommands {
    /// List linked git worktrees for the current (or --repo) repository
    List {
        /// Repository or worktree path (defaults to CWD)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Output format template, e.g. "{path}\t{branch}" (placeholders: path, head, branch, bare, detached, current; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },
    /// Create a new linked git worktree on a new branch
    New {
        /// Branch name for the new worktree
        name: String,

        /// Starting commit, tag, or branch (defaults to current HEAD)
        #[arg(long, value_name = "REF")]
        base: Option<String>,

        /// Explicit destination directory path (defaults to sibling `<repo>-<name>`)
        #[arg(long, value_name = "PATH")]
        path: Option<PathBuf>,

        /// Source repository or worktree path (defaults to CWD)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum MemoryCommands {
    /// List stored memory notes (across all repos by default, or scoped with --repo)
    List {
        /// Repository or workspace directory (omit to list across all repositories)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// List across all repositories
        #[arg(long)]
        all: bool,

        /// Filter by tag
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,

        /// Mutt-style filter query (~r, ~t, ~k, ~s, ~b, or free text)
        #[arg(long, value_name = "QUERY")]
        query: Option<String>,

        /// Output format template, e.g. "{key}\t{last_update}" (placeholders: id, key, root, repo, src, agent, created, last_update, title, tags, snippet; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Full-text search stored memory notes using FTS5
    Search {
        /// Search query (FTS5)
        query: String,

        /// Repository or workspace directory (omit to search across all repositories)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Search across all repositories
        #[arg(long)]
        all: bool,

        /// Filter by tag
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,

        /// Output format template, e.g. "{key}\t{last_update}" (placeholders: id, key, root, repo, src, agent, created, last_update, title, tags, snippet; {{ and }} escape braces; \t \n \r \\ are escapes)
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Print full content of a memory note for a repository
    Get {
        /// Memory key
        key: String,

        /// Repository or workspace directory (defaults to CWD)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Create or update a memory note for a repository (reads stdin if --content is omitted)
    Set {
        /// Memory key (ASCII [a-z0-9._/-])
        key: String,

        /// Optional short title
        #[arg(long, value_name = "TITLE")]
        title: Option<String>,

        /// Note body (reads bounded stdin if omitted)
        #[arg(long, value_name = "TEXT")]
        content: Option<String>,

        /// Categorization tags (repeatable or comma-separated)
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,

        /// Repository or workspace directory (defaults to CWD)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Delete a memory note by key for a repository
    Rm {
        /// Memory key
        key: String,

        /// Repository or workspace directory (defaults to CWD)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Explicit path to devacprc configuration file
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

pub(crate) async fn run() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Commands::New(args)) => Box::pin(launch_tui(args, true)).await,
        Some(Commands::McpServe {
            repo,
            config,
            agent,
            log_file,
            refs,
            mcp_access,
            mcp_isolate_image,
            worker,
            edit_worker,
            skills_dir,
            display_root,
        }) => {
            init_logging(log_file.as_deref(), true)?;
            if edit_worker {
                let repo_ctx = Arc::new(RepoContext::discover(repo.as_deref())?);
                return mcp::worker::run_edit_worker_stdio(repo_ctx).await;
            }
            let cli_refs = parse_cli_refs(&refs)?;
            if worker {
                let ref_registry = Arc::new(RefRepoRegistry::build(
                    &std::collections::BTreeMap::new(),
                    &cli_refs,
                )?);
                let mut discovered = RepoContext::discover(repo.as_deref())?;
                discovered.display_root = display_root;
                let repo_ctx = Arc::new(discovered);
                let skill_registry = Arc::new(crate::skills::SkillRegistry::discover(
                    skills_dir.as_deref(),
                )?);
                let tool_ctx = McpToolContext {
                    refs: ref_registry,
                    skills: skill_registry,
                    access_mode: McpAccessMode::ReadOnly,
                    ..Default::default()
                };
                return mcp::worker::run_worker_stdio(repo_ctx, tool_ctx).await;
            }
            let cfg = AppConfig::load(config.as_deref())?;
            let ref_registry = Arc::new(RefRepoRegistry::build(&cfg.refs, &cli_refs)?);
            let repo_ctx = Arc::new(RepoContext::discover(repo.as_deref())?);
            let skill_registry = Arc::new(cfg.resolve_effective_skills(Some(repo_ctx.as_ref()))?);
            let access_mode = cfg.resolve_effective_mcp_access(mcp_access, Some(repo_ctx.as_ref()));
            let isolate_image = mcp_isolate_image.or_else(|| cfg.mcp.isolate_image.clone());
            let target_image = mcp::worker::resolve_worker_image(
                isolate_image.as_deref(),
                &cfg.container_build,
                config.as_deref().and_then(std::path::Path::parent),
            )
            .await?;
            let worker_handle = mcp::worker::McpRepoWorker::spawn_with_image(
                &target_image,
                &repo_ctx,
                &ref_registry,
                skill_registry.root(),
            )
            .await?;
            let edit_worker_handle = if access_mode == McpAccessMode::Edit {
                match mcp::worker::McpEditWorker::spawn_with_image(&target_image, &repo_ctx).await {
                    Ok(w) => Some(w),
                    Err(err) => {
                        worker_handle.shutdown().await;
                        return Err(err);
                    }
                }
            } else {
                None
            };
            let store_ctx = build_mcp_store_ctx(&cfg, agent.as_deref().unwrap_or("mcp-stdio"));
            let tool_ctx = McpToolContext {
                store: store_ctx,
                refs: ref_registry,
                skills: skill_registry,
                access_mode,
                loop_guard: cfg.loop_guard.clone(),
                worker: Some(Arc::clone(&worker_handle)),
                edit_worker: edit_worker_handle.as_ref().map(Arc::clone),
                ..Default::default()
            };
            let res = mcp::protocol::run_mcp_stdio(repo_ctx, tool_ctx).await;
            if let Some(ew) = edit_worker_handle {
                ew.shutdown().await;
            }
            worker_handle.shutdown().await;
            res
        }
        Some(Commands::Check {
            common,
            authenticate,
        }) => {
            init_logging(None, false)?;
            run_check(common, authenticate.as_deref()).await
        }
        Some(Commands::Login { agent, config, .. }) => {
            init_logging(None, false)?;
            run_login(agent.as_deref(), config.as_deref())
        }
        Some(Commands::Sessions { list, action }) => {
            init_logging(None, false)?;
            let args = match action {
                Some(SessionsCommands::List(args)) => args,
                None => list,
            };
            run_list_sessions(
                args.repo.as_deref(),
                args.all,
                args.query.as_deref(),
                args.export.as_deref(),
                args.config.as_deref(),
                args.format.as_deref(),
            )
        }
        Some(Commands::Memory { action }) => {
            init_logging(None, false)?;
            run_memory_cli(action)
        }
        Some(Commands::Ws { action }) => {
            init_logging(None, false)?;
            run_ws_cli(action)
        }
        Some(Commands::Sandbox { action }) => {
            init_logging(None, false)?;
            run_sandbox_cli(action).await
        }
        Some(Commands::Agent { action }) => {
            init_logging(None, false)?;
            run_agent_cli(action).await
        }
        Some(Commands::System { action }) => {
            init_logging(None, false)?;
            run_system_cli(action).await
        }
        None => Box::pin(launch_tui(cli.tui, false)).await,
    }
}

async fn launch_tui(args: TuiArgs, force_new: bool) -> Result<()> {
    init_logging(args.log_file.as_deref(), false)?;
    let cfg = AppConfig::load(args.common.config.as_deref())?;
    let cli_refs = parse_cli_refs(&args.common.refs)?;
    let explicit_repo = match args.common.repo.as_deref() {
        Some(p) => Some(RepoContext::discover(Some(p))?),
        None => None,
    };
    let cwd_repo = RepoContext::discover(None).ok();
    let initial_repo = explicit_repo
        .as_ref()
        .or_else(|| cwd_repo.as_ref().filter(|r| r.is_git));
    let ref_registry = Arc::new(cfg.resolve_effective_refs(initial_repo, &cli_refs)?);
    let skill_registry = Arc::new(cfg.resolve_effective_skills(initial_repo)?);
    let cli_sandbox_override = args.common.sandbox.clone();
    let session_defaults = SessionStore::from_config(&cfg.sessions)
        .ok()
        .and_then(|store| {
            store
                .latest_session_defaults(initial_repo.map(|r| r.root.as_path()))
                .ok()
                .flatten()
        })
        .unwrap_or_default();
    let saved_agent = session_defaults
        .agent
        .as_deref()
        .filter(|agent| cfg.agents.contains_key(*agent))
        .map(str::to_string);
    let saved_sandbox = session_defaults
        .sandbox
        .as_deref()
        .filter(|sandbox| cfg.sandboxes.contains_key(*sandbox))
        .map(str::to_string);
    let effective_cli_sandbox = cli_sandbox_override.or(saved_sandbox);
    let resolved_sandbox =
        cfg.resolve_effective_sandbox(effective_cli_sandbox.as_deref(), initial_repo)?;
    let initial_agent = cfg.try_resolve_effective_agent(
        args.common.agent.as_deref(),
        saved_agent.as_deref(),
        initial_repo,
    )?;
    let mut mcp_opts = args.common.resolve_mcp_options(&cfg.mcp, &cfg.loop_guard);
    mcp_opts.access = cfg.resolve_effective_mcp_access(args.common.mcp_access, initial_repo);

    let default_message_format = cfg.resolve_effective_message_format(initial_repo);
    let active_ref = initial_agent.as_ref().map(|(l, p)| (l.as_str(), p));
    let agents = tui::runner::build_agent_catalog(cfg.agents, active_ref);
    let project_defaults = ProjectRuntimeDefaults {
        projects: cfg.projects,
        sandboxes: cfg.sandboxes.clone(),
        default_sandbox: cfg.default_sandbox,
        cli_sandbox: effective_cli_sandbox,
        base_refs: cfg.refs,
        cli_refs,
        base_skills_dir: cfg.skills_dir,
        base_sandbox_allow_commands: cfg.sandbox_allow_commands,
    };
    let ui_cfg = TuiUiConfig {
        keymap: cfg.keymap,
        commands: cfg.commands,
        theme: cfg.theme,
        status_bar: cfg.status_bar,
        show_thoughts: cfg.show_thoughts,
        collapse_tools: cfg.collapse_tools,
        notify_mode: cfg.notify_mode,
        window_title: cfg.window_title,
        mouse: cfg.mouse,
        plan_banner_mode: cfg.plan_banner_mode,
        default_message_format,
        edit_preview_lines: cfg.edit_preview_lines,
        search_preview_lines: cfg.search_preview_lines,
        clipboard_command: cfg.clipboard_command,
        interactive_shell: cfg.interactive_shell,
        agents,
        container_build: cfg.container_build,
        sourced_globs: cfg.sourced_globs,
        sandboxes: cfg.sandboxes,
        loop_guard: cfg.loop_guard,
    };

    let start = tui::runner::resolve_tui_start_mode(
        force_new,
        args.index,
        args.resume.as_deref(),
        explicit_repo,
        cwd_repo.as_ref(),
        args.common.agent.is_some(),
    )?;

    let active_agent_label = initial_agent.as_ref().map(|(label, _)| label.as_str());
    let initial_defaults = tui::runner::InitialSessionDefaults::from_startup(
        args.mode,
        session_defaults,
        active_agent_label,
    );

    let sess_opts = TuiSessionOptions {
        config: cfg.sessions,
        memory: cfg.memory,
        refs: ref_registry,
        skills: skill_registry,
        sandbox: resolved_sandbox,
        project_defaults,
        start,
        initial_defaults,
        cwd_repo,
        config_path: args.common.config.or(cfg.loaded_config_path),
    };

    Box::pin(tui::runner::run_tui(
        initial_agent,
        mcp_opts,
        ui_cfg,
        sess_opts,
    ))
    .await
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

fn run_login(agent: Option<&str>, config: Option<&std::path::Path>) -> Result<()> {
    let cfg = AppConfig::load(config)?;
    let (agent_label, preset) = cfg.resolve_agent(agent)?;
    let ok = acp::launcher::run_agent_login_blocking(&agent_label, &preset)?;
    if !ok {
        return Err(anyhow!(
            "Agent login for '{agent_label}' exited with a non-zero status"
        ));
    }
    Ok(())
}

async fn run_check(common: CommonAgentArgs, authenticate: Option<&str>) -> Result<()> {
    let cfg = AppConfig::load(common.config.as_deref())?;
    let cli_refs = parse_cli_refs(&common.refs)?;
    let repo_ctx = Arc::new(RepoContext::discover(common.repo.as_deref())?);
    let ref_registry = cfg.resolve_effective_refs(Some(repo_ctx.as_ref()), &cli_refs)?;
    let skill_registry = cfg.resolve_effective_skills(Some(repo_ctx.as_ref()))?;
    let resolved_sandbox =
        cfg.resolve_effective_sandbox(common.sandbox.as_deref(), Some(repo_ctx.as_ref()))?;
    let matched_project = cfg.match_project(&repo_ctx).map(|(n, _)| n.to_string());
    let (agent_label, preset) =
        cfg.resolve_effective_agent(common.agent.as_deref(), Some(repo_ctx.as_ref()))?;
    let mut mcp_opts = common.resolve_mcp_options(&cfg.mcp, &cfg.loop_guard);
    mcp_opts.access = cfg.resolve_effective_mcp_access(common.mcp_access, Some(repo_ctx.as_ref()));

    println!("Repository root : {}", repo_ctx.root.display());
    println!(
        "Git repository  : {} (branch: {}, HEAD: {})",
        repo_ctx.is_git,
        repo_ctx.branch.as_deref().unwrap_or("-"),
        repo_ctx.head_short.as_deref().unwrap_or("-")
    );
    if let Some(proj_name) = matched_project {
        println!("Project profile : {proj_name}");
    }
    if !ref_registry.is_empty() {
        for (_, entry) in ref_registry.iter() {
            let desc_suffix = entry
                .description
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            println!(
                "Reference repo  : {} -> {} (ro={}, mount_in_sandbox={}){}",
                entry.name,
                entry.context().root.display(),
                entry.is_read_only(),
                entry.mount_in_sandbox,
                desc_suffix
            );
        }
    }
    if let Some(root) = skill_registry.root() {
        println!(
            "Skills dir      : {} ({} skill(s))",
            root.display(),
            skill_registry.len()
        );
        for (_, entry) in skill_registry.iter() {
            let desc_suffix = if entry.description.is_empty() {
                String::new()
            } else {
                format!(" — {}", entry.description)
            };
            println!(
                "Skill           : {} -> {}{}",
                entry.name,
                entry.dir.display(),
                desc_suffix
            );
        }
    }
    if let Some((sandbox_name, sandbox_cfg)) = &resolved_sandbox {
        let mut os = sandbox_cfg.effective_os().map(str::to_string);
        let mut arch = sandbox_cfg.effective_arch().map(str::to_string);
        if sandbox_cfg.driver == sandbox::SandboxDriverKind::Podman
            && (os.is_none() || arch.is_none())
        {
            let inspected = if let Some(image) = sandbox_cfg.image.as_deref() {
                sandbox::podman::inspect_image_platform(image).await.ok()
            } else if let Some(container) = sandbox_cfg.container.as_deref() {
                sandbox::podman::inspect_container_platform(container)
                    .await
                    .ok()
            } else {
                None
            };
            if let Some((img_os, img_arch)) = inspected {
                if os.is_none() {
                    os = img_os;
                }
                if arch.is_none() {
                    arch = img_arch;
                }
            }
        }
        let sandbox_desc = match sandbox::format_platform(os.as_deref(), arch.as_deref()) {
            Some(plat) => format!("{}, {plat}", sandbox_cfg.driver.as_str()),
            None => sandbox_cfg.driver.as_str().to_string(),
        };
        println!("Sandbox         : {sandbox_name} ({sandbox_desc})");
        if !sandbox_cfg.sandbox_prepare.is_empty() {
            println!(
                "Sandbox prepare : {} step(s) (commit_changes={})",
                sandbox_cfg.sandbox_prepare.len(),
                sandbox_cfg.commit_changes
            );
        }
    }
    let allow_cmds = cfg.resolve_effective_sandbox_allow_commands(Some(repo_ctx.as_ref()));
    if !allow_cmds.is_empty() {
        println!("Sandbox allow   : {} prefix(es)", allow_cmds.len());
    }
    println!(
        "Agent preset    : {} ({} {})",
        agent_label,
        preset.command,
        preset.args.join(" ")
    );

    let mcp_store_ctx = build_mcp_store_ctx(&cfg, &agent_label);
    let tool_ctx = McpToolContext {
        store: mcp_store_ctx,
        refs: Arc::new(ref_registry),
        skills: Arc::new(skill_registry),
        access_mode: mcp_opts.access,
        loop_guard: cfg.loop_guard.clone(),
        ..Default::default()
    };
    let booted = tokio::select! {
        res = boot_agent_with_mcp(
            Arc::clone(&repo_ctx),
            &agent_label,
            &preset,
            McpAttachOptions {
                enabled: mcp_opts.enabled,
                transport: mcp_opts.transport,
                bind: &mcp_opts.bind,
                advertise_url: mcp_opts.advertise_url.as_deref(),
                isolate_image: mcp_opts.isolate_image.as_deref(),
                container_build: Some(&cfg.container_build),
                tool_ctx,
                config_path: common.config.as_deref(),
            },
        ) => res?,
        _ = wait_shutdown_signal() => {
            return Err(anyhow!("Interrupted by signal during ACP check"));
        }
    };

    let client = booted.client;
    let init = booted.init;
    let attached = booted.attached;
    let mut rx = booted.event_rx;

    let stderr_lines = Arc::new(tokio::sync::Mutex::new(
        std::collections::VecDeque::<String>::new(),
    ));
    let stderr_collector = Arc::clone(&stderr_lines);
    let stream_stderr = authenticate.is_some();
    let stderr_task = tokio::spawn(async move {
        const MAX_STDERR_LINES: usize = 50;
        while let Some(ev) = rx.recv().await {
            if let AcpEvent::StderrLine(line) = ev {
                let clean = sanitize::sanitize_single_line(&line);
                if !clean.is_empty() {
                    if stream_stderr {
                        eprintln!("[agent] {clean}");
                    }
                    let mut buf = stderr_collector.lock().await;
                    push_bounded_stderr_line(&mut buf, clean, MAX_STDERR_LINES);
                }
            }
        }
    });

    let agent_name = init
        .agent_info
        .as_ref()
        .and_then(acp::types::AgentInfo::display_name)
        .unwrap_or_else(|| "unknown".to_string());
    let agent_version = sanitize::sanitize_single_line(
        init.agent_info
            .as_ref()
            .and_then(|a| a.version.as_deref())
            .unwrap_or(""),
    );
    println!(
        "ACP initialized : {} {} (protocol v{})",
        agent_name, agent_version, init.protocol_version
    );

    let cap_labels = init.agent_capabilities.summary_labels();
    if !cap_labels.is_empty() {
        println!("Capabilities    : [{}]", cap_labels.join(", "));
    }

    if !init.auth_methods.is_empty() {
        let method_ids: Vec<String> = init
            .auth_methods
            .iter()
            .map(|m| {
                let id = sanitize::sanitize_single_line(&m.id);
                match m.kind.badge() {
                    Some(badge) => format!("{id} ({badge})"),
                    None => id,
                }
            })
            .collect();
        println!("Auth methods    : [{}]", method_ids.join(", "));
    }

    match &attached.endpoint_url {
        Some(url) => println!("Embedded MCP    : {} ({})", attached.label, url),
        None => println!("Embedded MCP    : {}", attached.label),
    }

    if let Some(req_method) = authenticate {
        let auth_action = acp::types::resolve_auth_action(
            req_method,
            &init.auth_methods,
            !preset.login_args.is_empty(),
        );
        let auth_res = match auth_action {
            Ok(acp::types::AuthSelectionAction::RpcAuthenticate(mid)) => {
                println!(
                    "Authenticating  : {} ...",
                    sanitize::sanitize_single_line(&mid)
                );
                tokio::select! {
                    res = client.authenticate(mid) => res,
                    _ = wait_shutdown_signal() => {
                        Err(anyhow!("Interrupted by signal during ACP authenticate"))
                    }
                }
            }
            Ok(acp::types::AuthSelectionAction::RunTerminalLogin { method_id }) => {
                println!(
                    "Authenticating  : {} (terminal login) ...",
                    sanitize::sanitize_single_line(&method_id)
                );
                let login_label = agent_label.clone();
                let login_preset = preset.clone();
                tokio::select! {
                    res = tokio::task::spawn_blocking(move || {
                        acp::launcher::run_agent_login_blocking(&login_label, &login_preset)
                    }) => match res {
                        Ok(Ok(true)) => Ok(()),
                        Ok(Ok(false)) => Err(anyhow!(
                            "Terminal login for '{}' exited with a non-zero status",
                            sanitize::sanitize_single_line(&agent_label)
                        )),
                        Ok(Err(e)) => Err(e),
                        Err(e) => Err(anyhow!("Terminal login task failed: {e}")),
                    },
                    _ = wait_shutdown_signal() => {
                        Err(anyhow!("Interrupted by signal during terminal login"))
                    }
                }
            }
            Ok(acp::types::AuthSelectionAction::NeedsTerminalLoginInstruction { method_id }) => {
                Err(anyhow!(acp::types::format_terminal_login_instruction(
                    &method_id,
                    &agent_label
                )))
            }
            Err(e) => Err(e),
        };
        if let Err(err) = auth_res {
            let err = report_check_error(
                err,
                &stderr_lines,
                attached
                    .server
                    .as_ref()
                    .map(crate::mcp::http::EmbeddedHttpMcp::request_count),
            )
            .await;
            client.shutdown().await;
            if let Some(srv) = attached.server {
                srv.shutdown().await;
            }
            stderr_task.abort();
            return Err(err);
        }
        println!("Authenticated   : ok");
    }

    let sess = tokio::select! {
        res = client.session_new(&repo_ctx, attached.servers) => match res {
            Ok(s) => s,
            Err(err) => {
                let needs_auth_hint = authenticate.is_none()
                    && acp::types::is_auth_required_error(&err);
                let err = report_check_error(
                    err,
                    &stderr_lines,
                    attached
                        .server
                        .as_ref()
                        .map(crate::mcp::http::EmbeddedHttpMcp::request_count),
                )
                .await;
                if needs_auth_hint {
                    let all_terminal = !init.auth_methods.is_empty()
                        && init.auth_methods.iter().all(|m| m.kind.is_terminal());
                    if !preset.login_args.is_empty() {
                        eprintln!(
                            "Hint: run 'devacp login --agent {agent_label}' (or open the TUI) to authenticate."
                        );
                    } else if all_terminal {
                        eprintln!(
                            "Hint: agent requires interactive terminal login; configure 'login_args' for '{agent_label}' or log in directly in a terminal."
                        );
                    } else {
                        eprintln!(
                            "Hint: run 'devacp check --authenticate' or open the TUI to authenticate via ACP."
                        );
                    }
                }
                client.shutdown().await;
                if let Some(srv) = attached.server {
                    srv.shutdown().await;
                }
                stderr_task.abort();
                return Err(err);
            }
        },
        _ = wait_shutdown_signal() => {
            client.shutdown().await;
            if let Some(srv) = attached.server {
                srv.shutdown().await;
            }
            stderr_task.abort();
            return Err(anyhow!("Interrupted by signal during ACP check"));
        }
    };
    println!(
        "Session created : {}",
        sanitize::sanitize_single_line(&sess.session_id)
    );
    if !sess.available_modes.is_empty() {
        let mode_ids: Vec<String> = sess
            .available_modes
            .iter()
            .map(|m| sanitize::sanitize_single_line(&m.id))
            .collect();
        println!(
            "Modes           : current={} [{}]",
            sanitize::sanitize_single_line(&sess.current_mode),
            mode_ids.join(", ")
        );
    }
    if !sess.available_models.is_empty() {
        let clean_model = if sess.current_model.is_empty() {
            "-".to_string()
        } else {
            sanitize::sanitize_single_line(&sess.current_model)
        };
        println!(
            "Models          : current={} ({} available)",
            clean_model,
            sess.available_models.len()
        );
    }

    if cfg.sessions.delete_agent_session_on_exit
        && init.supports_session_delete()
        && client.session_delete(sess.session_id.clone()).await.is_ok()
    {
        println!("Agent session   : deleted (session/delete)");
    }

    client.shutdown().await;
    if let Some(srv) = attached.server {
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
    format: Option<&str>,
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
    if list.is_empty() && format.is_none() {
        match &repo_ctx {
            Some(r) => println!("No saved sessions for {}.", r.root.display()),
            None => println!("No saved sessions."),
        }
        return Ok(());
    }

    let rows = build_threaded_rows(list, SessionSort::Threads);
    if format.is_some() {
        return cli_format::print_rows(&rows, format, SESSION_FORMAT_VARS, |name, row| {
            let s = &row.summary;
            match name {
                "id" => s.id.clone(),
                "repo" => s.repo_name.clone(),
                "root" => s.repo_root.clone(),
                "branch" => s.git_branch.clone(),
                "agent" => s.agent.clone(),
                "model" => s.model.clone(),
                "mode" => s.mode.clone(),
                "title" => s.title.clone(),
                "subject" => s.display_subject().to_string(),
                "tags" => s.tags.join(","),
                "created" => format_unix_datetime(s.created_ts),
                "last_update" => format_unix_datetime(s.updated_ts),
                "messages" => s.message_count.to_string(),
                _ => String::new(),
            }
        });
    }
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

/// Placeholder names accepted in `devacp sessions ... --format` templates.
const SESSION_FORMAT_VARS: &[&str] = &[
    "id",
    "repo",
    "root",
    "branch",
    "agent",
    "model",
    "mode",
    "title",
    "subject",
    "tags",
    "created",
    "last_update",
    "messages",
];

fn build_mcp_store_ctx(cfg: &AppConfig, agent_label: &str) -> Option<McpStoreContext> {
    if !cfg.sessions.enabled && !cfg.memory.enabled {
        return None;
    }
    let store = SessionStore::from_config(&cfg.sessions).ok()?;
    Some(McpStoreContext::with_agent_label(
        store,
        cfg.sessions.enabled,
        cfg.memory.clone(),
        agent_label,
    ))
}

fn run_memory_cli(action: MemoryCommands) -> Result<()> {
    match action {
        MemoryCommands::List {
            repo,
            all,
            tag,
            query,
            format,
            config,
        } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let store = SessionStore::from_config(&cfg.sessions)?;
            let repo_ctx = resolve_optional_repo(repo.as_deref(), all)?;
            let list = store.list_memories_filtered(
                repo_ctx.as_ref().map(|r| r.root.as_path()),
                &crate::sessions::MemoryFilter {
                    filter_query: query.as_deref(),
                    tag: tag.as_deref(),
                    body: None,
                },
            )?;
            print_memory_table(&list, repo_ctx.as_ref(), format.as_deref())?;
            Ok(())
        }
        MemoryCommands::Search {
            query,
            repo,
            all,
            tag,
            format,
            config,
        } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let store = SessionStore::from_config(&cfg.sessions)?;
            let repo_ctx = resolve_optional_repo(repo.as_deref(), all)?;
            let list = store.list_memories_filtered(
                repo_ctx.as_ref().map(|r| r.root.as_path()),
                &crate::sessions::MemoryFilter {
                    filter_query: None,
                    tag: tag.as_deref(),
                    body: Some(&query),
                },
            )?;
            print_memory_table(&list, repo_ctx.as_ref(), format.as_deref())?;
            Ok(())
        }
        MemoryCommands::Get { key, repo, config } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let store = SessionStore::from_config(&cfg.sessions)?;
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            let entry = store.get_memory(&repo_ctx.root, &key)?.ok_or_else(|| {
                anyhow!(
                    "Memory note '{key}' not found for {}",
                    repo_ctx.root.display()
                )
            })?;
            let s = &entry.summary;
            println!("Key     : {}", s.key);
            println!("Repo    : {} ({})", s.repo_name, s.repo_root);
            println!("Source  : {} ({})", s.source.as_str(), s.agent);
            println!("Updated : {}", format_unix_datetime(s.updated_ts));
            println!(
                "Tags    : {}",
                if s.tags.is_empty() {
                    "-".into()
                } else {
                    s.tags.join(", ")
                }
            );
            if !s.title.is_empty() {
                println!("Title   : {}", s.title);
            }
            println!("\n{}", entry.content);
            Ok(())
        }
        MemoryCommands::Set {
            key,
            title,
            content,
            tags,
            repo,
            config,
        } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let store = SessionStore::from_config(&cfg.sessions)?;
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            let body = match content {
                Some(c) => c,
                None => {
                    let cap = cfg.memory.max_memory_bytes.saturating_add(1);
                    let mut buf = Vec::new();
                    std::io::stdin().take(cap as u64).read_to_end(&mut buf)?;
                    String::from_utf8(buf)
                        .map_err(|_| anyhow!("Stdin memory content must be valid UTF-8"))?
                }
            };
            let saved = store.save_memory(&MemorySaveParams {
                repo_root: repo_ctx.root.to_string_lossy().into_owned(),
                repo_name: repo_ctx.repo_name(),
                key,
                title: title.unwrap_or_default(),
                content: body,
                source: MemorySource::User,
                agent: "cli".to_string(),
                tags,
                max_memories_per_repo: cfg.memory.max_memories_per_repo,
                max_memory_bytes: cfg.memory.max_memory_bytes,
            })?;
            println!(
                "Saved memory '{}' for {} ({} bytes).",
                saved.summary.key,
                saved.summary.repo_name,
                saved.content.len()
            );
            Ok(())
        }
        MemoryCommands::Rm { key, repo, config } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let store = SessionStore::from_config(&cfg.sessions)?;
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            if store.delete_memory(&repo_ctx.root, &key)? {
                println!("Deleted memory '{key}' for {}.", repo_ctx.root.display());
            } else {
                println!("Memory '{key}' not found for {}.", repo_ctx.root.display());
            }
            Ok(())
        }
    }
}

/// Placeholder names accepted in `devacp ws list --format` templates.
const WS_FORMAT_VARS: &[&str] = &["path", "head", "branch", "bare", "detached", "current"];

fn run_ws_cli(action: WsCommands) -> Result<()> {
    match action {
        WsCommands::List { repo, format } => {
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            let entries = worktree::list_worktrees(&repo_ctx)?;
            if entries.is_empty() && format.is_none() {
                println!("No worktrees found for {}.", repo_ctx.root.display());
                return Ok(());
            }
            if format.is_some() {
                return cli_format::print_rows(
                    &entries,
                    format.as_deref(),
                    WS_FORMAT_VARS,
                    |name, e| {
                        let current = if std::fs::canonicalize(&e.path)
                            .unwrap_or_else(|_| e.path.clone())
                            == repo_ctx.root
                        {
                            "yes"
                        } else {
                            "no"
                        };
                        match name {
                            "path" => e.path.display().to_string(),
                            "head" => e.head.clone().unwrap_or_default(),
                            "branch" => e.branch.clone().unwrap_or_default(),
                            "bare" => if e.is_bare { "yes" } else { "no" }.to_string(),
                            "detached" => if e.is_detached { "yes" } else { "no" }.to_string(),
                            "current" => current.to_string(),
                            _ => String::new(),
                        }
                    },
                );
            }
            for e in &entries {
                let canon_entry = std::fs::canonicalize(&e.path).unwrap_or_else(|_| e.path.clone());
                let mark = if canon_entry == repo_ctx.root {
                    "*"
                } else {
                    " "
                };
                let state = if e.is_bare {
                    "(bare)".to_string()
                } else if let Some(ref b) = e.branch {
                    format!("[{b}]")
                } else if e.is_detached {
                    "(detached HEAD)".to_string()
                } else {
                    String::new()
                };
                let head_short = e
                    .head
                    .as_deref()
                    .map(|h| h.chars().take(12).collect::<String>())
                    .unwrap_or_else(|| "-".to_string());
                println!("{mark} {}  {head_short}  {state}", e.path.display());
            }
            Ok(())
        }
        WsCommands::New {
            name,
            base,
            path,
            repo,
        } => {
            let repo_ctx = RepoContext::discover(repo.as_deref())?;
            let created =
                worktree::create_worktree(&repo_ctx, &name, base.as_deref(), path.as_deref())?;
            println!(
                "Created worktree on branch '{name}' at {}",
                created.display()
            );
            Ok(())
        }
    }
}

fn parse_cli_refs(raw: &[String]) -> Result<Vec<(String, PathBuf)>> {
    raw.iter().map(|s| parse_ref_cli_arg(s)).collect()
}

fn resolve_optional_repo(
    repo_path: Option<&std::path::Path>,
    all: bool,
) -> Result<Option<RepoContext>> {
    if all {
        Ok(None)
    } else if let Some(p) = repo_path {
        Ok(Some(RepoContext::discover(Some(p))?))
    } else {
        Ok(None)
    }
}

fn print_memory_table(
    list: &[MemorySummary],
    repo_ctx: Option<&RepoContext>,
    format: Option<&str>,
) -> Result<()> {
    if list.is_empty() && format.is_none() {
        match repo_ctx {
            Some(r) => println!("No memory notes for {}.", r.root.display()),
            None => println!("No memory notes."),
        }
        return Ok(());
    }
    if let Some(fmt) = format {
        cli_format::print_rows(list, Some(fmt), MEMORY_FORMAT_VARS, |name, m| match name {
            "id" => m.id.to_string(),
            "key" => m.key.clone(),
            "root" => m.repo_root.clone(),
            "repo" => m.repo_name.clone(),
            "src" => m.source.as_str().to_string(),
            "agent" => m.agent.clone(),
            "created" => format_unix_datetime(m.created_ts),
            "last_update" | "updated" => format_unix_datetime(m.updated_ts),
            "title" => m.title.clone(),
            "tags" => m.tags.join(","),
            "snippet" => m.snippet.clone(),
            _ => String::new(),
        })?;
        return Ok(());
    }
    println!(
        "{:<24} {:<16} {:<14} {:<6}  TITLE",
        "KEY", "UPDATED", "REPO", "SRC"
    );
    for m in list {
        let tag_suffix = if m.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", m.tags.join(","))
        };
        println!(
            "{:<24} {:<16} {:<14} {:<6}  {}{}",
            truncate_chars(&m.key, 24),
            format_unix_datetime(m.updated_ts),
            truncate_chars(&m.repo_name, 14),
            m.source.as_str(),
            m.display_title(),
            tag_suffix,
        );
    }
    Ok(())
}

/// Placeholder names accepted in `devacp memory list/search --format` templates.
const MEMORY_FORMAT_VARS: &[&str] = &[
    "id",
    "key",
    "root",
    "repo",
    "src",
    "agent",
    "created",
    "last_update",
    "updated",
    "title",
    "tags",
    "snippet",
];

fn resolve_live_sandbox(name: Option<&str>) -> Result<sandbox::inspect::SandboxRuntimeInfo> {
    if let Some(target) = name {
        return sandbox::inspect::load_live_runtime_info(target)?.ok_or_else(|| {
            let dir_hint = sandbox::inspect::sandbox_state_dir(target)
                .ok()
                .filter(|d| d.is_dir())
                .map(|d| format!(" (logs: {})", d.display()))
                .unwrap_or_default();
            anyhow!("Sandbox '{target}' has no live runtime{dir_hint}")
        });
    }

    let live: Vec<_> = sandbox::inspect::list_sandbox_entries()
        .into_iter()
        .filter_map(|(_, _, info)| info)
        .collect();
    match live.as_slice() {
        [] => Err(anyhow!(
            "No live sandboxes found (run `devacp sandbox list` to inspect log directories)."
        )),
        [single] => Ok(single.clone()),
        many => {
            let names: Vec<&str> = many.iter().map(|i| i.name.as_str()).collect();
            Err(anyhow!(
                "Multiple live sandboxes active ({}); specify one: `devacp sandbox shell <NAME>`",
                names.join(", ")
            ))
        }
    }
}

fn resolve_sandbox_log_dir(name: Option<&str>) -> Result<(String, PathBuf)> {
    if let Some(target) = name {
        let dir = sandbox::inspect::sandbox_state_dir(target)?;
        if !dir.is_dir() {
            return Err(anyhow!(
                "No logs found for sandbox '{target}' (expected directory {})",
                dir.display()
            ));
        }
        return Ok((target.to_string(), dir));
    }

    let entries = sandbox::inspect::list_sandbox_entries();
    let live: Vec<_> = entries
        .iter()
        .filter(|(_, _, info)| info.is_some())
        .collect();
    if let [(n, dir, _)] = live.as_slice() {
        return Ok((n.clone(), dir.clone()));
    }
    if let [(n, dir, _)] = entries.as_slice() {
        return Ok((n.clone(), dir.clone()));
    }
    if entries.is_empty() {
        return Err(anyhow!(
            "No sandbox logs found under {}",
            sandbox::inspect::sandboxes_state_root().display()
        ));
    }
    let names: Vec<&str> = entries.iter().map(|(n, _, _)| n.as_str()).collect();
    Err(anyhow!(
        "Multiple sandboxes have logs ({}); specify one: `devacp sandbox logs <NAME>`",
        names.join(", ")
    ))
}

fn sandbox_log_targets(
    state_dir: &std::path::Path,
    source: SandboxLogSource,
) -> Vec<(&'static str, PathBuf)> {
    match source {
        SandboxLogSource::Prepare => vec![(
            "prepare.log",
            sandbox::inspect::sandbox_prepare_log(state_dir),
        )],
        SandboxLogSource::Console => vec![(
            "console.log",
            sandbox::inspect::sandbox_console_log(state_dir),
        )],
        SandboxLogSource::Qemu => vec![(
            "qemu.stderr.log",
            sandbox::inspect::sandbox_qemu_stderr_log(state_dir),
        )],
        SandboxLogSource::All => vec![
            (
                "prepare.log",
                sandbox::inspect::sandbox_prepare_log(state_dir),
            ),
            (
                "console.log",
                sandbox::inspect::sandbox_console_log(state_dir),
            ),
            (
                "qemu.stderr.log",
                sandbox::inspect::sandbox_qemu_stderr_log(state_dir),
            ),
        ],
    }
}

struct StreamLogOutcome {
    wrote_any: bool,
    ended_with_newline: bool,
}

fn stream_new_log_bytes(
    path: &std::path::Path,
    offset: &mut u64,
    writer: &mut impl std::io::Write,
    header: Option<&str>,
) -> StreamLogOutcome {
    use std::io::{Read, Seek, SeekFrom};

    let mut outcome = StreamLogOutcome {
        wrote_any: false,
        ended_with_newline: false,
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return outcome;
    };
    let Ok(meta) = file.metadata() else {
        return outcome;
    };
    let len = meta.len();
    if len < *offset {
        *offset = 0;
    }
    if len == *offset {
        return outcome;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return outcome;
    }

    let mut carry: Vec<u8> = Vec::with_capacity(4);
    let mut buf = [0u8; 8192];
    let mut header_written = false;
    while let Ok(n) = file.read(&mut buf) {
        if n == 0 {
            break;
        }
        let Some(chunk) = buf.get(..n) else {
            break;
        };
        let combined_storage;
        let slice = if carry.is_empty() {
            chunk
        } else {
            let mut tmp = Vec::with_capacity(carry.len() + chunk.len());
            tmp.extend_from_slice(&carry);
            tmp.extend_from_slice(chunk);
            carry.clear();
            combined_storage = tmp;
            combined_storage.as_slice()
        };
        let valid_len = crate::util::trim_incomplete_utf8_tail(slice);
        if valid_len > 0
            && let Some(valid) = slice.get(..valid_len)
        {
            if !header_written {
                if let Some(hdr) = header {
                    let _ = writer.write_all(hdr.as_bytes());
                }
                header_written = true;
            }
            let text = String::from_utf8_lossy(valid);
            let _ = writer.write_all(text.as_bytes());
            *offset = offset.saturating_add(valid_len as u64);
            outcome.wrote_any = true;
            outcome.ended_with_newline = valid.ends_with(b"\n");
        }
        if valid_len < slice.len()
            && let Some(tail) = slice.get(valid_len..)
        {
            carry.extend_from_slice(tail);
        }
    }
    if outcome.wrote_any {
        let _ = writer.flush();
    }
    outcome
}

#[cfg(test)]
fn read_new_log_bytes(path: &std::path::Path, offset: &mut u64) -> Option<String> {
    let mut out = Vec::new();
    let res = stream_new_log_bytes(path, offset, &mut out, None);
    res.wrote_any
        .then(|| String::from_utf8_lossy(&out).into_owned())
}

/// Placeholder names accepted in `devacp sandbox list --format` templates.
const SANDBOX_FORMAT_VARS: &[&str] = &["name", "status", "driver", "repo", "pid", "logs"];

fn sandbox_driver_name(info: &sandbox::inspect::SandboxRuntimeInfo) -> &'static str {
    match info.endpoint {
        sandbox::inspect::SandboxEndpoint::Qemu { .. } => "qemu",
        sandbox::inspect::SandboxEndpoint::Podman { .. } => "podman",
        sandbox::inspect::SandboxEndpoint::Ssh { .. } => "ssh",
    }
}

async fn run_sandbox_cli(action: SandboxCommands) -> Result<()> {
    match action {
        SandboxCommands::List { format } => {
            let entries = sandbox::inspect::list_sandbox_entries();
            if entries.is_empty() && format.is_none() {
                println!(
                    "No sandbox state directories under {}.",
                    sandbox::inspect::sandboxes_state_root().display()
                );
                return Ok(());
            }
            if format.is_some() {
                return cli_format::print_rows(
                    &entries,
                    format.as_deref(),
                    SANDBOX_FORMAT_VARS,
                    |name, entry| {
                        let (sb_name, dir, live) = entry;
                        match name {
                            "name" => sb_name.clone(),
                            "status" => live
                                .as_ref()
                                .map(|info| info.phase.clone())
                                .unwrap_or_else(|| "stopped".to_string()),
                            "driver" => live
                                .as_ref()
                                .map(|info| sandbox_driver_name(info).to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            "repo" => live
                                .as_ref()
                                .map(|info| info.repo_root.display().to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            "pid" => live
                                .as_ref()
                                .map(|info| info.pid.to_string())
                                .unwrap_or_default(),
                            "logs" => dir.display().to_string(),
                            _ => String::new(),
                        }
                    },
                );
            }
            println!(
                "{:<18} {:<12} {:<8} {:<24} LOGS",
                "NAME", "STATUS", "DRIVER", "REPO"
            );
            for (name, dir, live) in &entries {
                if let Some(info) = live {
                    println!(
                        "{:<18} {:<12} {:<8} {:<24} {}",
                        name,
                        info.phase,
                        sandbox_driver_name(info),
                        truncate_chars(&info.repo_root.display().to_string(), 24),
                        dir.display()
                    );
                } else {
                    println!(
                        "{:<18} {:<12} {:<8} {:<24} {}",
                        name,
                        "stopped",
                        "-",
                        "-",
                        dir.display()
                    );
                }
            }
            Ok(())
        }
        SandboxCommands::Shell { name, root } => {
            let info = resolve_live_sandbox(name.as_deref())?;
            let cfg = AppConfig::load(None)?;
            let run_as = if root {
                sandbox::SandboxExecUser::Root
            } else {
                sandbox::SandboxExecUser::User
            };
            let (program, args) = sandbox::inspect::build_interactive_shell_command(
                &info.endpoint,
                cfg.interactive_shell.as_deref(),
                run_as,
            )?;
            eprintln!(
                "Connecting to sandbox '{}' ({}, as {})...",
                info.name,
                info.phase,
                run_as.as_str()
            );
            let status = std::process::Command::new(&program)
                .args(&args)
                .status()
                .with_context(|| format!("Failed to start interactive shell '{program}'"))?;
            if let Some(code) = status.code()
                && code != 0
                && code != 130
            {
                std::process::exit(code);
            }
            Ok(())
        }
        SandboxCommands::Logs {
            name,
            follow,
            source,
        } => {
            let (sb_name, state_dir) = resolve_sandbox_log_dir(name.as_deref())?;
            let targets = sandbox_log_targets(&state_dir, source);
            let mut offsets: Vec<(&'static str, PathBuf, u64)> = targets
                .into_iter()
                .map(|(label, p)| (label, p, 0))
                .collect();
            let multiple_logs = offsets.len() > 1;
            let mut last_printed_label: Option<&'static str> = None;

            let mut stdout = std::io::stdout();
            for (label, path, off) in &mut offsets {
                let hdr = multiple_logs
                    .then(|| format!("==> {sb_name}/{label} ({}) <==\n", path.display()));
                let res = stream_new_log_bytes(path, off, &mut stdout, hdr.as_deref());
                if res.wrote_any {
                    if !res.ended_with_newline {
                        let _ = std::io::Write::write_all(&mut stdout, b"\n");
                        let _ = std::io::Write::flush(&mut stdout);
                    }
                    last_printed_label = Some(label);
                }
            }
            if !follow {
                if last_printed_label.is_none() {
                    println!(
                        "No log data written yet in {} (check `devacp sandbox logs -f {sb_name}`).",
                        state_dir.display()
                    );
                }
                return Ok(());
            }

            let shutdown = wait_shutdown_signal();
            tokio::pin!(shutdown);
            loop {
                for (label, path, off) in &mut offsets {
                    let hdr = (multiple_logs && last_printed_label != Some(*label))
                        .then(|| format!("==> {sb_name}/{label} <==\n"));
                    let res = stream_new_log_bytes(path, off, &mut stdout, hdr.as_deref());
                    if res.wrote_any {
                        last_printed_label = Some(*label);
                    }
                }
                tokio::select! {
                    _ = &mut shutdown => break,
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                }
            }
            Ok(())
        }
    }
}

fn push_bounded_stderr_line(
    buf: &mut std::collections::VecDeque<String>,
    line: String,
    cap: usize,
) {
    if cap == 0 {
        return;
    }
    while buf.len() >= cap {
        buf.pop_front();
    }
    buf.push_back(line);
}

async fn report_check_error(
    err: anyhow::Error,
    stderr_lines: &Arc<tokio::sync::Mutex<std::collections::VecDeque<String>>>,
    http_mcp_requests: Option<u64>,
) -> anyhow::Error {
    tokio::time::sleep(Duration::from_millis(50)).await;
    if let Some(reqs) = http_mcp_requests {
        eprintln!("Embedded MCP    : {reqs} HTTP request(s) received");
    }
    let lines = stderr_lines.lock().await;
    if !lines.is_empty() {
        eprintln!("Agent stderr:");
        for line in lines.iter() {
            eprintln!("  {line}");
        }
    }
    err
}

async fn wait_shutdown_signal() {
    let mut sigterm = util::SigtermWatcher::new();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
}

/// Placeholder names accepted in `devacp agent list --format` templates.
const AGENT_FORMAT_VARS: &[&str] = &["name", "runtime", "status", "source", "command"];

async fn run_agent_cli(action: AgentCommands) -> Result<()> {
    match action {
        AgentCommands::List { config, format } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let configured: std::collections::BTreeMap<String, config::AgentPreset> =
                cfg.agents.into_iter().collect();
            let snap = agents::probe::probe_podman_images().await;
            let catalog = agents::probe::build_unified_agent_catalog(
                &configured,
                &cfg.container_build,
                Some(&snap),
            );
            if format.is_some() {
                return cli_format::print_rows(
                    &catalog,
                    format.as_deref(),
                    AGENT_FORMAT_VARS,
                    |name, entry| match name {
                        "name" => entry.name.clone(),
                        "runtime" => entry.runtime.as_str().to_string(),
                        "status" => entry.status.as_str().to_string(),
                        "source" => if entry.configured { "config" } else { "recipe" }.to_string(),
                        "command" => entry.command_summary.clone(),
                        _ => String::new(),
                    },
                );
            }
            println!(
                "{:<20} {:<8} {:<10} {:<10} COMMAND / IMAGE",
                "NAME", "RUNTIME", "STATUS", "SOURCE"
            );
            for entry in catalog {
                let source = if entry.configured { "config" } else { "recipe" };
                println!(
                    "{:<20} {:<8} {:<10} {:<10} {}",
                    entry.name,
                    entry.runtime.as_str(),
                    entry.status.as_str(),
                    source,
                    entry.command_summary
                );
            }
            Ok(())
        }
        AgentCommands::Show { name, config } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let recipe = agents::recipes::AgentRecipe::find(&name).ok_or_else(|| {
                let ids: Vec<&str> = agents::recipes::AgentRecipe::all()
                    .iter()
                    .map(|r| r.id)
                    .collect();
                anyhow!(
                    "Unknown agent recipe '{name}'. Available: {}",
                    ids.join(", ")
                )
            })?;
            let config_dir = cfg.loaded_config_path.as_deref().and_then(|p| p.parent());
            let rendered =
                agents::builder::resolve_containerfile(recipe, &cfg.container_build, config_dir)?;
            println!("Recipe:        {}", recipe.id);
            println!("Description:   {}", recipe.description);
            println!("Install:       {}", recipe.install.as_str());
            println!("Command:       {}", recipe.bin);
            println!("ACP args:      {}", recipe.acp_args.join(" "));
            if !recipe.login_args.is_empty() {
                println!("Login args:    {}", recipe.login_args.join(" "));
            }
            if !recipe.dirs.is_empty() {
                let dirs: Vec<String> = recipe
                    .dirs
                    .iter()
                    .map(|d| {
                        if d.read_only {
                            format!("{} (ro)", d.path)
                        } else {
                            d.path.to_string()
                        }
                    })
                    .collect();
                println!("Dirs:          {}", dirs.join(", "));
            }
            println!("Podman image:  {}", recipe.image_name(&cfg.container_build));
            println!("Containerfile: {}", rendered.source.display_label());
            Ok(())
        }
        AgentCommands::Build {
            name,
            upgrade,
            no_save,
            print_containerfile,
            config,
        } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let recipe = agents::recipes::AgentRecipe::find(&name).ok_or_else(|| {
                let ids: Vec<&str> = agents::recipes::AgentRecipe::all()
                    .iter()
                    .map(|r| r.id)
                    .collect();
                anyhow!(
                    "Unknown agent recipe '{name}'. Available: {}",
                    ids.join(", ")
                )
            })?;
            let effective_cfg_path = config.as_deref().or(cfg.loaded_config_path.as_deref());
            let config_dir = effective_cfg_path
                .and_then(|p| p.parent())
                .map(PathBuf::from);
            if print_containerfile {
                let rendered = agents::builder::resolve_containerfile(
                    recipe,
                    &cfg.container_build,
                    config_dir.as_deref(),
                )?;
                print!("{}", rendered.content);
                return Ok(());
            }

            let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
            let printer = tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    println!("{line}");
                }
            });
            let outcome = agents::builder::build_agent_image(
                recipe,
                &cfg.container_build,
                agents::builder::BuildOptions {
                    upgrade,
                    config_dir,
                },
                tx,
                None,
            )
            .await?;
            let _ = printer.await;
            println!(
                "Built {} ({}). Log: {}",
                outcome.image,
                outcome.source.display_label(),
                outcome.log_path.display()
            );

            let preset = recipe.to_preset(config::AgentRuntime::Podman, &cfg.container_build);
            acp::launcher::ensure_agent_dirs_exist(&preset)?;

            if !no_save {
                let (preset_name, _, persisted) = agents::persist::load_or_persist_recipe_preset(
                    recipe,
                    config::AgentRuntime::Podman,
                    &cfg.container_build,
                    agents::persist::PersistTarget {
                        config_path: config.as_deref(),
                        sourced_globs: &cfg.sourced_globs,
                    },
                )?;
                match persisted {
                    agents::persist::PersistOutcome::LoadedExisting(p) => {
                        println!(
                            "Preset '{preset_name}' already exists at {} (left unmodified).",
                            p.display()
                        );
                    }
                    agents::persist::PersistOutcome::CreatedFile(p) => {
                        println!("Saved preset '{preset_name}' to {}.", p.display());
                    }
                    agents::persist::PersistOutcome::AppendedToConfig(p) => {
                        println!("Appended preset '{preset_name}' to {}.", p.display());
                    }
                }
            }
            Ok(())
        }
    }
}

const SYSTEM_DF_FORMAT_VARS: &[&str] = &[
    "type",
    "total",
    "active",
    "size",
    "size_bytes",
    "reclaimable",
    "reclaimable_bytes",
    "reclaimable_count",
];

fn resolve_prune_categories(
    args: &SystemPruneArgs,
) -> std::collections::BTreeSet<system::SystemCategory> {
    use system::SystemCategory;
    let mut cats = std::collections::BTreeSet::new();
    for c in &args.only {
        cats.insert(*c);
    }
    if args.job_logs {
        cats.insert(SystemCategory::JobLogs);
    }
    if args.logs {
        cats.insert(SystemCategory::Logs);
    }
    if args.containers {
        cats.insert(SystemCategory::Containers);
    }
    if args.vm_runs {
        cats.insert(SystemCategory::VmRuns);
    }
    if args.sandbox_images {
        cats.insert(SystemCategory::SandboxImages);
    }
    if args.agent_images {
        cats.insert(SystemCategory::AgentImages);
    }
    if args.vm_snapshots {
        cats.insert(SystemCategory::VmSnapshots);
    }
    if args.vm_images {
        cats.insert(SystemCategory::VmImages);
    }
    if args.all {
        for c in SystemCategory::all() {
            cats.insert(c);
        }
    } else if cats.is_empty() {
        for c in SystemCategory::all() {
            if c.is_default_prune() {
                cats.insert(c);
            }
        }
    }
    cats
}

async fn run_system_cli(action: SystemCommands) -> Result<()> {
    use std::io::{IsTerminal, Write};

    match action {
        SystemCommands::Df { config, format } => {
            let cfg = AppConfig::load(config.as_deref())?;
            let paths = system::SystemPaths::from_config(&cfg);
            let podman = system::load_podman_inventory().await?;
            let rows = system::collect_disk_usage(&paths, &podman, std::time::SystemTime::now())?;
            if format.is_some() {
                return cli_format::print_rows(
                    &rows,
                    format.as_deref(),
                    SYSTEM_DF_FORMAT_VARS,
                    |name, r| match name {
                        "type" => r.category.as_str().to_string(),
                        "total" => r.total_count.to_string(),
                        "active" => r.active_count.to_string(),
                        "size" => util::format_bytes(r.total_bytes),
                        "size_bytes" => r.total_bytes.to_string(),
                        "reclaimable" => util::format_bytes(r.reclaimable_bytes),
                        "reclaimable_bytes" => r.reclaimable_bytes.to_string(),
                        "reclaimable_count" => r.reclaimable_count.to_string(),
                        _ => String::new(),
                    },
                );
            }
            println!(
                "{:<16} {:>7} {:>7} {:>12} {:>12}",
                "TYPE", "TOTAL", "ACTIVE", "SIZE", "RECLAIMABLE"
            );
            let mut sum_bytes = 0u64;
            let mut sum_reclaim = 0u64;
            for r in &rows {
                sum_bytes = sum_bytes.saturating_add(r.total_bytes);
                sum_reclaim = sum_reclaim.saturating_add(r.reclaimable_bytes);
                println!(
                    "{:<16} {:>7} {:>7} {:>12} {:>12}",
                    r.category.as_str(),
                    r.total_count,
                    r.active_count,
                    util::format_bytes(r.total_bytes),
                    util::format_bytes(r.reclaimable_bytes),
                );
            }
            println!(
                "{:<16} {:>7} {:>7} {:>12} {:>12}",
                "TOTAL",
                "",
                "",
                util::format_bytes(sum_bytes),
                util::format_bytes(sum_reclaim),
            );
            if !podman.available {
                eprintln!("Note: podman not found; container and image usage omitted.");
            }
            Ok(())
        }
        SystemCommands::Prune(args) => {
            let cfg = AppConfig::load(args.config.as_deref())?;
            let paths = system::SystemPaths::from_config(&cfg);
            let older_than = match args.older_than.as_deref() {
                Some(raw) => Some(system::parse_duration_spec(raw)?),
                None => None,
            };
            let categories = resolve_prune_categories(&args);
            let podman = system::load_podman_inventory().await?;
            let plan = system::build_prune_plan(
                &paths,
                &podman,
                &system::PruneOptions {
                    categories,
                    older_than,
                },
                std::time::SystemTime::now(),
            )?;
            if plan.items.is_empty() {
                println!("Nothing to prune.");
                if !plan.skipped_active.is_empty() {
                    let parts: Vec<String> = plan
                        .skipped_active
                        .iter()
                        .map(|(c, n)| format!("{}={n}", c.as_str()))
                        .collect();
                    println!("Protected active items: {}", parts.join(", "));
                }
                return Ok(());
            }

            let mut by_cat: std::collections::BTreeMap<system::SystemCategory, (usize, u64)> =
                std::collections::BTreeMap::new();
            for item in &plan.items {
                let entry = by_cat.entry(item.category).or_insert((0, 0));
                entry.0 += 1;
                entry.1 = entry.1.saturating_add(item.size_bytes);
            }
            println!("Planned removals:");
            for (cat, (count, bytes)) in &by_cat {
                println!(
                    "  {:<16} {:>4} item(s)  {}",
                    cat.as_str(),
                    count,
                    util::format_bytes(*bytes)
                );
            }
            const MAX_LISTED_ITEMS: usize = 30;
            for item in plan.items.iter().take(MAX_LISTED_ITEMS) {
                println!(
                    "    - [{}] {} ({})",
                    item.category.as_str(),
                    item.label,
                    util::format_bytes(item.size_bytes)
                );
            }
            if plan.items.len() > MAX_LISTED_ITEMS {
                println!(
                    "    ... and {} more item(s)",
                    plan.items.len() - MAX_LISTED_ITEMS
                );
            }
            println!(
                "Total reclaimable: {} ({} item(s))",
                util::format_bytes(plan.total_bytes()),
                plan.items.len()
            );

            if args.dry_run {
                println!("Dry run: no files, containers, or images were removed.");
                return Ok(());
            }
            if !args.force {
                if !std::io::stdin().is_terminal() {
                    return Err(anyhow!(
                        "Refusing to prune non-interactively without --force (or pass --dry-run to preview)"
                    ));
                }
                print!("Proceed? [y/N] ");
                let _ = std::io::stdout().flush();
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                let ans = answer.trim().to_ascii_lowercase();
                if !matches!(ans.as_str(), "y" | "yes") {
                    println!("Aborted.");
                    return Ok(());
                }
            }

            let report = system::execute_prune_plan(&plan).await;
            println!(
                "Reclaimed {} ({} item(s) removed).",
                util::format_bytes(report.reclaimed_bytes),
                report.removed_count
            );
            if !report.errors.is_empty() {
                for err in &report.errors {
                    eprintln!("Error: {err}");
                }
                return Err(anyhow!(
                    "Prune completed with {} error(s)",
                    report.errors.len()
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/cli.rs"]
mod tests;
