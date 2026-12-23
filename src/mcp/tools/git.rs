// SPDX-License-Identifier: GPL-2.0-or-later

//! Git inspection (`status`, `diff`, `show`, `log`) and approval-gated `commit` MCP tools.

use super::*;
use crate::mcp::gate::{McpApprovalDecision, McpApprovalRequest, McpApprovalTarget};
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_ROWS, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
    build_git_stat_row, build_unified_diff,
};

const MAX_COMMIT_MESSAGE_BYTES: usize = 32 * 1024;
const MAX_COMMIT_PATHS: usize = 512;
const MAX_COMMIT_PREVIEW_LINES: usize = 80;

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
    /// Return only `--stat` summary instead of the full patch (default: false).
    #[serde(default)]
    pub stat_only: bool,
    /// Number of unified diff context lines (`-U`; 0..=20).
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Ignore all whitespace changes (`-w`; default: false).
    #[serde(default)]
    pub ignore_whitespace: bool,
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

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoGitCommitArgs {
    /// Commit message (subject and optional body/trailers). Required unless `amend=true` (when omitted with `amend=true`, keeps the existing commit message via `--no-edit`).
    #[serde(default)]
    pub message: Option<String>,
    /// Optional repository-relative file or directory paths to stage and commit (cannot be combined with `all=true`). When omitted and `all=false`, commits currently staged index changes.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Automatically stage modified and deleted tracked files (`--all` / `-a`; does not stage untracked files; cannot be combined with `paths`).
    #[serde(default)]
    pub all: bool,
    /// Add a `Signed-off-by` trailer using the repository's configured git user.name and user.email (`--signoff` / `-s`).
    #[serde(default)]
    pub signoff: bool,
    /// Amend the tip commit of the current branch instead of creating a new commit (`--amend`).
    #[serde(default)]
    pub amend: bool,
    /// Keep the existing commit message when `amend=true` (`--no-edit`; cannot be combined with `message`).
    #[serde(default)]
    pub no_edit: bool,
    /// Allow creating a commit with no tree changes (`--allow-empty`).
    #[serde(default)]
    pub allow_empty: bool,
}

#[derive(Debug, Clone)]
struct PreparedGitCommit {
    message: Option<String>,
    rel_paths: Vec<String>,
    all: bool,
    signoff: bool,
    amend: bool,
    use_no_edit: bool,
    allow_empty: bool,
    has_head: bool,
    approval_title: String,
    approval_preview: String,
}

impl ToolRegistry {
    pub(super) fn repo_git_status(&self, args: RepoGitStatusArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let raw = repo
            .run_git(&["status", "--porcelain=v1", "--branch"])
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let mut branch_line = String::new();
        let mut staged: Vec<(char, String)> = Vec::new();
        let mut unstaged: Vec<(char, String)> = Vec::new();
        let mut untracked: Vec<String> = Vec::new();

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
                staged.push((x, file.to_string()));
            }
            if y != ' ' {
                unstaged.push((y, file.to_string()));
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
                    .map(|(x, f)| format!("  {x}  {f}"))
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
                    .map(|(y, f)| format!("  {y}  {f}"))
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
            if let Ok(stat) = repo.run_git(&["diff", "--no-ext-diff", "--no-textconv", "--stat"])
                && !stat.trim().is_empty()
            {
                writeln!(out, "\nUnstaged diff stat:\n{}", stat.trim_end()).unwrap();
            }
            if let Ok(stat) = repo.run_git(&[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--cached",
                "--stat",
            ]) && !stat.trim().is_empty()
            {
                writeln!(out, "\nStaged diff stat:\n{}", stat.trim_end()).unwrap();
            }
        }

        let branch_clean = sanitize_single_line(branch_line.trim());
        let repo_prefix = args
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| format!("repo={}", sanitize_single_line(r)));
        let summary = match (repo_prefix, (!branch_clean.is_empty()).then_some(branch_clean)) {
            (Some(r), Some(b)) => Some(format!("{r} · {b}")),
            (Some(r), None) => Some(r),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let mut counts = Vec::new();
        if !staged.is_empty() {
            counts.push(format!("{} staged", staged.len()));
        }
        if !unstaged.is_empty() {
            counts.push(format!("{} unstaged", unstaged.len()));
        }
        if !untracked.is_empty() {
            counts.push(format!("{} untracked", untracked.len()));
        }
        let badge = if counts.is_empty() {
            ToolBadge::new("clean", DisplayTone::Muted)
        } else {
            ToolBadge::new(counts.join(" · "), DisplayTone::Warning)
        };

        let mut rows: Vec<Vec<ToolDisplaySpan>> = Vec::new();
        let mut push_row = |label: &str, code: &str, code_tone: DisplayTone, file: &str| {
            if rows.len() < MAX_DISPLAY_ROWS {
                rows.push(vec![
                    ToolDisplaySpan::new(label, DisplayTone::Muted),
                    ToolDisplaySpan::new(format!("{code} "), code_tone),
                    ToolDisplaySpan::new(sanitize_single_line(file), DisplayTone::Text),
                ]);
            }
        };
        for (code, file) in &staged {
            let tone = if *code == 'D' { DisplayTone::Removed } else { DisplayTone::Added };
            push_row("staged    ", &code.to_string(), tone, file);
        }
        for (code, file) in &unstaged {
            let tone = if *code == 'D' { DisplayTone::Removed } else { DisplayTone::Warning };
            push_row("unstaged  ", &code.to_string(), tone, file);
        }
        for file in &untracked {
            push_row("untracked ", "?", DisplayTone::Muted, file);
        }
        let total_dirty = (staged.len() + unstaged.len() + untracked.len()).max(rows.len());
        let body = if rows.is_empty() {
            ToolDisplayBody::None
        } else {
            ToolDisplayBody::Lines {
                rows,
                total: total_dirty,
                unit: "files".to_string(),
                use_search_cap: false,
            }
        };
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                tool: "repo_git_status".to_string(),
                summary,
                stats: None,
                badge: Some(badge),
                body,
            },
        ))
    }

    pub(super) fn repo_git_diff(&self, args: RepoGitDiffArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let mut filter_args: Vec<String> = Vec::new();
        if args.staged {
            filter_args.push("--cached".into());
        }
        if args.ignore_whitespace {
            filter_args.push("-w".into());
        }
        if let Some(base) = args.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            RepoContext::validate_git_rev(base)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            filter_args.push(base.to_string());
        }
        push_optional_repo_path(repo, &mut filter_args, args.path.as_deref(), true)?;

        let mut cmd_args: Vec<String> = vec![
            "diff".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
        ];
        if args.stat_only {
            cmd_args.push("--stat".into());
        } else if let Some(u) = args.context_lines {
            cmd_args.push(format!("-U{}", u.min(20)));
        }
        cmd_args.extend(filter_args.iter().cloned());

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let diff = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        if diff.trim().is_empty() {
            return Ok(ToolExecOutput::simple(
                "(no diff)".to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no changes", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("repo_git_diff")
                },
            ));
        }

        if args.stat_only {
            let text = truncate_output_lines(
                diff,
                args.max_lines.clamp(20, 2000),
                "diff stat",
                "narrow with `path` or increase `max_lines`",
            );
            let mut files_changed = None;
            let mut insertions = None;
            let mut deletions = None;
            let mut stat_rows = Vec::new();
            for line in text.lines() {
                parse_stat_line_into(
                    line,
                    &mut files_changed,
                    &mut insertions,
                    &mut deletions,
                    &mut stat_rows,
                );
            }
            let stats = (insertions.is_some() || deletions.is_some())
                .then(|| format!("(+{}/-{})", insertions.unwrap_or(0), deletions.unwrap_or(0)));
            let badge = files_changed.map(|fc| {
                let word = if fc == 1 { "file" } else { "files" };
                ToolBadge::new(format!("{fc} {word}"), DisplayTone::Muted)
            });
            let body = if stat_rows.is_empty() {
                ToolDisplayBody::None
            } else {
                let total = files_changed.unwrap_or(stat_rows.len()).max(stat_rows.len());
                ToolDisplayBody::Lines {
                    rows: stat_rows,
                    total,
                    unit: "files".to_string(),
                    use_search_cap: false,
                }
            };
            return Ok(ToolExecOutput::simple(
                text,
                ToolDisplay {
                    tool: "repo_git_diff".to_string(),
                    summary: None,
                    stats,
                    badge,
                    body,
                },
            ));
        }

        let (mut text, was_truncated) = truncate_output_with_flag(
            diff,
            args.max_lines.clamp(20, 2000),
            MAX_TOOL_OUTPUT_BYTES,
            "diff",
            "narrow with `path`, set `stat_only: true`, or increase `max_lines`",
        );
        if was_truncated {
            let mut stat_args: Vec<String> = vec![
                "diff".into(),
                "--no-ext-diff".into(),
                "--no-textconv".into(),
                "--stat".into(),
            ];
            stat_args.extend(filter_args);
            let stat_refs: Vec<&str> = stat_args.iter().map(String::as_str).collect();
            if let Ok(stat) = repo.run_git(&stat_refs)
                && !stat.trim().is_empty()
            {
                let stat_capped = truncate_output_lines(
                    stat.trim_end().to_string(),
                    60,
                    "diff stat",
                    "narrow with `path`",
                );
                text = format!("Diff summary (--stat):\n{stat_capped}\n\n{text}");
            }
        }
        let (file_count, added, removed, diff_lines) = build_unified_diff(&text);
        let badge = (file_count > 0).then(|| {
            let word = if file_count == 1 { "file" } else { "files" };
            ToolBadge::new(format!("{file_count} {word}"), DisplayTone::Muted)
        });
        let body = if diff_lines.is_empty() {
            ToolDisplayBody::None
        } else {
            ToolDisplayBody::Diff {
                header_row: None,
                lines: diff_lines,
                footer: None,
            }
        };
        Ok(ToolExecOutput::simple(
            text,
            ToolDisplay {
                tool: "repo_git_diff".to_string(),
                summary: None,
                stats: Some(format!("(+{added}/-{removed})")),
                badge,
                body,
            },
        ))
    }

    pub(super) fn repo_git_show(&self, args: RepoGitShowArgs) -> Result<ToolExecOutput, ToolError> {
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
            return Ok(ToolExecOutput::simple(
                "(empty commit output)".to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("empty", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("repo_git_show")
                },
            ));
        }
        let text = truncate_output_lines(
            output,
            args.max_lines.clamp(20, 2000),
            "commit output",
            "narrow with `path`, set `patch: false`, or increase `max_lines`",
        );
        let display = build_git_commit_display("repo_git_show", &text, true);
        Ok(ToolExecOutput::simple(text, display))
    }

    pub(super) fn repo_git_log(&self, args: RepoGitLogArgs) -> Result<ToolExecOutput, ToolError> {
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
            return Ok(ToolExecOutput::simple(
                "(no commits found)".to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no commits", DisplayTone::Warning)),
                    ..ToolDisplay::minimal("repo_git_log")
                },
            ));
        }

        let mut rows: Vec<Vec<ToolDisplaySpan>> = Vec::new();
        let mut total_commits = 0usize;
        for line in log.lines() {
            let trimmed = line.trim();
            if let Some((hash, rest)) = trimmed.split_once(' ')
                && (4..=40).contains(&hash.len())
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && let Some((date, after_date)) = rest.trim_start().split_once(' ')
                && is_iso_date(date)
                && let Some((_, subject)) = after_date.split_once(" | ")
            {
                total_commits += 1;
                if rows.len() < MAX_DISPLAY_ROWS {
                    rows.push(vec![
                        ToolDisplaySpan::new(format!("{hash} "), DisplayTone::Accent),
                        ToolDisplaySpan::new(format!("{date} "), DisplayTone::Muted),
                        ToolDisplaySpan::new(sanitize_single_line(subject.trim()), DisplayTone::Text),
                    ]);
                }
            }
        }
        let word = if total_commits == 1 { "commit" } else { "commits" };
        let body = if rows.is_empty() {
            ToolDisplayBody::None
        } else {
            ToolDisplayBody::Lines {
                rows,
                total: total_commits,
                unit: "commits".to_string(),
                use_search_cap: false,
            }
        };
        Ok(ToolExecOutput::simple(
            log,
            ToolDisplay {
                tool: "repo_git_log".to_string(),
                summary: None,
                stats: None,
                badge: (total_commits > 0)
                    .then(|| ToolBadge::new(format!("{total_commits} {word}"), DisplayTone::Muted)),
                body,
            },
        ))
    }

    pub(super) async fn call_gated_git_commit(
        self: &Arc<Self>,
        args: Value,
    ) -> Result<ToolExecOutput, ToolError> {
        if self.access_mode != McpAccessMode::Edit {
            return Err(ToolError::UnknownTool("repo_git_commit".to_string()));
        }
        self.call_count.fetch_add(1, Ordering::Relaxed);
        let normalized = if args.is_null() { json!({}) } else { args };
        let parsed: RepoGitCommitArgs = parse_args(normalized)?;
        let had_message = parsed
            .message
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty());

        let reg = Arc::clone(self);
        let prepared = tokio::task::spawn_blocking(move || prepare_git_commit(&reg.repo, parsed))
            .await
            .map_err(|e| ToolError::Execution(format!("Prepare git commit panicked: {e}")))??;

        let decision = self
            .permission_gate
            .request_approval(McpApprovalRequest {
                tool_name: "repo_git_commit".to_string(),
                title: prepared.approval_title.clone(),
                preview: prepared.approval_preview.clone(),
                target: McpApprovalTarget::Generic,
            })
            .await;

        match decision {
            McpApprovalDecision::Approved => {
                let reg = Arc::clone(self);
                let text =
                    tokio::task::spawn_blocking(move || execute_git_commit(&reg.repo, prepared))
                        .await
                        .map_err(|e| {
                            ToolError::Execution(format!("Git commit task panicked: {e}"))
                        })??;
                let display = build_git_commit_display("repo_git_commit", &text, !had_message);
                Ok(ToolExecOutput::simple(text, display))
            }
            McpApprovalDecision::Denied(reason) => Err(ToolError::Execution(format!(
                "User denied repo_git_commit: {reason}"
            ))),
        }
    }
}

fn validate_commit_message(raw: &str) -> Result<(), ToolError> {
    if raw.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(ToolError::InvalidArgs(format!(
            "Commit message ({} bytes) exceeds maximum limit of {MAX_COMMIT_MESSAGE_BYTES} bytes",
            raw.len()
        )));
    }
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ToolError::InvalidArgs(
            "Commit message cannot contain control characters".to_string(),
        ));
    }
    if raw.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "Commit message cannot be empty".to_string(),
        ));
    }
    Ok(())
}

fn prepare_git_commit(
    repo: &RepoContext,
    args: RepoGitCommitArgs,
) -> Result<PreparedGitCommit, ToolError> {
    if !repo.is_git {
        return Err(ToolError::Execution(format!(
            "Directory '{}' is not a git repository",
            repo.root.display()
        )));
    }
    if args.all && !args.paths.is_empty() {
        return Err(ToolError::InvalidArgs(
            "Cannot combine `all=true` with explicit `paths`".to_string(),
        ));
    }
    if args.no_edit && !args.amend {
        return Err(ToolError::InvalidArgs(
            "`no_edit=true` is only valid when `amend=true`".to_string(),
        ));
    }
    if args.no_edit && args.message.is_some() {
        return Err(ToolError::InvalidArgs(
            "Cannot specify both `message` and `no_edit=true`".to_string(),
        ));
    }
    if let Some(msg) = args.message.as_deref() {
        validate_commit_message(msg)?;
    } else if !args.amend {
        return Err(ToolError::InvalidArgs(
            "Commit `message` is required unless `amend=true`".to_string(),
        ));
    }
    let use_no_edit = args.no_edit || (args.amend && args.message.is_none());

    if args.paths.len() > MAX_COMMIT_PATHS {
        return Err(ToolError::InvalidArgs(format!(
            "Too many paths ({}); maximum is {MAX_COMMIT_PATHS}",
            args.paths.len()
        )));
    }
    let mut rel_paths = Vec::with_capacity(args.paths.len());
    for raw in &args.paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidArgs(
                "`paths` cannot contain empty entries".to_string(),
            ));
        }
        let safe = resolve_public_repo_path(repo, trimmed)?;
        let rel = repo.relative_display(&safe);
        if !rel_paths.contains(&rel) {
            rel_paths.push(rel);
        }
    }

    let has_head = repo.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
    if args.amend && !has_head {
        return Err(ToolError::Execution(
            "Cannot amend: repository has no commits yet (HEAD does not exist)".to_string(),
        ));
    }

    let branch = repo
        .run_git(&["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(unborn)".to_string());
    let head_summary = if has_head {
        repo.run_git(&["log", "-1", "--pretty=format:%h %s"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let mut change_lines: Vec<String> = Vec::new();
    let mut skipped_untracked: usize = 0;

    if !rel_paths.is_empty() {
        // Validate pathspecs and .gitignore rules without mutating the index.
        let mut dry_args: Vec<&str> = Vec::with_capacity(rel_paths.len() + 3);
        dry_args.extend(["add", "--dry-run", "--"]);
        dry_args.extend(rel_paths.iter().map(String::as_str));
        repo.run_git(&dry_args)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let mut st_args: Vec<&str> = Vec::with_capacity(rel_paths.len() + 3);
        st_args.extend(["status", "--porcelain=v1", "--"]);
        st_args.extend(rel_paths.iter().map(String::as_str));
        let raw = repo
            .run_git(&st_args)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            change_lines.push(line.to_string());
        }
        if change_lines.is_empty() && !args.amend && !args.allow_empty {
            return Err(ToolError::Execution(
                "No changes found in the specified paths to commit (set `allow_empty=true` to allow an empty commit)".to_string(),
            ));
        }
    } else {
        let raw = repo
            .run_git(&["status", "--porcelain=v1"])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        for line in raw.lines() {
            if line.len() < 4 {
                continue;
            }
            let bytes = line.as_bytes();
            let x = bytes[0] as char;
            let y = bytes[1] as char;
            if x == '?' && y == '?' {
                skipped_untracked += 1;
                continue;
            }
            if args.all {
                if x != ' ' || y != ' ' {
                    change_lines.push(line.to_string());
                }
            } else if x != ' ' {
                change_lines.push(line.to_string());
            }
        }
        if change_lines.is_empty() && !args.amend && !args.allow_empty {
            if args.all {
                return Err(ToolError::Execution(
                    "No tracked changes to commit with `all=true` (untracked files are not staged by `all=true`; pass `paths` to include new files)".to_string(),
                ));
            }
            return Err(ToolError::Execution(
                "No staged changes to commit. Specify `paths` to stage and commit files, set `all=true` to stage modified tracked files, or set `allow_empty=true`.".to_string(),
            ));
        }
    }

    let mut flags: Vec<&'static str> = Vec::new();
    if args.amend {
        flags.push("--amend");
    }
    if args.signoff {
        flags.push("--signoff");
    }
    if args.all {
        flags.push("--all");
    }
    if use_no_edit {
        flags.push("--no-edit");
    }
    if args.allow_empty {
        flags.push("--allow-empty");
    }

    let subject_label = match args.message.as_deref() {
        Some(msg) => {
            let first = msg
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("(message)");
            truncate_chars(&sanitize_single_line(first), 56)
        }
        None => "(keep existing message)".to_string(),
    };
    let approval_title = if flags.is_empty() {
        format!("Git commit: {subject_label}")
    } else {
        format!("Git commit ({}): {subject_label}", flags.join(" "))
    };

    let mut preview = String::new();
    writeln!(preview, "Branch: {}", sanitize_single_line(&branch)).unwrap();
    if args.amend
        && let Some(head) = head_summary.as_deref()
    {
        writeln!(preview, "Amending HEAD: {}", sanitize_single_line(head)).unwrap();
    } else if let Some(head) = head_summary.as_deref() {
        writeln!(preview, "HEAD: {}", sanitize_single_line(head)).unwrap();
    }
    if !flags.is_empty() {
        writeln!(preview, "Options: {}", flags.join(" ")).unwrap();
    }
    if !rel_paths.is_empty() {
        let joined = rel_paths
            .iter()
            .take(10)
            .map(|p| sanitize_single_line(p))
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if rel_paths.len() > 10 {
            format!(" (+{} more)", rel_paths.len() - 10)
        } else {
            String::new()
        };
        writeln!(preview, "Scope: {} path(s): {joined}{suffix}", rel_paths.len()).unwrap();
    } else if args.all {
        writeln!(preview, "Scope: --all (staged + modified/deleted tracked files)").unwrap();
    } else {
        writeln!(preview, "Scope: staged index").unwrap();
    }

    if let Some(msg) = args.message.as_deref() {
        writeln!(preview, "\nMessage:").unwrap();
        for line in msg.lines().take(24) {
            writeln!(preview, "  {}", sanitize_single_line(line)).unwrap();
        }
        let total_msg_lines = msg.lines().count();
        if total_msg_lines > 24 {
            writeln!(preview, "  ... ({} more lines)", total_msg_lines - 24).unwrap();
        }
    } else {
        let existing_msg = repo
            .run_git(&["log", "-1", "--pretty=format:%B"])
            .unwrap_or_default();
        writeln!(preview, "\nMessage (kept from HEAD via --no-edit):").unwrap();
        for line in existing_msg.trim_end().lines().take(16) {
            writeln!(preview, "  {}", sanitize_single_line(line)).unwrap();
        }
    }

    writeln!(preview, "\nChanges ({}):", change_lines.len()).unwrap();
    if change_lines.is_empty() {
        writeln!(preview, "  (no working-tree/index changes)").unwrap();
    } else {
        for line in change_lines.iter().take(30) {
            writeln!(preview, "  {}", sanitize_single_line(line)).unwrap();
        }
        if change_lines.len() > 30 {
            writeln!(preview, "  ... ({} more entries)", change_lines.len() - 30).unwrap();
        }
    }
    if args.all && skipped_untracked > 0 {
        writeln!(
            preview,
            "\nNote: {skipped_untracked} untracked file(s) will NOT be staged by --all."
        )
        .unwrap();
    }

    let approval_preview = truncate_output_lines(
        preview.trim_end().to_string(),
        MAX_COMMIT_PREVIEW_LINES,
        "commit preview",
        "details truncated",
    );

    Ok(PreparedGitCommit {
        message: args.message,
        rel_paths,
        all: args.all,
        signoff: args.signoff,
        amend: args.amend,
        use_no_edit,
        allow_empty: args.allow_empty,
        has_head,
        approval_title,
        approval_preview,
    })
}

fn execute_git_commit(
    repo: &RepoContext,
    prepared: PreparedGitCommit,
) -> Result<String, ToolError> {
    if !prepared.rel_paths.is_empty() {
        let mut add_args: Vec<&str> = Vec::with_capacity(prepared.rel_paths.len() + 2);
        add_args.push("add");
        add_args.push("--");
        add_args.extend(prepared.rel_paths.iter().map(String::as_str));
        repo.run_git(&add_args)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
    }

    let mut commit_args: Vec<&str> = vec!["commit"];
    if prepared.amend {
        commit_args.push("--amend");
    }
    if prepared.signoff {
        commit_args.push("--signoff");
    }
    if prepared.all {
        commit_args.push("--all");
    }
    if prepared.allow_empty {
        commit_args.push("--allow-empty");
    }
    if prepared.use_no_edit {
        commit_args.push("--no-edit");
    } else {
        commit_args.push("-F");
        commit_args.push("-");
    }
    if !prepared.rel_paths.is_empty() && prepared.has_head {
        commit_args.push("--only");
        commit_args.push("--");
        commit_args.extend(prepared.rel_paths.iter().map(String::as_str));
    }

    let commit_out = repo
        .run_git_with_stdin(&commit_args, prepared.message.as_deref().map(str::as_bytes))
        .map_err(|e| ToolError::Execution(e.to_string()))?;

    let summary = repo
        .run_git(&[
            "show",
            "--no-ext-diff",
            "--no-textconv",
            "--no-patch",
            "--stat",
            "HEAD",
        ])
        .unwrap_or_default();

    let out = if summary.trim().is_empty() {
        commit_out
    } else {
        summary
    };
    Ok(truncate_output_lines(
        out,
        200,
        "commit summary",
        "use repo_git_show to inspect the full commit",
    ))
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn parse_leading_usize(s: &str) -> Option<usize> {
    s.split_whitespace().next()?.parse::<usize>().ok()
}

fn parse_git_stat_summary_line(line: &str) -> Option<(usize, Option<usize>, Option<usize>)> {
    if !line.contains(" file changed") && !line.contains(" files changed") {
        return None;
    }
    let mut files = None;
    let mut insertions = None;
    let mut deletions = None;
    for seg in line.split(',') {
        let seg = seg.trim();
        if seg.contains("file changed") || seg.contains("files changed") {
            files = parse_leading_usize(seg);
        } else if seg.contains("insertion") {
            insertions = parse_leading_usize(seg);
        } else if seg.contains("deletion") {
            deletions = parse_leading_usize(seg);
        }
    }
    Some((files?, insertions, deletions))
}

fn parse_stat_line_into(
    line: &str,
    files_changed: &mut Option<usize>,
    insertions: &mut Option<usize>,
    deletions: &mut Option<usize>,
    stat_rows: &mut Vec<Vec<ToolDisplaySpan>>,
) {
    if let Some((f, ins, del)) = parse_git_stat_summary_line(line) {
        *files_changed = Some(f);
        *insertions = ins;
        *deletions = del;
    } else if let Some((path, stat_sum)) = line.trim().split_once(" | ")
        && stat_rows.len() < MAX_DISPLAY_ROWS
    {
        stat_rows.push(build_git_stat_row(path.trim(), stat_sum.trim()));
    }
}

fn build_git_commit_display(tool: &str, raw: &str, show_subject: bool) -> ToolDisplay {
    let body = raw.trim();
    let mut short_hash: Option<String> = None;
    let mut subject: Option<String> = None;
    let mut files_changed: Option<usize> = None;
    let mut insertions: Option<usize> = None;
    let mut deletions: Option<usize> = None;
    let mut stat_rows: Vec<Vec<ToolDisplaySpan>> = Vec::new();
    let mut diff_lines = Vec::new();

    if body.starts_with("commit ") {
        let (header_and_stat, diff_part) = match body.find("\ndiff --git ") {
            Some(idx) => (&body[..idx], Some(&body[idx + 1..])),
            None => (body, None),
        };
        let mut lines = header_and_stat.lines();
        if let Some(first) = lines.next()
            && let Some(tok) = first
                .strip_prefix("commit ")
                .and_then(|s| s.split_whitespace().next())
            && tok.len() >= 7
            && tok.bytes().all(|b| b.is_ascii_hexdigit())
        {
            short_hash = Some(tok[..7].to_string());
        }
        let mut in_headers = true;
        for line in lines {
            if in_headers {
                if line.trim().is_empty() {
                    in_headers = false;
                }
                continue;
            }
            if line.starts_with("    ") && stat_rows.is_empty() {
                let trimmed = line.trim();
                if !trimmed.is_empty() && subject.is_none() {
                    subject = Some(sanitize_single_line(trimmed));
                }
                continue;
            }
            if line.starts_with(' ') && !line.starts_with("  ") {
                parse_stat_line_into(
                    line,
                    &mut files_changed,
                    &mut insertions,
                    &mut deletions,
                    &mut stat_rows,
                );
            }
        }
        if let Some(diff) = diff_part {
            let (fc, added, removed, parsed_lines) = build_unified_diff(diff);
            diff_lines = parsed_lines;
            if files_changed.is_none() && fc > 0 {
                files_changed = Some(fc);
            }
            if insertions.is_none() && deletions.is_none() && (added > 0 || removed > 0) {
                insertions = Some(added);
                deletions = Some(removed);
            }
        }
    } else if body.starts_with('[')
        && let Some((hdr, subj)) = body.lines().next().and_then(|l| l.split_once("] "))
    {
        if let Some(tok) = hdr.strip_prefix('[').and_then(|h| h.split_whitespace().last())
            && tok.len() >= 4
            && tok.bytes().all(|b| b.is_ascii_hexdigit())
        {
            short_hash = Some(tok.chars().take(7).collect());
        }
        let subj_clean = subj.trim();
        if !subj_clean.is_empty() {
            subject = Some(sanitize_single_line(subj_clean));
        }
        for line in body.lines().skip(1) {
            parse_stat_line_into(
                line,
                &mut files_changed,
                &mut insertions,
                &mut deletions,
                &mut stat_rows,
            );
        }
    }

    let stats = (insertions.is_some() || deletions.is_some())
        .then(|| format!("(+{}/-{})", insertions.unwrap_or(0), deletions.unwrap_or(0)));
    let mut badge_parts = Vec::new();
    if let Some(hash) = short_hash.as_deref()
        && show_subject
    {
        badge_parts.push(hash.to_string());
    }
    if let Some(fc) = files_changed {
        let word = if fc == 1 { "file" } else { "files" };
        badge_parts.push(format!("{fc} {word}"));
    }
    let badge =
        (!badge_parts.is_empty()).then(|| ToolBadge::new(badge_parts.join(" · "), DisplayTone::Muted));

    let header_row = show_subject
        .then_some(subject)
        .flatten()
        .map(|subj| {
            let mut spans = Vec::new();
            if let Some(hash) = short_hash {
                spans.push(ToolDisplaySpan::new(format!("{hash} "), DisplayTone::Accent));
            }
            spans.push(ToolDisplaySpan::new(subj, DisplayTone::Text));
            spans
        });

    let display_body = if !diff_lines.is_empty() {
        ToolDisplayBody::Diff {
            header_row,
            lines: diff_lines,
            footer: None,
        }
    } else if !stat_rows.is_empty() {
        let total = files_changed.unwrap_or(stat_rows.len()).max(stat_rows.len());
        let mut rows = Vec::new();
        if let Some(hr) = header_row {
            rows.push(hr);
        }
        rows.extend(stat_rows);
        ToolDisplayBody::Lines {
            rows,
            total,
            unit: "files".to_string(),
            use_search_cap: false,
        }
    } else if let Some(hr) = header_row {
        ToolDisplayBody::Lines {
            rows: vec![hr],
            total: 1,
            unit: "lines".to_string(),
            use_search_cap: false,
        }
    } else {
        ToolDisplayBody::None
    };

    ToolDisplay {
        tool: tool.to_string(),
        summary: None,
        stats,
        badge,
        body: display_body,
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
