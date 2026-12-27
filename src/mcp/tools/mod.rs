// SPDX-License-Identifier: GPL-2.0-or-later

//! Embedded MCP tool registry dispatching read-only navigation, git, storage,
//! edit, and sandbox execution requests.

mod git;
mod repo;
mod sandbox;
mod skills;
mod store;

use crate::checkpoint::CheckpointManager;
use crate::config::{McpAccessMode, MemoryConfig};
use crate::loop_guard::{
    LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX, LoopGuardConfig, LoopVerdict, ReadOnlyLoopTracker,
    is_mutating_tool, is_tracked_read_only_tool,
};
use crate::mcp::edit::{
    RepoApplyPatchArgs, RepoDeleteFileArgs, RepoEditArgs, RepoMoveFileArgs, RepoWriteFileArgs,
};
use crate::mcp::gate::{DenyAllGate, McpPermissionGate};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::{SandboxDriverKind, SharedSandbox, new_shared_sandbox};
use crate::sanitize::sanitize_single_line;
use crate::sessions::SessionStore;
use crate::skills::SkillRegistry;
use crate::tool_display::{
    McpToolEvent, ToolDisplay, ToolDisplayBody, fingerprint_json_args, fingerprint_output_prefix,
    format_mcp_arg_summary,
};
use crate::util::truncate_chars;
pub(crate) use git::{
    RepoGitBlameArgs, RepoGitCommitArgs, RepoGitDiffArgs, RepoGitLogArgs, RepoGitRefsArgs,
    RepoGitShowArgs, RepoGitStatusArgs,
};
pub(crate) use repo::{
    RepoOverviewArgs, RepoReadBatchArgs, RepoReadContextArgs, RepoRefsListArgs,
    RepoRelatedFilesArgs, RepoSearchArgs, RepoSymbolsArgs, RepoTreeArgs,
};
pub(crate) use sandbox::{
    DEFAULT_SANDBOX_EXEC_APPROVAL_WAIT, DEFAULT_SANDBOX_EXEC_RUN_WAIT,
    DEFAULT_SANDBOX_JOB_STATUS_WAIT, SandboxExecArgs, SandboxInfoArgs, SandboxJobIdArgs,
    SandboxJobOutputArgs, SandboxJobStatusArgs,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
pub(crate) use skills::{SkillListArgs, SkillReadArgs};
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
pub(crate) use store::{
    RepoMemoryDeleteArgs, RepoMemoryGetArgs, RepoMemoryListArgs, RepoMemorySaveArgs,
    RepoMemorySearchArgs, RepoSessionReadArgs, RepoSessionSearchArgs,
};

const MAX_READ_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolAnnotations {
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
}

impl ToolAnnotations {
    pub(crate) const fn read_only() -> Self {
        Self {
            read_only_hint: true,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        }
    }

    pub(crate) const fn mutating_destructive() -> Self {
        Self {
            read_only_hint: false,
            destructive_hint: true,
            idempotent_hint: false,
            open_world_hint: false,
        }
    }

    pub(crate) const fn mutating_idempotent(destructive: bool) -> Self {
        Self {
            read_only_hint: false,
            destructive_hint: destructive,
            idempotent_hint: true,
            open_world_hint: false,
        }
    }

    pub(crate) const fn sandbox_exec() -> Self {
        Self {
            read_only_hint: false,
            destructive_hint: true,
            idempotent_hint: false,
            open_world_hint: true,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ToolDescriptor {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub annotations: ToolAnnotations,
}

#[derive(Debug)]
pub(crate) enum ToolError {
    UnknownTool(String),
    InvalidArgs(String),
    Execution(String),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolError::UnknownTool(n) => write!(f, "Unknown tool: {n}"),
            ToolError::InvalidArgs(msg) => write!(f, "Invalid arguments: {msg}"),
            ToolError::Execution(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ToolError {}

#[derive(Clone)]
pub(crate) struct McpStoreContext {
    pub store: SessionStore,
    pub sessions_enabled: bool,
    pub memory: MemoryConfig,
    pub agent_label: Arc<std::sync::RwLock<String>>,
    pub current_session_id: Arc<std::sync::RwLock<Option<String>>>,
}

impl McpStoreContext {
    pub(crate) fn with_agent_label(
        store: SessionStore,
        sessions_enabled: bool,
        memory: MemoryConfig,
        agent_label: impl Into<String>,
    ) -> Self {
        Self {
            store,
            sessions_enabled,
            memory,
            agent_label: Arc::new(std::sync::RwLock::new(agent_label.into())),
            current_session_id: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    pub(crate) fn current_agent_label(&self) -> String {
        self.agent_label
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub(crate) fn set_agent_label(&self, label: &str) {
        if let Ok(mut g) = self.agent_label.write() {
            *g = label.to_string();
        }
    }

    pub(crate) fn current_session_id(&self) -> Option<String> {
        self.current_session_id.read().ok().and_then(|g| g.clone())
    }

    pub(crate) fn set_current_session_id(&self, session_id: Option<&str>) {
        if let Ok(mut g) = self.current_session_id.write() {
            *g = session_id.map(str::to_string);
        }
    }
}

#[derive(Clone)]
pub(crate) struct McpToolContext {
    pub store: Option<McpStoreContext>,
    pub refs: Arc<RefRepoRegistry>,
    pub skills: Arc<SkillRegistry>,
    pub access_mode: McpAccessMode,
    pub permission_gate: Arc<dyn McpPermissionGate>,
    pub checkpoints: Option<Arc<tokio::sync::Mutex<CheckpointManager>>>,
    pub sandbox: SharedSandbox,
    pub job_outputs_dir: Option<PathBuf>,
    pub sandbox_exec_approval_wait: Duration,
    pub sandbox_exec_run_wait: Duration,
    pub sandbox_job_status_wait: Duration,
    pub loop_guard: LoopGuardConfig,
    pub tool_event_tx: Option<tokio::sync::mpsc::UnboundedSender<McpToolEvent>>,
}

impl Default for McpToolContext {
    fn default() -> Self {
        Self {
            store: None,
            refs: Arc::new(RefRepoRegistry::default()),
            skills: Arc::new(SkillRegistry::default()),
            access_mode: McpAccessMode::ReadOnly,
            permission_gate: Arc::new(DenyAllGate),
            checkpoints: None,
            sandbox: new_shared_sandbox(None),
            job_outputs_dir: None,
            sandbox_exec_approval_wait: DEFAULT_SANDBOX_EXEC_APPROVAL_WAIT,
            sandbox_exec_run_wait: DEFAULT_SANDBOX_EXEC_RUN_WAIT,
            sandbox_job_status_wait: DEFAULT_SANDBOX_JOB_STATUS_WAIT,
            loop_guard: LoopGuardConfig::default(),
            tool_event_tx: None,
        }
    }
}

/// Read-only `devacp-repo` MCP tools tracked by the loop guard and rendered
/// with compact read-only headers in the TUI.
pub(crate) const READ_ONLY_MCP_TOOLS: &[&str] = &[
    "repo_overview",
    "repo_tree",
    "repo_search",
    "repo_symbols",
    "repo_read_context",
    "repo_read_batch",
    "repo_git_status",
    "repo_git_diff",
    "repo_git_show",
    "repo_git_log",
    "repo_git_blame",
    "repo_git_refs",
    "repo_related_files",
    "repo_refs_list",
    "skill_list",
    "skill_read",
    "repo_session_search",
    "repo_session_read",
    "repo_memory_list",
    "repo_memory_get",
    "repo_memory_search",
    "sandbox_info",
    "sandbox_job_output",
];

/// Repository file-editing MCP tools gated by approval and rendered with diff previews.
pub(crate) const EDIT_MCP_TOOLS: &[&str] = &[
    "repo_write_file",
    "repo_edit",
    "repo_apply_patch",
    "repo_delete_file",
    "repo_move_file",
];

/// State-mutating `devacp-repo` MCP tools that reset the read-only loop window.
pub(crate) const MUTATING_MCP_TOOLS: &[&str] = &[
    "repo_write_file",
    "repo_edit",
    "repo_apply_patch",
    "repo_delete_file",
    "repo_move_file",
    "repo_git_commit",
    "sandbox_exec",
    "sandbox_job_cancel",
    "repo_memory_save",
    "repo_memory_delete",
];

/// Complete canonical list of `devacp-repo` MCP tool names.
pub(crate) const ALL_MCP_TOOLS: &[&str] = &[
    "repo_overview",
    "repo_tree",
    "repo_search",
    "repo_symbols",
    "repo_read_context",
    "repo_read_batch",
    "repo_git_status",
    "repo_git_diff",
    "repo_git_show",
    "repo_git_log",
    "repo_git_blame",
    "repo_git_refs",
    "repo_related_files",
    "repo_refs_list",
    "skill_list",
    "skill_read",
    "repo_session_search",
    "repo_session_read",
    "repo_memory_list",
    "repo_memory_get",
    "repo_memory_search",
    "repo_write_file",
    "repo_edit",
    "repo_apply_patch",
    "repo_delete_file",
    "repo_move_file",
    "repo_git_commit",
    "sandbox_info",
    "sandbox_exec",
    "sandbox_job_status",
    "sandbox_job_output",
    "sandbox_job_cancel",
    "repo_memory_save",
    "repo_memory_delete",
];

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, tail) = s.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

/// Normalize an ACP tool-call `title` (or raw tool identifier) to its
/// canonical `devacp-repo` MCP tool name when possible, stripping client
/// wrapper prefixes (`"MCP Tool ..."`) and server prefixes (`devacp-repo_`,
/// `mcp__devacp-repo__`, etc.).
pub(crate) fn normalize_mcp_tool_title(title: &str) -> &str {
    let mut s = title.trim();

    if let Some(rest) = strip_ascii_prefix_ignore_case(s, "mcp tool")
        && rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == ':')
    {
        let after_ws = rest.trim_start();
        let after_sep = after_ws
            .strip_prefix(':')
            .or_else(|| after_ws.strip_prefix('-'))
            .unwrap_or(after_ws)
            .trim_start();
        if !after_sep.is_empty() {
            s = after_sep;
        }
    }

    for prefix in [
        "mcp__devacp-repo__",
        "devacp-repo::",
        "devacp-repo_",
        "devacp-repo/",
        "devacp-repo:",
        "devacp-repo.",
        "devacp-repo ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            let trimmed = rest.trim_start();
            if !trimmed.is_empty() {
                s = trimmed;
            }
            break;
        }
    }

    if ALL_MCP_TOOLS.contains(&s) {
        return s;
    }

    if !s.chars().any(char::is_whitespace)
        && let Some(tool) = ALL_MCP_TOOLS
            .iter()
            .copied()
            .filter(|&tool| {
                s.strip_suffix(tool)
                    .is_some_and(|prefix| prefix.ends_with(['_', '/', ':', '.']))
            })
            .max_by_key(|t| t.len())
    {
        return tool;
    }

    s
}

/// Return the canonical `devacp-repo` MCP tool name if `raw` normalizes to a
/// known tool in [`ALL_MCP_TOOLS`].
pub(crate) fn canonical_mcp_tool_name(raw: &str) -> Option<&'static str> {
    let normalized = normalize_mcp_tool_title(raw);
    ALL_MCP_TOOLS.iter().copied().find(|&t| t == normalized)
}

pub(super) struct ToolExecOutput {
    pub text: String,
    pub display: ToolDisplay,
    pub status_override: Option<String>,
    pub job_id: Option<String>,
    pub is_job_status_poll: bool,
}

impl ToolExecOutput {
    pub(super) fn simple(text: String, display: ToolDisplay) -> Self {
        Self {
            text,
            display,
            status_override: None,
            job_id: None,
            is_job_status_poll: false,
        }
    }

    pub(super) fn text_only(tool: &str, text: String) -> Self {
        Self::simple(text, ToolDisplay::minimal(tool))
    }
}

pub(crate) struct ToolRegistry {
    repo: Arc<RepoContext>,
    refs: Arc<RefRepoRegistry>,
    skills: Arc<SkillRegistry>,
    store_ctx: Option<McpStoreContext>,
    access_mode: McpAccessMode,
    permission_gate: Arc<dyn McpPermissionGate>,
    checkpoints: Option<Arc<tokio::sync::Mutex<CheckpointManager>>>,
    sandbox: SharedSandbox,
    job_outputs_dir: PathBuf,
    sandbox_exec_approval_wait: Duration,
    sandbox_exec_run_wait: Duration,
    sandbox_job_status_wait: Duration,
    call_count: Arc<AtomicU64>,
    loop_tracker: Mutex<ReadOnlyLoopTracker>,
    tool_event_tx: Option<tokio::sync::mpsc::UnboundedSender<McpToolEvent>>,
}

struct ActiveSandboxHandle {
    name: String,
    driver: SandboxDriverKind,
    allow_root: bool,
    platform: crate::sandbox::SandboxPlatform,
    session: Arc<tokio::sync::Mutex<crate::sandbox::SandboxSession>>,
    jobs: Arc<crate::sandbox::jobs::SandboxJobRegistry>,
}

impl ToolRegistry {
    #[cfg(test)]
    pub(crate) fn new(repo: RepoContext) -> Self {
        Self::with_context(repo, None)
    }

    #[cfg(test)]
    pub(crate) fn with_context(repo: RepoContext, store_ctx: Option<McpStoreContext>) -> Self {
        Self::with_tool_context(
            Arc::new(repo),
            McpToolContext {
                store: store_ctx,
                ..Default::default()
            },
        )
    }

    pub(crate) fn with_tool_context(repo: Arc<RepoContext>, ctx: McpToolContext) -> Self {
        Self {
            repo,
            refs: ctx.refs,
            skills: ctx.skills,
            store_ctx: ctx.store,
            access_mode: ctx.access_mode,
            permission_gate: ctx.permission_gate,
            checkpoints: ctx.checkpoints,
            sandbox: ctx.sandbox,
            job_outputs_dir: ctx
                .job_outputs_dir
                .unwrap_or_else(crate::sessions::default_job_outputs_dir),
            sandbox_exec_approval_wait: ctx.sandbox_exec_approval_wait,
            sandbox_exec_run_wait: ctx.sandbox_exec_run_wait,
            sandbox_job_status_wait: ctx.sandbox_job_status_wait,
            call_count: Arc::new(AtomicU64::new(0)),
            loop_tracker: Mutex::new(ReadOnlyLoopTracker::new(ctx.loop_guard)),
            tool_event_tx: ctx.tool_event_tx,
        }
    }

    fn emit_tool_event(&self, ev: McpToolEvent) {
        if let Some(tx) = &self.tool_event_tx {
            let _ = tx.send(ev);
        }
    }

    fn emit_result(
        &self,
        name: &str,
        normalized_args: &Value,
        res: Result<ToolExecOutput, ToolError>,
    ) -> Result<String, ToolError> {
        let args_hash = fingerprint_json_args(normalized_args);
        match res {
            Ok(mut exec) => {
                if exec.display.summary.is_none()
                    && !matches!(exec.display.body, ToolDisplayBody::Command { .. })
                {
                    exec.display.summary = format_mcp_arg_summary(name, normalized_args);
                }
                let output_hash = Some(fingerprint_output_prefix(&exec.text));
                self.emit_tool_event(McpToolEvent {
                    status_override: exec.status_override,
                    args_hash,
                    output_hash,
                    job_id: exec.job_id,
                    is_job_status_poll: exec.is_job_status_poll,
                    display: exec.display,
                });
                Ok(exec.text)
            }
            Err(err) => {
                let err_msg = err.to_string();
                self.emit_tool_event(McpToolEvent {
                    status_override: Some("failed".to_string()),
                    args_hash,
                    output_hash: Some(fingerprint_output_prefix(&err_msg)),
                    job_id: None,
                    is_job_status_poll: false,
                    display: ToolDisplay::with_summary(
                        name,
                        format_mcp_arg_summary(name, normalized_args),
                    ),
                });
                Err(err)
            }
        }
    }

    fn apply_read_only_loop_guard(
        &self,
        name: &str,
        args_val: &Value,
        mut result: Result<ToolExecOutput, ToolError>,
    ) -> Result<ToolExecOutput, ToolError> {
        if let Ok(exec_out) = &mut result
            && let Ok(mut guard) = self.loop_tracker.lock()
        {
            let (verdict, _) = guard.record_read_only(name, args_val, &exec_out.text);
            match verdict {
                LoopVerdict::Allow => {}
                LoopVerdict::Warn { count, ago } => {
                    exec_out.text = format!(
                        "{LOOP_WARN_PREFIX} identical call #{count} to '{name}' ({ago} calls ago) with unchanged output. Avoid repeating the same read-only query.\n\n{}",
                        exec_out.text
                    );
                }
                LoopVerdict::Block { count } => {
                    result = Err(ToolError::Execution(format!(
                        "{LOOP_ERROR_PREFIX} '{name}' was called {count} times in the last window with identical arguments and unchanged output, with no intervening edits or sandbox_exec runs. Stop repeating this call; use information already in context, broaden/change your query, or ask the user."
                    )));
                }
            }
        }
        result
    }

    fn reset_loop_tracker(&self) {
        if let Ok(mut guard) = self.loop_tracker.lock() {
            guard.reset();
        }
    }

    async fn read_active_sandbox(&self) -> Result<ActiveSandboxHandle, ToolError> {
        let guard = self.sandbox.read().await;
        let Some(active) = guard.as_ref() else {
            return Err(ToolError::Execution(
                "No sandbox is currently selected; pick one with Ctrl+S or pass --sandbox"
                    .to_string(),
            ));
        };
        Ok(ActiveSandboxHandle {
            name: active.name.clone(),
            driver: active.driver,
            allow_root: active.allow_root,
            platform: active.platform.load(),
            session: Arc::clone(&active.session),
            jobs: Arc::clone(&active.jobs),
        })
    }

    fn resolve_read_repo(&self, selector: Option<&str>) -> Result<&RepoContext, ToolError> {
        let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(&self.repo);
        };
        if raw.eq_ignore_ascii_case("primary") {
            return Ok(&self.repo);
        }
        self.refs
            .get(raw)
            .map(|entry| entry.context().as_ref())
            .ok_or_else(|| {
                let available: Vec<&str> = self.refs.iter().map(|(k, _)| k).collect();
                if available.is_empty() {
                    ToolError::InvalidArgs(format!(
                        "Unknown reference repository '{raw}'. No reference repositories are attached"
                    ))
                } else {
                    ToolError::InvalidArgs(format!(
                        "Unknown reference repository '{raw}'. Available: {}",
                        available.join(", ")
                    ))
                }
            })
    }

    fn session_store_enabled(&self) -> Option<&SessionStore> {
        self.store_ctx
            .as_ref()
            .filter(|c| c.sessions_enabled)
            .map(|c| &c.store)
    }

    fn memory_ctx_enabled(&self) -> Option<&McpStoreContext> {
        self.store_ctx.as_ref().filter(|c| c.memory.enabled)
    }

    fn memory_ctx_writable(&self) -> Option<&McpStoreContext> {
        self.store_ctx
            .as_ref()
            .filter(|c| c.memory.enabled && c.memory.allow_agent_write)
    }

    pub(crate) fn call_count_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.call_count)
    }

    #[cfg(test)]
    pub(crate) fn call_count(&self) -> u64 {
        self.call_count.load(Ordering::Relaxed)
    }

    /// Build dynamic server `instructions` advertising only the capabilities
    /// currently enabled in this registry instance.
    pub(crate) fn instructions(&self) -> String {
        let mut steps = vec![
            "orient with repo_overview or repo_tree before any code change".to_string(),
            "locate code with repo_search and repo_symbols".to_string(),
            "read only targeted sections via repo_read_context or repo_read_batch".to_string(),
            "inspect git state and history with repo_git_status, repo_git_diff, repo_git_show, repo_git_log, repo_git_blame, repo_git_refs, and repo_related_files".to_string(),
        ];
        if !self.refs.is_empty() {
            steps.push(
                "call repo_refs_list and pass repo=\"<name>\" to read-only tools to inspect attached reference repositories".to_string(),
            );
        }
        if !self.skills.is_empty() {
            steps.push(
                "call skill_list and skill_read to load configured devacp skills (skill scripts and assets are mounted read-only at /skills/<name> in podman/qemu sandboxes)".to_string(),
            );
        }
        if self.memory_ctx_enabled().is_some() {
            if self.memory_ctx_writable().is_some() {
                steps.push(
                    "before starting non-trivial work, consult persistent notes with repo_memory_search, repo_memory_list, and repo_memory_get, and after completing significant findings, decisions, or fixes, record them with repo_memory_save so future sessions benefit".to_string(),
                );
            } else {
                steps.push(
                    "before starting non-trivial work, consult persistent notes with repo_memory_search, repo_memory_list, and repo_memory_get".to_string(),
                );
            }
        }
        if self.session_store_enabled().is_some() {
            steps.push(
                "search past conversations with repo_session_search and repo_session_read when prior context is relevant".to_string(),
            );
        }
        if self.access_mode == McpAccessMode::Edit {
            steps.push(
                "make changes with repo_edit, repo_write_file, repo_apply_patch, repo_delete_file, or repo_move_file, commit with repo_git_commit, inspect the active sandbox with sandbox_info, and run builds or tests with sandbox_exec, sandbox_job_status, and sandbox_job_output".to_string(),
            );
        }
        let mut out = String::from(
            "MANDATORY: inspect this repository exclusively through the devacp-repo MCP tools below; do not guess repository contents. Required workflow for every task: ",
        );
        for (idx, step) in steps.iter().enumerate() {
            if idx > 0 {
                out.push_str("; ");
            }
            let _ = write!(out, "({}) {step}", idx + 1);
        }
        out.push_str(". Do not repeat identical read-only tool calls when files have not changed; reuse prior tool outputs already in context.");
        out
    }

    pub(crate) fn descriptors(&self) -> Vec<ToolDescriptor> {
        let mut list = vec![
            ToolDescriptor {
                name: "repo_overview",
                description: "Get a concise overview of the repository: git root, branch, HEAD, dirty summary, language/extension breakdown, key manifest files, and top-level directory structure.",
                input_schema: schema_json::<RepoOverviewArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_tree",
                description: "List files and directories respecting .gitignore with depth, glob, and entry limits.",
                input_schema: schema_json::<RepoTreeArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_search",
                description: "Fast .gitignore-aware ripgrep search across the repository with optional regex, glob, context lines, and files_only mode.",
                input_schema: schema_json::<RepoSearchArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_symbols",
                description: "Extract structural code symbols (functions, structs, classes, traits, methods, headings) with line ranges from a file or directory using tree-sitter.",
                input_schema: schema_json::<RepoSymbolsArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_read_context",
                description: "Read a targeted line range or symbol definition from a file with line numbers, avoiding loading whole large files into context.",
                input_schema: schema_json::<RepoReadContextArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_read_batch",
                description: "Read multiple targeted line ranges or symbol definitions across one or more files in a single call with a shared line and byte budget.",
                input_schema: schema_json::<RepoReadBatchArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_status",
                description: "Show current git branch, ahead/behind tracking status, staged/unstaged/untracked files, and optional diff stat.",
                input_schema: schema_json::<RepoGitStatusArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_diff",
                description: "Show unified git diff for unstaged, staged, or revision-compared changes (use repo_git_show to inspect a single commit), optionally filtered by path and capped in lines.",
                input_schema: schema_json::<RepoGitDiffArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_show",
                description: "Show a specific git commit's metadata, message, --stat summary, and unified diff (works on root commits too; default rev: HEAD).",
                input_schema: schema_json::<RepoGitShowArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_log",
                description: "Show recent git commit history, optionally filtered by revision range, author, pickaxe text/regex (-S/-G), file path, or commit message.",
                input_schema: schema_json::<RepoGitLogArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_blame",
                description: "Show compact per-line git blame attribution (commit, date, author) with a deduplicated commit summary legend for a bounded line range (max 100 lines).",
                input_schema: schema_json::<RepoGitBlameArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_git_refs",
                description: "List HEAD, local branches with tracking info, remotes, and recent tags.",
                input_schema: schema_json::<RepoGitRefsArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
            ToolDescriptor {
                name: "repo_related_files",
                description: "Find files related to a given file via local imports/modules, reverse references in the repo, and git co-change history.",
                input_schema: schema_json::<RepoRelatedFilesArgs>(),
                annotations: ToolAnnotations::read_only(),
            },
        ];

        if !self.refs.is_empty() {
            list.push(ToolDescriptor {
                name: "repo_refs_list",
                description: "List read-only reference repositories attached to this session. Pass any returned name as the `repo` parameter to read-only repo_* tools.",
                input_schema: schema_json::<RepoRefsListArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
        }

        if !self.skills.is_empty() {
            list.push(ToolDescriptor {
                name: "skill_list",
                description: "List configured devacp skills (name, description, sandbox mount path under /skills/<name>, and auxiliary script/reference files).",
                input_schema: schema_json::<SkillListArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "skill_read",
                description: "Read SKILL.md (default) or a bounded text file strictly inside a configured devacp skill directory.",
                input_schema: schema_json::<SkillReadArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
        }

        if self.session_store_enabled().is_some() {
            list.push(ToolDescriptor {
                name: "repo_session_search",
                description: "Search past devacp conversation sessions belonging to this repository using full-text search (FTS5) and/or tags.",
                input_schema: schema_json::<RepoSessionSearchArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "repo_session_read",
                description: "Read user/assistant conversation turns from a past devacp session belonging to this repository (bounded excerpt).",
                input_schema: schema_json::<RepoSessionReadArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
        }

        if let Some(mctx) = self.memory_ctx_enabled() {
            list.push(ToolDescriptor {
                name: "repo_memory_list",
                description: "List saved memory note keys, titles, sources, and tags for this repository.",
                input_schema: schema_json::<RepoMemoryListArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "repo_memory_get",
                description: "Retrieve a single persistent repository-scoped memory note by exact key.",
                input_schema: schema_json::<RepoMemoryGetArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "repo_memory_search",
                description: "Search persistent notes/memories for this repository using FTS5 full-text search and/or tags.",
                input_schema: schema_json::<RepoMemorySearchArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            if mctx.memory.allow_agent_write {
                list.push(ToolDescriptor {
                    name: "repo_memory_save",
                    description: "Create or update a persistent repository-scoped memory note identified by a stable key.",
                    input_schema: schema_json::<RepoMemorySaveArgs>(),
                    annotations: ToolAnnotations::mutating_idempotent(false),
                });
                list.push(ToolDescriptor {
                    name: "repo_memory_delete",
                    description: "Delete a persistent memory note belonging to this repository by key.",
                    input_schema: schema_json::<RepoMemoryDeleteArgs>(),
                    annotations: ToolAnnotations::mutating_idempotent(true),
                });
            }
        }

        if self.access_mode == McpAccessMode::Edit {
            list.push(ToolDescriptor {
                name: "repo_write_file",
                description: "Create or overwrite a file strictly inside the primary repository (requires user approval and creates a git checkpoint).",
                input_schema: schema_json::<RepoWriteFileArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            list.push(ToolDescriptor {
                name: "repo_edit",
                description: "Replace one exact text snippet (`old_text`/`new_text`) or a sequential batch (`edits`) inside a primary repository file (requires user approval and creates a git checkpoint).",
                input_schema: schema_json::<RepoEditArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            list.push(ToolDescriptor {
                name: "repo_apply_patch",
                description: "Apply a unified diff patch atomically to primary repository files (requires user approval and creates a git checkpoint).",
                input_schema: schema_json::<RepoApplyPatchArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            list.push(ToolDescriptor {
                name: "repo_delete_file",
                description: "Delete a regular file strictly inside the primary repository (requires user approval and creates a git checkpoint).",
                input_schema: schema_json::<RepoDeleteFileArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            list.push(ToolDescriptor {
                name: "repo_move_file",
                description: "Move or rename a regular file strictly inside the primary repository (requires user approval and creates a git checkpoint).",
                input_schema: schema_json::<RepoMoveFileArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            list.push(ToolDescriptor {
                name: "repo_git_commit",
                description: "Create or amend a git commit in the primary repository with optional path staging, --all, --signoff, --amend, --no-edit, and --allow-empty (requires user approval for every commit).",
                input_schema: schema_json::<RepoGitCommitArgs>(),
                annotations: ToolAnnotations::mutating_destructive(),
            });
            // Always advertise sandbox tools in Edit mode so hot-swapping a
            // sandbox via Ctrl+S works without restarting the agent.
            list.push(ToolDescriptor {
                name: "sandbox_info",
                description: "Inspect the currently active build/test sandbox (name, driver, live state, platform, mounted read-only /refs/* paths, and active/recent job IDs). No approval required.",
                input_schema: schema_json::<SandboxInfoArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "sandbox_exec",
                description: "Start a build or test command inside the configured reproducible environment as a background job (requires user approval; prefer direct argv such as [\"cargo\", \"test\"] over sh -c when shell operators are not needed). Must explicitly pass run_as=\"user\" or run_as=\"root\" (\"root\" requires allow_root=true on podman/qemu and is never auto-approved). Waits up to wait_sec (default 5s, max 20s, 0 to return immediately) for quick completion; otherwise returns a job_id with status=running (or pending_approval) to poll with sandbox_job_status or abort with sandbox_job_cancel.",
                input_schema: schema_json::<SandboxExecArgs>(),
                annotations: ToolAnnotations::sandbox_exec(),
            });
            list.push(ToolDescriptor {
                name: "sandbox_job_status",
                description: "Wait up to wait_sec (default 25s) via server-side long-poll for a sandbox_exec job to transition, returning its state (pending_approval, running, finished, cancelled, or denied), exit code, and inline output (or compact head/tail preview plus output_id for large outputs). Keep polling while pending_approval or running. No additional approval is required.",
                input_schema: schema_json::<SandboxJobStatusArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "sandbox_job_output",
                description: "Read a bounded line range, tail, or case-insensitive substring/regex match (with optional context_lines, like grep -C) from stored stdout/stderr of a large sandbox_exec job by output_id (UUID) or recent job_id. No approval is required.",
                input_schema: schema_json::<SandboxJobOutputArgs>(),
                annotations: ToolAnnotations::read_only(),
            });
            list.push(ToolDescriptor {
                name: "sandbox_job_cancel",
                description: "Cancel a running or pending_approval background job started with sandbox_exec by job_id. No additional approval is required.",
                input_schema: schema_json::<SandboxJobIdArgs>(),
                annotations: ToolAnnotations::mutating_idempotent(true),
            });
        }

        list
    }

    /// Execute a tool asynchronously, gating mutating operations behind user approval.
    pub(crate) async fn call_tool_async(
        self: &Arc<Self>,
        name: &str,
        args: Value,
    ) -> Result<String, ToolError> {
        let normalized = if args.is_null() { json!({}) } else { args };
        if name == "sandbox_info" {
            let res = self.call_sandbox_info(normalized.clone()).await;
            let guarded = self.apply_read_only_loop_guard(name, &normalized, res);
            return self.emit_result(name, &normalized, guarded);
        }
        if name == "sandbox_exec" {
            let res = self.call_sandbox_exec(normalized.clone()).await;
            if res.is_ok() {
                self.reset_loop_tracker();
            }
            return self.emit_result(name, &normalized, res);
        }
        if name == "sandbox_job_status" {
            let res = self.call_sandbox_job_status(normalized.clone()).await;
            return self.emit_result(name, &normalized, res);
        }
        if name == "sandbox_job_output" {
            let res = self.call_sandbox_job_output(normalized.clone()).await;
            let guarded = self.apply_read_only_loop_guard(name, &normalized, res);
            return self.emit_result(name, &normalized, guarded);
        }
        if name == "sandbox_job_cancel" {
            let res = self.call_sandbox_job_cancel(normalized.clone()).await;
            if res.is_ok() {
                self.reset_loop_tracker();
            }
            return self.emit_result(name, &normalized, res);
        }
        if EDIT_MCP_TOOLS.contains(&name) {
            let res = self.call_gated_repo_write(name, normalized.clone()).await;
            if res.is_ok() {
                self.reset_loop_tracker();
            }
            return self.emit_result(name, &normalized, res);
        }
        if name == "repo_git_commit" {
            let res = self.call_gated_git_commit(normalized.clone()).await;
            if res.is_ok() {
                self.reset_loop_tracker();
            }
            return self.emit_result(name, &normalized, res);
        }

        let reg = Arc::clone(self);
        let name_owned = name.to_string();
        tokio::task::spawn_blocking(move || reg.call_tool(&name_owned, normalized))
            .await
            .map_err(|e| ToolError::Execution(format!("Tool execution panicked: {e}")))?
    }

    pub(crate) fn call_tool(&self, name: &str, args: Value) -> Result<String, ToolError> {
        let normalized_args = if args.is_null() { json!({}) } else { args };
        let known_refs_list = !self.refs.is_empty() && name == "repo_refs_list";
        let known_skills_tool =
            !self.skills.is_empty() && matches!(name, "skill_list" | "skill_read");
        let known_session_tool = self.session_store_enabled().is_some()
            && matches!(name, "repo_session_search" | "repo_session_read");
        let known_memory_read = self.memory_ctx_enabled().is_some()
            && matches!(
                name,
                "repo_memory_list" | "repo_memory_get" | "repo_memory_search"
            );
        let known_memory_write = self.memory_ctx_writable().is_some()
            && matches!(name, "repo_memory_save" | "repo_memory_delete");
        if !known_refs_list
            && !known_skills_tool
            && !known_session_tool
            && !known_memory_read
            && !known_memory_write
            && !matches!(
                name,
                "repo_overview"
                    | "repo_tree"
                    | "repo_search"
                    | "repo_symbols"
                    | "repo_read_context"
                    | "repo_read_batch"
                    | "repo_git_status"
                    | "repo_git_diff"
                    | "repo_git_show"
                    | "repo_git_log"
                    | "repo_git_blame"
                    | "repo_git_refs"
                    | "repo_related_files"
            )
        {
            return Err(ToolError::UnknownTool(name.to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let args_for_emit = normalized_args.clone();
        let args_for_hash = is_tracked_read_only_tool(name).then(|| normalized_args.clone());
        let wrap_text =
            |res: Result<String, ToolError>| res.map(|text| ToolExecOutput::text_only(name, text));
        let result = match name {
            "repo_refs_list" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_refs_list(p)))
            }
            "skill_list" => wrap_text(parse_args(normalized_args).and_then(|p| self.skill_list(p))),
            "skill_read" => wrap_text(parse_args(normalized_args).and_then(|p| self.skill_read(p))),
            "repo_overview" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_overview(p)))
            }
            "repo_tree" => wrap_text(parse_args(normalized_args).and_then(|p| self.repo_tree(p))),
            "repo_search" => parse_args(normalized_args).and_then(|p| self.repo_search(p)),
            "repo_symbols" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_symbols(p)))
            }
            "repo_read_context" => {
                parse_args(normalized_args).and_then(|p| self.repo_read_context(p))
            }
            "repo_read_batch" => parse_args(normalized_args).and_then(|p| self.repo_read_batch(p)),
            "repo_git_status" => parse_args(normalized_args).and_then(|p| self.repo_git_status(p)),
            "repo_git_diff" => parse_args(normalized_args).and_then(|p| self.repo_git_diff(p)),
            "repo_git_show" => parse_args(normalized_args).and_then(|p| self.repo_git_show(p)),
            "repo_git_log" => parse_args(normalized_args).and_then(|p| self.repo_git_log(p)),
            "repo_git_blame" => parse_args(normalized_args).and_then(|p| self.repo_git_blame(p)),
            "repo_git_refs" => parse_args(normalized_args).and_then(|p| self.repo_git_refs(p)),
            "repo_related_files" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_related_files(p)))
            }
            "repo_session_search" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_session_search(p)))
            }
            "repo_session_read" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_session_read(p)))
            }
            "repo_memory_list" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_memory_list(p)))
            }
            "repo_memory_get" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_memory_get(p)))
            }
            "repo_memory_search" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_memory_search(p)))
            }
            "repo_memory_save" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_memory_save(p)))
            }
            "repo_memory_delete" => {
                wrap_text(parse_args(normalized_args).and_then(|p| self.repo_memory_delete(p)))
            }
            _ => Err(ToolError::UnknownTool(name.to_string())),
        };

        if result.is_ok() && is_mutating_tool(name) {
            self.reset_loop_tracker();
            return self.emit_result(name, &args_for_emit, result);
        }

        let result = if let Some(args_val) = args_for_hash {
            self.apply_read_only_loop_guard(name, &args_val, result)
        } else {
            result
        };

        self.emit_result(name, &args_for_emit, result)
    }
}

pub(super) const MAX_TOOL_OUTPUT_BYTES: usize = 48 * 1024;
pub(super) const MAX_OUTPUT_LINE_CHARS: usize = 500;

pub(super) fn truncate_long_line(line: &str, max_chars: usize) -> String {
    let char_count = line.chars().count();
    if char_count <= max_chars {
        return line.to_string();
    }
    let omitted = char_count - max_chars;
    let prefix: String = line.chars().take(max_chars).collect();
    format!("{prefix}… [truncated {omitted} chars]")
}

fn truncate_output_with_flag(
    output: String,
    max_lines: usize,
    max_bytes: usize,
    label: &str,
    hint: &str,
) -> (String, bool) {
    let all_lines: Vec<&str> = output.lines().collect();
    let total_lines = all_lines.len();
    let mut out = String::new();
    let mut kept_lines = 0usize;
    let mut truncated_by_bytes = false;
    let mut truncated_by_lines = false;
    let mut line_chars_trimmed = false;

    for raw in &all_lines {
        if kept_lines >= max_lines {
            truncated_by_lines = true;
            break;
        }
        let line = truncate_long_line(raw, MAX_OUTPUT_LINE_CHARS);
        if line.len() != raw.len() {
            line_chars_trimmed = true;
        }
        let needed = line.len() + usize::from(!out.is_empty());
        if kept_lines > 0 && out.len() + needed > max_bytes {
            truncated_by_bytes = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
        kept_lines += 1;
    }

    if truncated_by_lines || truncated_by_bytes {
        let reason = if truncated_by_bytes {
            format!("byte limit {max_bytes} B after {kept_lines} of {total_lines} lines")
        } else {
            format!("{max_lines} of {total_lines} lines")
        };
        let _ = writeln!(out, "\n\n... {label} truncated at {reason} ({hint})");
        (out, true)
    } else if line_chars_trimmed {
        (out, false)
    } else {
        (output, false)
    }
}

fn truncate_output_lines(output: String, max_lines: usize, label: &str, hint: &str) -> String {
    truncate_output_with_flag(output, max_lines, MAX_TOOL_OUTPUT_BYTES, label, hint).0
}

pub(crate) fn resolve_public_repo_path(
    repo: &RepoContext,
    raw: &str,
) -> Result<PathBuf, ToolError> {
    let resolved = repo
        .resolve_safe_path(raw)
        .map_err(|e| ToolError::Execution(e.to_string()))?;
    if repo.is_git_internal_path(&resolved) {
        return Err(ToolError::Execution(
            "Access to .git internals is not permitted".to_string(),
        ));
    }
    Ok(resolved)
}

fn parse_args<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

fn schema_json<T: JsonSchema>() -> Value {
    let mut v =
        serde_json::to_value(schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }));
    if let Value::Object(ref mut map) = v {
        map.entry("type".to_string())
            .or_insert_with(|| json!("object"));
        map.entry("properties".to_string())
            .or_insert_with(|| json!({}));
    }
    v
}

#[cfg(test)]
#[path = "../../../tests/unit/mcp_tools.rs"]
mod tests;
