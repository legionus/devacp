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
pub(crate) struct RepoGitStatusArgs {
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
pub(crate) struct RepoGitDiffArgs {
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
pub(crate) struct RepoGitShowArgs {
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
pub(crate) struct RepoGitLogArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Optional revision or range (e.g. "HEAD~10..HEAD", "main..feature").
    #[serde(default)]
    pub rev: Option<String>,
    /// Maximum number of commits to show (default: 15).
    #[serde(default = "default_log_limit")]
    pub limit: usize,
    /// Optional relative path to filter commit history.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional commit message substring/regex filter (`--grep`).
    #[serde(default)]
    pub grep: Option<String>,
    /// Optional commit author filter (`--author`).
    #[serde(default)]
    pub author: Option<String>,
    /// Optional pickaxe filter finding commits that added/removed text (`-S`, or regex `-G` when pickaxe_regex=true).
    #[serde(default)]
    pub pickaxe: Option<String>,
    /// Interpret `pickaxe` as a regular expression (`-G` instead of `-S`; default: false).
    #[serde(default)]
    pub pickaxe_regex: bool,
    /// Include changed files summary per commit (default: false).
    #[serde(default)]
    pub stat: bool,
}

fn default_log_limit() -> usize {
    15
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoGitBlameArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// File path relative to repository root.
    pub path: String,
    /// 1-based start line (default: 1).
    #[serde(default = "default_blame_start")]
    pub start_line: usize,
    /// 1-based inclusive end line (default: start_line + 49; span capped at 100 lines).
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Optional revision to blame at (e.g. "HEAD", "HEAD~1", commit hash; default: working tree).
    #[serde(default)]
    pub rev: Option<String>,
}

fn default_blame_start() -> usize {
    1
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct RepoGitRefsArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Maximum entries per section (branches, tags; default: 30, max: 100).
    #[serde(default = "default_refs_limit")]
    pub limit: usize,
}

fn default_refs_limit() -> usize {
    30
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoGitCommitArgs {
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
    pub(super) fn repo_git_status(
        &self,
        args: RepoGitStatusArgs,
    ) -> Result<ToolExecOutput, ToolError> {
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
            let Some(&[bx, by, _, ..]) = (line.len() >= 4).then_some(line.as_bytes()) else {
                continue;
            };
            let x = bx as char;
            let y = by as char;
            let file = line.get(3..).unwrap_or_default();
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
        let _ = writeln!(out, "Branch: {branch_line}");
        let _ = writeln!(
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
        );
        let _ = writeln!(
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
        );
        let _ = writeln!(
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
        );

        if args.include_stat {
            if let Ok(stat) = repo.run_git(&["diff", "--no-ext-diff", "--no-textconv", "--stat"])
                && !stat.trim().is_empty()
            {
                let _ = writeln!(out, "\nUnstaged diff stat:\n{}", stat.trim_end());
            }
            if let Ok(stat) = repo.run_git(&[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--cached",
                "--stat",
            ]) && !stat.trim().is_empty()
            {
                let _ = writeln!(out, "\nStaged diff stat:\n{}", stat.trim_end());
            }
        }

        let branch_clean = sanitize_single_line(branch_line.trim());
        let repo_prefix = args
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| format!("repo={}", sanitize_single_line(r)));
        let summary = match (
            repo_prefix,
            (!branch_clean.is_empty()).then_some(branch_clean),
        ) {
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
            let tone = if *code == 'D' {
                DisplayTone::Removed
            } else {
                DisplayTone::Added
            };
            push_row("staged    ", &code.to_string(), tone, file);
        }
        for (code, file) in &unstaged {
            let tone = if *code == 'D' {
                DisplayTone::Removed
            } else {
                DisplayTone::Warning
            };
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
        if let Some(base) = args
            .base
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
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
                let total = files_changed
                    .unwrap_or(stat_rows.len())
                    .max(stat_rows.len());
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
        if let Some(grep) = args
            .grep
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if grep.chars().any(|c| c.is_control()) {
                return Err(ToolError::InvalidArgs(
                    "grep filter cannot contain control characters".to_string(),
                ));
            }
            cmd_args.push(format!("--grep={grep}"));
            cmd_args.push("-i".into());
        }
        if let Some(author) = args
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if author.chars().any(char::is_control) {
                return Err(ToolError::InvalidArgs(
                    "author filter cannot contain control characters".to_string(),
                ));
            }
            cmd_args.push(format!("--author={author}"));
        }
        if let Some(pickaxe) = args.pickaxe.as_deref().filter(|s| !s.is_empty()) {
            if pickaxe.chars().any(char::is_control) {
                return Err(ToolError::InvalidArgs(
                    "pickaxe filter cannot contain control characters".to_string(),
                ));
            }
            let flag = if args.pickaxe_regex { "-G" } else { "-S" };
            cmd_args.push(format!("{flag}{pickaxe}"));
        }
        if let Some(rev) = args.rev.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            RepoContext::validate_git_rev(rev)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            if rev.contains(':') {
                return Err(ToolError::InvalidArgs(
                    "Invalid git revision: ':' object syntax is not allowed".to_string(),
                ));
            }
            cmd_args.push(rev.to_string());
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
                        ToolDisplaySpan::new(
                            sanitize_single_line(subject.trim()),
                            DisplayTone::Text,
                        ),
                    ]);
                }
            }
        }
        let word = if total_commits == 1 {
            "commit"
        } else {
            "commits"
        };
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

    pub(super) fn repo_git_blame(
        &self,
        args: RepoGitBlameArgs,
    ) -> Result<ToolExecOutput, ToolError> {
        const MAX_BLAME_SPAN: usize = 100;
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let target = resolve_public_repo_path(repo, &args.path)?;
        let rel = repo.relative_display(&target);
        let start = args.start_line.max(1);
        let raw_end = args.end_line.unwrap_or(start + 49).max(start);
        let end = raw_end.min(start + MAX_BLAME_SPAN - 1);

        let rev_opt = args.rev.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(rev) = rev_opt {
            RepoContext::validate_git_rev(rev)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            if rev.contains(':') {
                return Err(ToolError::InvalidArgs(
                    "Invalid git revision: ':' object syntax is not allowed".to_string(),
                ));
            }
        } else if !target.is_file() {
            return Err(ToolError::Execution(format!("File does not exist: {rel}")));
        }

        let range = format!("{start},{end}");
        let mut cmd_args: Vec<String> =
            vec!["blame".into(), "--porcelain".into(), "-L".into(), range];
        if let Some(rev) = rev_opt {
            cmd_args.push(rev.to_string());
        }
        cmd_args.push("--".into());
        cmd_args.push(rel.clone());

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let porcelain = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let (blame_lines, legend) = parse_git_blame_porcelain(&porcelain);
        if blame_lines.is_empty() {
            return Ok(ToolExecOutput::simple(
                format!("(no blame lines for {rel})"),
                ToolDisplay {
                    badge: Some(ToolBadge::new("empty", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("repo_git_blame")
                },
            ));
        }

        let header = match rev_opt {
            Some(rev) => format!("Blame {rel}@{rev} (L{start}-L{end}):"),
            None => format!("Blame {rel} (L{start}-L{end}):"),
        };
        let mut out = format!("{header}\n");
        for line in &blame_lines {
            out.push_str(line);
            out.push('\n');
        }
        if !legend.is_empty() {
            out.push_str("\nCommits:\n");
            for entry in &legend {
                out.push_str("  ");
                out.push_str(entry);
                out.push('\n');
            }
        }
        let text =
            truncate_output_lines(out, 250, "blame output", "narrow start_line/end_line range");
        let badge_text = format!(
            "{} {} · {} {}",
            blame_lines.len(),
            if blame_lines.len() == 1 {
                "line"
            } else {
                "lines"
            },
            legend.len(),
            if legend.len() == 1 {
                "commit"
            } else {
                "commits"
            }
        );
        Ok(ToolExecOutput::simple(
            text,
            ToolDisplay {
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("repo_git_blame")
            },
        ))
    }

    pub(super) fn repo_git_refs(&self, args: RepoGitRefsArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let limit = args.limit.clamp(1, 100);
        let mut out = String::new();

        let head_branch = repo
            .run_git(&["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "(unborn)".to_string());
        let head_oid = repo
            .run_git(&["rev-parse", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "-".to_string());
        let _ = writeln!(out, "HEAD: {head_branch} ({head_oid})");

        let mut branch_count = 0usize;
        let _ = writeln!(out, "\nBranches:");
        if let Ok(raw) = repo.run_git(&[
            "branch",
            "--format=%(HEAD)\t%(refname:short)\t%(objectname:short)\t%(upstream:short)",
        ]) {
            let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
            branch_count = lines.len();
            if lines.is_empty() {
                let _ = writeln!(out, "  (none)");
            } else {
                for line in lines.iter().take(limit) {
                    let mut parts = line.split('\t');
                    let marker = parts.next().unwrap_or(" ");
                    let name = sanitize_single_line(parts.next().unwrap_or(""));
                    let oid = parts.next().unwrap_or("");
                    let upstream = parts.next().unwrap_or("");
                    let prefix = if marker == "*" { "*" } else { " " };
                    if upstream.is_empty() {
                        let _ = writeln!(out, "  {prefix} {name}  {oid}");
                    } else {
                        let _ = writeln!(
                            out,
                            "  {prefix} {name}  {oid} -> {}",
                            sanitize_single_line(upstream)
                        );
                    }
                }
                if lines.len() > limit {
                    let _ = writeln!(out, "  ... ({} more branches)", lines.len() - limit);
                }
            }
        } else {
            let _ = writeln!(out, "  (unavailable)");
        }

        let _ = writeln!(out, "\nRemotes:");
        if let Ok(raw) = repo.run_git(&["remote"]) {
            let remotes: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
            if remotes.is_empty() {
                let _ = writeln!(out, "  (none)");
            } else {
                for r in remotes.iter().take(limit) {
                    let _ = writeln!(out, "  {}", sanitize_single_line(r.trim()));
                }
            }
        } else {
            let _ = writeln!(out, "  (none)");
        }

        let mut tag_count = 0usize;
        let _ = writeln!(out, "\nRecent tags:");
        if let Ok(raw) = repo.run_git(&[
            "tag",
            "--sort=-creatordate",
            "--format=%(refname:short)\t%(objectname:short)\t%(creatordate:short)",
        ]) {
            let tags: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
            tag_count = tags.len();
            if tags.is_empty() {
                let _ = writeln!(out, "  (none)");
            } else {
                for line in tags.iter().take(limit) {
                    let mut parts = line.split('\t');
                    let name = sanitize_single_line(parts.next().unwrap_or(""));
                    let oid = parts.next().unwrap_or("");
                    let date = parts.next().unwrap_or("");
                    let _ = writeln!(out, "  {name}  {oid}  {date}");
                }
                if tags.len() > limit {
                    let _ = writeln!(out, "  ... ({} more tags)", tags.len() - limit);
                }
            }
        } else {
            let _ = writeln!(out, "  (none)");
        }

        let badge = format!(
            "{branch_count} {} · {tag_count} {}",
            if branch_count == 1 {
                "branch"
            } else {
                "branches"
            },
            if tag_count == 1 { "tag" } else { "tags" }
        );
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                badge: Some(ToolBadge::new(badge, DisplayTone::Muted)),
                ..ToolDisplay::minimal("repo_git_refs")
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
            let Some(&[bx, by, _, ..]) = (line.len() >= 4).then_some(line.as_bytes()) else {
                continue;
            };
            let x = bx as char;
            let y = by as char;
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
    let _ = writeln!(preview, "Branch: {}", sanitize_single_line(&branch));
    if args.amend
        && let Some(head) = head_summary.as_deref()
    {
        let _ = writeln!(preview, "Amending HEAD: {}", sanitize_single_line(head));
    } else if let Some(head) = head_summary.as_deref() {
        let _ = writeln!(preview, "HEAD: {}", sanitize_single_line(head));
    }
    if !flags.is_empty() {
        let _ = writeln!(preview, "Options: {}", flags.join(" "));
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
        let _ = writeln!(
            preview,
            "Scope: {} path(s): {joined}{suffix}",
            rel_paths.len()
        );
    } else if args.all {
        let _ = writeln!(
            preview,
            "Scope: --all (staged + modified/deleted tracked files)"
        );
    } else {
        let _ = writeln!(preview, "Scope: staged index");
    }

    if let Some(msg) = args.message.as_deref() {
        let _ = writeln!(preview, "\nMessage:");
        for line in msg.lines().take(24) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
        let total_msg_lines = msg.lines().count();
        if total_msg_lines > 24 {
            let _ = writeln!(preview, "  ... ({} more lines)", total_msg_lines - 24);
        }
    } else {
        let existing_msg = repo
            .run_git(&["log", "-1", "--pretty=format:%B"])
            .unwrap_or_default();
        let _ = writeln!(preview, "\nMessage (kept from HEAD via --no-edit):");
        for line in existing_msg.trim_end().lines().take(16) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
    }

    let _ = writeln!(preview, "\nChanges ({}):", change_lines.len());
    if change_lines.is_empty() {
        let _ = writeln!(preview, "  (no working-tree/index changes)");
    } else {
        for line in change_lines.iter().take(30) {
            let _ = writeln!(preview, "  {}", sanitize_single_line(line));
        }
        if change_lines.len() > 30 {
            let _ = writeln!(preview, "  ... ({} more entries)", change_lines.len() - 30);
        }
    }
    if args.all && skipped_untracked > 0 {
        let _ = writeln!(
            preview,
            "\nNote: {skipped_untracked} untracked file(s) will NOT be staged by --all."
        );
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
    matches!(b.get(4), Some(b'-'))
        && matches!(b.get(7), Some(b'-'))
        && b.len() == 10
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
            Some(idx) => (body.get(..idx).unwrap_or(body), body.get(idx + 1..)),
            None => (body, None),
        };
        let mut lines = header_and_stat.lines();
        if let Some(first) = lines.next()
            && let Some(tok) = first
                .strip_prefix("commit ")
                .and_then(|s| s.split_whitespace().next())
            && tok.bytes().all(|b| b.is_ascii_hexdigit())
            && let Some(prefix) = tok.get(..7)
        {
            short_hash = Some(prefix.to_string());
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
        if let Some(tok) = hdr
            .strip_prefix('[')
            .and_then(|h| h.split_whitespace().last())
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
    let badge = (!badge_parts.is_empty())
        .then(|| ToolBadge::new(badge_parts.join(" · "), DisplayTone::Muted));

    let header_row = show_subject.then_some(subject).flatten().map(|subj| {
        let mut spans = Vec::new();
        if let Some(hash) = short_hash {
            spans.push(ToolDisplaySpan::new(
                format!("{hash} "),
                DisplayTone::Accent,
            ));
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
        let total = files_changed
            .unwrap_or(stat_rows.len())
            .max(stat_rows.len());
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

fn parse_git_blame_porcelain(porcelain: &str) -> (Vec<String>, Vec<String>) {
    use std::collections::HashSet;

    #[derive(Default, Clone)]
    struct CommitMeta {
        author: String,
        date: String,
        summary: String,
    }

    let mut meta_map: HashMap<String, CommitMeta> = HashMap::new();
    let mut legend_seen: HashSet<String> = HashSet::new();
    let mut legend: Vec<String> = Vec::new();
    let mut out_lines: Vec<String> = Vec::new();

    let mut lines = porcelain.lines().peekable();
    while let Some(header) = lines.next() {
        let mut parts = header.split_whitespace();
        let Some(oid) = parts.next() else {
            continue;
        };
        if oid.len() < 7 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let _orig_line = parts.next();
        let final_line = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);

        let entry = meta_map.entry(oid.to_string()).or_default();
        let mut code_line = String::new();
        for next_line in lines.by_ref() {
            if let Some(code) = next_line.strip_prefix('\t') {
                code_line = code.to_string();
                break;
            } else if let Some(a) = next_line.strip_prefix("author ") {
                entry.author = sanitize_single_line(a.trim());
            } else if let Some(ts) = next_line.strip_prefix("author-time ") {
                if let Ok(epoch) = ts.trim().parse::<u64>() {
                    let full = crate::util::format_unix_datetime(epoch);
                    entry.date = full.chars().take(10).collect();
                }
            } else if let Some(sum) = next_line.strip_prefix("summary ") {
                entry.summary = sanitize_single_line(sum.trim());
            }
        }

        let short_oid = oid.get(..8).unwrap_or(oid);
        let is_uncommitted = oid.bytes().all(|b| b == b'0');
        let author = if entry.author.is_empty() {
            if is_uncommitted {
                "uncommitted"
            } else {
                "unknown"
            }
        } else {
            entry.author.as_str()
        };
        let author_short = truncate_chars(author, 16);
        let date = if entry.date.is_empty() {
            "----------"
        } else {
            entry.date.as_str()
        };
        let code_bounded = truncate_long_line(&code_line, 240);
        out_lines.push(format!(
            "L{final_line:>5} {short_oid} {date} {author_short:<16} | {code_bounded}"
        ));
        if !is_uncommitted && legend_seen.insert(oid.to_string()) {
            legend.push(format!("{short_oid} {date} {}: {}", author, entry.summary));
        }
    }

    (out_lines, legend)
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
