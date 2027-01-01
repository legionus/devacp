// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only git inspection MCP tool (`status`, `diff`, `show`, `log`, `blame`, `refs`).

use super::format::{
    EMPTY_OUTPUT, MAX_TOOL_OUTPUT_BYTES, format_section_header, format_truncation_footer,
    truncate_long_line, truncate_output_lines, truncate_output_with_flag,
};
use super::worker_engine::{ToolError, ToolExecOutput, WorkerToolEngine, resolve_public_repo_path};
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_ROWS, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
    build_git_stat_row, build_unified_diff,
};
use crate::util::truncate_chars;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RepoGitOp {
    Status,
    Diff,
    Show,
    Log,
    Blame,
    Refs,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoGitArgs {
    /// Operation: status, diff, show, log, blame, or refs.
    pub op: RepoGitOp,
    /// Ref repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Revision or range (diff base, show default HEAD, log, blame).
    #[serde(default)]
    pub rev: Option<String>,
    /// Relative path (required for blame; filter for diff/show/log).
    #[serde(default)]
    pub path: Option<String>,
    /// Staged diff (--cached).
    #[serde(default)]
    pub staged: bool,
    /// Include --stat (status/show default true, log default false).
    #[serde(default)]
    pub stat: Option<bool>,
    /// Summary --stat only without patch (diff/show).
    #[serde(default)]
    pub stat_only: bool,
    /// Diff -U context lines (0..20).
    #[serde(default)]
    pub context_lines: Option<usize>,
    /// Diff -w.
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Log message filter (--grep).
    #[serde(default)]
    pub grep: Option<String>,
    /// Log author filter (--author).
    #[serde(default)]
    pub author: Option<String>,
    /// Log -S text (or -G regex if pickaxe_regex).
    #[serde(default)]
    pub pickaxe: Option<String>,
    /// Use -G for pickaxe.
    #[serde(default)]
    pub pickaxe_regex: bool,
    /// Blame 1-based start line (default 1).
    #[serde(default)]
    pub start_line: Option<usize>,
    /// Blame inclusive end line (max 100-line span).
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Max lines (diff/show: 300) or entries (log: 15, refs: 30).
    #[serde(default)]
    pub limit: Option<usize>,
}

fn default_diff_lines() -> usize {
    300
}

fn default_log_limit() -> usize {
    15
}

fn default_refs_limit() -> usize {
    30
}

impl WorkerToolEngine {
    pub fn repo_git(&self, args: RepoGitArgs) -> Result<ToolExecOutput, ToolError> {
        let repo_ref = args.repo.as_deref();
        match args.op {
            RepoGitOp::Status => self.git_status(repo_ref, args.stat.unwrap_or(true)),
            RepoGitOp::Diff => self.git_diff(&args),
            RepoGitOp::Show => self.git_show(&args),
            RepoGitOp::Log => self.git_log(&args),
            RepoGitOp::Blame => self.git_blame(&args),
            RepoGitOp::Refs => {
                self.git_refs(repo_ref, args.limit.unwrap_or_else(default_refs_limit))
            }
        }
    }

    fn git_status(
        &self,
        repo_sel: Option<&str>,
        include_stat: bool,
    ) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(repo_sel)?;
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
        let _ = writeln!(
            out,
            "branch={branch_line} | staged={} | unstaged={} | untracked={}",
            staged.len(),
            unstaged.len(),
            untracked.len()
        );
        if !staged.is_empty() {
            let _ = writeln!(out, "\n{}", format_section_header("staged"));
            for (x, f) in &staged {
                let _ = writeln!(out, "{x} {f}");
            }
        }
        if !unstaged.is_empty() {
            let _ = writeln!(out, "\n{}", format_section_header("unstaged"));
            for (y, f) in &unstaged {
                let _ = writeln!(out, "{y} {f}");
            }
        }
        if !untracked.is_empty() {
            let _ = writeln!(out, "\n{}", format_section_header("untracked"));
            for s in untracked.iter().take(50) {
                let _ = writeln!(out, "{s}");
            }
            if untracked.len() > 50 {
                let _ = writeln!(
                    out,
                    "{}",
                    format_truncation_footer(&[("omitted", (untracked.len() - 50).to_string())])
                );
            }
        }

        if include_stat {
            if let Ok(stat) = repo.run_git(&["diff", "--no-ext-diff", "--no-textconv", "--stat"])
                && !stat.trim().is_empty()
            {
                let _ = writeln!(
                    out,
                    "\n{}\n{}",
                    format_section_header("diff_stat (unstaged)"),
                    stat.trim_end()
                );
            }
            if let Ok(stat) = repo.run_git(&[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--cached",
                "--stat",
            ]) && !stat.trim().is_empty()
            {
                let _ = writeln!(
                    out,
                    "\n{}\n{}",
                    format_section_header("diff_stat (staged)"),
                    stat.trim_end()
                );
            }
        }

        let branch_clean = sanitize_single_line(branch_line.trim());
        let repo_prefix = repo_sel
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
            truncate_output_lines(out, 400),
            ToolDisplay {
                tool: "git status".to_string(),
                summary,
                stats: None,
                badge: Some(badge),
                body,
            },
        ))
    }

    fn git_diff(&self, args: &RepoGitArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let mut filter_args: Vec<String> = Vec::new();
        if args.staged {
            filter_args.push("--cached".into());
        }
        if args.ignore_whitespace {
            filter_args.push("-w".into());
        }
        if let Some(base) = args.rev.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            RepoContext::validate_git_rev(base)
                .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            if base.contains(':') {
                return Err(ToolError::InvalidArgs(
                    "Pathspec ':' inside `rev` is not allowed; pass `path` separately".to_string(),
                ));
            }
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
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no changes", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("git diff")
                },
            ));
        }

        let max_lines = args
            .limit
            .unwrap_or_else(default_diff_lines)
            .clamp(20, 2000);
        if args.stat_only {
            let text = truncate_output_lines(diff, max_lines);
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
                    tool: "git diff".to_string(),
                    summary: None,
                    stats,
                    badge,
                    body,
                },
            ));
        }

        let (mut text, was_truncated) =
            truncate_output_with_flag(diff, max_lines, MAX_TOOL_OUTPUT_BYTES);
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
                let stat_capped = truncate_output_lines(stat.trim_end().to_string(), 60);
                text = format!(
                    "{}\n{stat_capped}\n\n{text}",
                    format_section_header("diff_stat")
                );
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
                tool: "git diff".to_string(),
                summary: None,
                stats: Some(format!("(+{added}/-{removed})")),
                badge,
                body,
            },
        ))
    }

    fn git_show(&self, args: &RepoGitArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let rev = args
            .rev
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        RepoContext::validate_git_rev(rev).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if rev.contains(':') {
            return Err(ToolError::InvalidArgs(
                "Invalid git revision: ':' object syntax is not allowed (use repo_read to read files)"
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
        if args.stat_only {
            cmd_args.push("--no-patch".into());
            cmd_args.push("--stat".into());
        } else {
            cmd_args.push("--patch".into());
            if args.stat.unwrap_or(true) {
                cmd_args.push("--stat".into());
            }
        }
        cmd_args.push(commit_oid.to_string());

        push_optional_repo_path(repo, &mut cmd_args, args.path.as_deref(), true)?;

        let arg_refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        let output = repo
            .run_git(&arg_refs)
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        if output.trim().is_empty() {
            return Ok(ToolExecOutput::simple(
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("empty", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("git show")
                },
            ));
        }
        let max_lines = args
            .limit
            .unwrap_or_else(default_diff_lines)
            .clamp(20, 2000);
        let text = truncate_output_lines(output, max_lines);
        let display = build_git_commit_display("git show", &text, true);
        Ok(ToolExecOutput::simple(text, display))
    }

    fn git_log(&self, args: &RepoGitArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let limit = args.limit.unwrap_or_else(default_log_limit).clamp(1, 100);
        let limit_str = format!("-n{limit}");
        let mut cmd_args: Vec<String> = vec![
            "log".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
            limit_str,
            "--date=short".into(),
            "--pretty=format:%h %ad %an | %s".into(),
        ];
        if args.stat.unwrap_or(false) {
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
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no commits", DisplayTone::Warning)),
                    ..ToolDisplay::minimal("git log")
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
            truncate_output_lines(log, 400),
            ToolDisplay {
                tool: "git log".to_string(),
                summary: None,
                stats: None,
                badge: (total_commits > 0)
                    .then(|| ToolBadge::new(format!("{total_commits} {word}"), DisplayTone::Muted)),
                body,
            },
        ))
    }

    fn git_blame(&self, args: &RepoGitArgs) -> Result<ToolExecOutput, ToolError> {
        const MAX_BLAME_SPAN: usize = 100;
        let path = args
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs("`path` is required for op=\"blame\"".into()))?;
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let target = resolve_public_repo_path(repo, path)?;
        let rel = repo.relative_display(&target);
        let start = args.start_line.unwrap_or(1).max(1);
        let raw_end = args.end_line.unwrap_or(start.saturating_add(49)).max(start);
        let end = raw_end.min(start.saturating_add(MAX_BLAME_SPAN - 1));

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
        let mut cmd_args: Vec<String> = vec![
            "blame".into(),
            "--no-textconv".into(),
            "--porcelain".into(),
            "-L".into(),
            range,
        ];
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
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("empty", DisplayTone::Muted)),
                    ..ToolDisplay::minimal("git blame")
                },
            ));
        }

        let label = match rev_opt {
            Some(rev) => format!("{rel}@{rev}"),
            None => rel,
        };
        let mut out = format!("path={label} | lines={start}-{end}\n");
        for line in &blame_lines {
            out.push_str(line);
            out.push('\n');
        }
        if !legend.is_empty() {
            let _ = writeln!(out, "\n{}", format_section_header("commits"));
            for entry in &legend {
                out.push_str(entry);
                out.push('\n');
            }
        }
        let text = truncate_output_lines(out, 250);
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
                ..ToolDisplay::minimal("git blame")
            },
        ))
    }

    fn git_refs(&self, repo_sel: Option<&str>, limit: usize) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(repo_sel)?;
        let limit = limit.clamp(1, 100);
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
        let _ = writeln!(out, "head={head_branch} ({head_oid})");

        let mut branch_count = 0usize;
        let _ = writeln!(out, "\n{}", format_section_header("branches"));
        if let Ok(raw) = repo.run_git(&[
            "branch",
            "--format=%(HEAD)\t%(refname:short)\t%(objectname:short)\t%(upstream:short)",
        ]) {
            let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
            branch_count = lines.len();
            if lines.is_empty() {
                let _ = writeln!(out, "{EMPTY_OUTPUT}");
            } else {
                for line in lines.iter().take(limit) {
                    let mut parts = line.split('\t');
                    let marker = parts.next().unwrap_or(" ");
                    let name = sanitize_single_line(parts.next().unwrap_or(""));
                    let oid = parts.next().unwrap_or("");
                    let upstream = parts.next().unwrap_or("");
                    let prefix = if marker == "*" { "* " } else { "" };
                    if upstream.is_empty() {
                        let _ = writeln!(out, "{prefix}{name} {oid}");
                    } else {
                        let _ = writeln!(
                            out,
                            "{prefix}{name} {oid} -> {}",
                            sanitize_single_line(upstream)
                        );
                    }
                }
                if lines.len() > limit {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_truncation_footer(&[("omitted", (lines.len() - limit).to_string())])
                    );
                }
            }
        } else {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        }

        let _ = writeln!(out, "\n{}", format_section_header("remotes"));
        if let Ok(raw) = repo.run_git(&["remote"]) {
            let remotes: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
            if remotes.is_empty() {
                let _ = writeln!(out, "{EMPTY_OUTPUT}");
            } else {
                for r in remotes.iter().take(limit) {
                    let _ = writeln!(out, "{}", sanitize_single_line(r.trim()));
                }
            }
        } else {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        }

        let mut tag_count = 0usize;
        let _ = writeln!(out, "\n{}", format_section_header("tags"));
        if let Ok(raw) = repo.run_git(&[
            "tag",
            "--sort=-creatordate",
            "--format=%(refname:short)\t%(objectname:short)\t%(creatordate:short)",
        ]) {
            let tags: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
            tag_count = tags.len();
            if tags.is_empty() {
                let _ = writeln!(out, "{EMPTY_OUTPUT}");
            } else {
                for line in tags.iter().take(limit) {
                    let mut parts = line.split('\t');
                    let name = sanitize_single_line(parts.next().unwrap_or(""));
                    let oid = parts.next().unwrap_or("");
                    let date = parts.next().unwrap_or("");
                    let _ = writeln!(out, "{name} {oid} {date}");
                }
                if tags.len() > limit {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_truncation_footer(&[("omitted", (tags.len() - limit).to_string())])
                    );
                }
            }
        } else {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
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
                ..ToolDisplay::minimal("git refs")
            },
        ))
    }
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

pub fn build_git_commit_display(tool: &str, raw: &str, show_subject: bool) -> ToolDisplay {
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
            "{final_line}|{short_oid} {date} {author_short} | {code_bounded}"
        ));
        if !is_uncommitted && legend_seen.insert(oid.to_string()) {
            legend.push(format!("{short_oid} {date} {}: {}", author, entry.summary));
        }
    }

    (out_lines, legend)
}

pub fn push_optional_repo_path(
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
