// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only git status, diff, show, and log inspection MCP tools.

use super::*;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoGitStatusArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Include `git diff --stat` summary for modified files (default: true).
    #[serde(default = "default_true")]
    pub include_stat: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoGitDiffArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Show staged changes (`--cached`) instead of unstaged changes (default: false).
    #[serde(default)]
    pub staged: bool,
    /// Optional base revision or range (e.g. "HEAD~1", "main..HEAD").
    #[serde(default)]
    pub base: Option<String>,
    /// Optional relative path filter.
    #[serde(default)]
    pub path: Option<String>,
    /// Maximum diff lines to return before truncating (default: 300).
    #[serde(default = "default_diff_lines")]
    pub max_lines: usize,
}

fn default_diff_lines() -> usize {
    300
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoGitShowArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Commit revision to inspect (e.g. "HEAD", "HEAD~1", commit hash, tag; default: "HEAD").
    #[serde(default = "default_git_rev")]
    pub rev: String,
    /// Include changed files `--stat` summary (default: true).
    #[serde(default = "default_true")]
    pub stat: bool,
    /// Include unified diff patch (default: true). Set false for metadata + stat only.
    #[serde(default = "default_true")]
    pub patch: bool,
    /// Optional relative path filter.
    #[serde(default)]
    pub path: Option<String>,
    /// Maximum output lines to return before truncating (default: 300).
    #[serde(default = "default_diff_lines")]
    pub max_lines: usize,
}

fn default_git_rev() -> String {
    "HEAD".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoGitLogArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Maximum number of commits to show (default: 15).
    #[serde(default = "default_log_limit")]
    pub limit: usize,
    /// Optional relative path to filter commit history.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional commit message substring/regex filter (`--grep`).
    #[serde(default)]
    pub grep: Option<String>,
    /// Include changed files summary per commit (default: false).
    #[serde(default)]
    pub stat: bool,
}

fn default_log_limit() -> usize {
    15
}

impl ToolRegistry {
    pub(super) fn repo_git_status(&self, args: RepoGitStatusArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let raw = repo
            .run_git(&["status", "--porcelain=v1", "--branch"])
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let mut branch_line = String::new();
        let mut staged = Vec::new();
        let mut unstaged = Vec::new();
        let mut untracked = Vec::new();

        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("## ") {
                branch_line = rest.to_string();
                continue;
            }
            if line.len() < 4 {
                continue;
            }
            let bytes = line.as_bytes();
            let x = bytes[0] as char;
            let y = bytes[1] as char;
            let file = &line[3..];
            if x == '?' && y == '?' {
                untracked.push(file.to_string());
                continue;
            }
            if x != ' ' {
                staged.push(format!("{x}  {file}"));
            }
            if y != ' ' {
                unstaged.push(format!("{y}  {file}"));
            }
        }

        let mut out = String::new();
        writeln!(out, "Branch: {branch_line}").unwrap();
        writeln!(
            out,
            "Staged ({}):\n{}",
            staged.len(),
            if staged.is_empty() {
                "  (none)".to_string()
            } else {
                staged
                    .iter()
                    .map(|s| format!("  {s}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        )
        .unwrap();
        writeln!(
            out,
            "Unstaged ({}):\n{}",
            unstaged.len(),
            if unstaged.is_empty() {
                "  (none)".to_string()
            } else {
                unstaged
                    .iter()
                    .map(|s| format!("  {s}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        )
        .unwrap();
        writeln!(
            out,
            "Untracked ({}):\n{}",
            untracked.len(),
            if untracked.is_empty() {
                "  (none)".to_string()
            } else {
                untracked
                    .iter()
                    .take(50)
                    .map(|s| format!("  {s}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        )
        .unwrap();

        if args.include_stat {
            if let Ok(stat) = repo.run_git(&["diff", "--stat"])
                && !stat.trim().is_empty()
            {
                writeln!(out, "\nUnstaged diff stat:\n{}", stat.trim_end()).unwrap();
            }
            if let Ok(stat) = repo.run_git(&["diff", "--cached", "--stat"])
                && !stat.trim().is_empty()
            {
                writeln!(out, "\nStaged diff stat:\n{}", stat.trim_end()).unwrap();
            }
        }
        Ok(out)
    }

    pub(super) fn repo_git_diff(&self, args: RepoGitDiffArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let mut cmd_args: Vec<String> = vec![
            "diff".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
        ];
        if args.staged {
            cmd_args.push("--cached".into());
        }
        if let Some(base) = args.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            RepoContext::validate_git_rev(base)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            cmd_args.push(base.to_string());
        }
        push_optional_repo_path(repo, &mut cmd_args, args.path.as_deref(), true)?;

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let diff = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        if diff.trim().is_empty() {
            return Ok("(no diff)".to_string());
        }
        Ok(truncate_output_lines(
            diff,
            args.max_lines.clamp(20, 2000),
            "diff",
            "narrow with `path` or increase `max_lines`",
        ))
    }

    pub(super) fn repo_git_show(&self, args: RepoGitShowArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let rev = args.rev.trim();
        let rev = if rev.is_empty() { "HEAD" } else { rev };
        RepoContext::validate_git_rev(rev).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if rev.contains(':') {
            return Err(ToolError::InvalidArgs(
                "Invalid git revision: ':' object syntax is not allowed (use repo_read_context to read files)"
                    .to_string(),
            ));
        }

        let resolved = repo
            .run_git(&["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let commit_oid = resolved.trim();
        if commit_oid.is_empty() || !commit_oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ToolError::Execution(format!(
                "Failed to resolve '{rev}' to a commit object id"
            )));
        }

        let mut cmd_args: Vec<String> = vec![
            "show".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
        ];
        if args.patch {
            cmd_args.push("--patch".into());
        } else {
            cmd_args.push("--no-patch".into());
        }
        if args.stat {
            cmd_args.push("--stat".into());
        }
        cmd_args.push(commit_oid.to_string());

        push_optional_repo_path(repo, &mut cmd_args, args.path.as_deref(), true)?;

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let output = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        if output.trim().is_empty() {
            return Ok("(empty commit output)".to_string());
        }
        Ok(truncate_output_lines(
            output,
            args.max_lines.clamp(20, 2000),
            "commit output",
            "narrow with `path`, set `patch: false`, or increase `max_lines`",
        ))
    }

    pub(super) fn repo_git_log(&self, args: RepoGitLogArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let limit = args.limit.clamp(1, 100);
        let limit_str = format!("-n{limit}");
        let mut cmd_args: Vec<String> = vec![
            "log".into(),
            limit_str,
            "--date=short".into(),
            "--pretty=format:%h %ad %an | %s".into(),
        ];
        if args.stat {
            cmd_args.push("--stat".into());
        }
        if let Some(grep) = args.grep.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if grep.chars().any(|c| c.is_control()) {
                return Err(ToolError::InvalidArgs(
                    "grep filter cannot contain control characters".to_string(),
                ));
            }
            cmd_args.push(format!("--grep={grep}"));
            cmd_args.push("-i".into());
        }
        push_optional_repo_path(repo, &mut cmd_args, args.path.as_deref(), false)?;

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let log = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        if log.trim().is_empty() {
            Ok("(no commits found)".to_string())
        } else {
            Ok(log)
        }
    }
}

fn push_optional_repo_path(
    repo: &RepoContext,
    cmd_args: &mut Vec<String>,
    path: Option<&str>,
    always_separator: bool,
) -> Result<(), ToolError> {
    if let Some(path) = path.map(str::trim).filter(|s| !s.is_empty()) {
        let safe = resolve_public_repo_path(repo, path)?;
        cmd_args.push("--".into());
        cmd_args.push(repo.relative_display(&safe));
    } else if always_separator {
        cmd_args.push("--".into());
    }
    Ok(())
}
