// SPDX-License-Identifier: GPL-2.0-or-later

//! Pure read-only repository/git/skill tool engine shared with the isolated
//! `devacp-mcp-worker` binary.

use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::skills::SkillRegistry;
use crate::tool_display::ToolDisplay;
use serde::Deserialize;
use serde_json::Value;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) const MAX_READ_FILE_BYTES: u64 = 2 * 1024 * 1024;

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

#[derive(Debug)]
pub(crate) struct ToolExecOutput {
    pub text: String,
    pub display: ToolDisplay,
    pub status_override: Option<String>,
    pub job_id: Option<String>,
    pub is_job_status_poll: bool,
}

impl ToolExecOutput {
    pub(crate) fn simple(text: String, display: ToolDisplay) -> Self {
        Self {
            text,
            display,
            status_override: None,
            job_id: None,
            is_job_status_poll: false,
        }
    }

    pub(crate) fn text_only(tool: &str, text: String) -> Self {
        Self::simple(text, ToolDisplay::minimal(tool))
    }
}

/// Self-contained execution engine for the six read-only MCP worker tools
/// (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`,
/// and `skill`), free of host-only TUI/SQLite/sandbox dependencies.
#[derive(Debug)]
pub(crate) struct WorkerToolEngine {
    pub(crate) repo: Arc<RepoContext>,
    pub(crate) refs: Arc<RefRepoRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) sandbox_mounts_skills: bool,
}

impl WorkerToolEngine {
    pub(crate) fn new(
        repo: Arc<RepoContext>,
        refs: Arc<RefRepoRegistry>,
        skills: Arc<SkillRegistry>,
        sandbox_mounts_skills: bool,
    ) -> Self {
        Self {
            repo,
            refs,
            skills,
            sandbox_mounts_skills,
        }
    }

    pub(super) fn resolve_read_repo(
        &self,
        selector: Option<&str>,
    ) -> Result<&RepoContext, ToolError> {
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

    /// Execute one of the six read-only worker tools and return its text output
    /// and structured `ToolDisplay`.
    pub(crate) fn call_tool(
        &self,
        name: &str,
        normalized_args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        let known_skill = !self.skills.is_empty() && name == "skill";
        if !known_skill
            && !matches!(
                name,
                "repo_inspect" | "repo_search" | "repo_symbols" | "repo_read" | "repo_git"
            )
        {
            return Err(ToolError::UnknownTool(name.to_string()));
        }
        match name {
            "repo_inspect" => parse_args(normalized_args).and_then(|p| self.repo_inspect(p)),
            "repo_search" => parse_args(normalized_args).and_then(|p| self.repo_search(p)),
            "repo_symbols" => parse_args(normalized_args).and_then(|p| self.repo_symbols(p)),
            "repo_read" => parse_args(normalized_args).and_then(|p| self.repo_read(p)),
            "repo_git" => parse_args(normalized_args).and_then(|p| self.repo_git(p)),
            "skill" => parse_args(normalized_args).and_then(|p| self.skill(p)),
            _ => Err(ToolError::UnknownTool(name.to_string())),
        }
    }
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
    if repo.is_forbidden_repo_path(&resolved) {
        return Err(ToolError::Execution(
            "Access to sensitive directory (.ssh/.gnupg) is not permitted".to_string(),
        ));
    }
    Ok(resolved)
}

pub(crate) fn parse_args<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}
