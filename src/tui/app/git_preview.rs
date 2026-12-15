// SPDX-License-Identifier: GPL-2.0-or-later

//! Structured output parsers for `repo_git_*` MCP tool responses.

use super::DiffPreviewLine;
use crate::loop_guard::LOOP_WARN_PREFIX;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedGitStatusOutput {
    pub branch: String,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub staged: Vec<(String, String)>,
    pub unstaged: Vec<(String, String)>,
    pub untracked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitLogEntry {
    pub hash: String,
    pub date: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedGitLogOutput {
    pub no_commits: bool,
    pub commits: Vec<GitLogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedGitDiffOutput {
    pub no_diff: bool,
    pub file_count: usize,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<DiffPreviewLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitStatFileLine {
    pub path: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedGitCommitOutput {
    pub empty: bool,
    pub short_hash: Option<String>,
    pub subject: Option<String>,
    pub files_changed: Option<usize>,
    pub insertions: Option<usize>,
    pub deletions: Option<usize>,
    pub stat_files: Vec<GitStatFileLine>,
    pub diff_lines: Vec<DiffPreviewLine>,
}

fn strip_loop_warning_banner(raw: &str) -> &str {
    if raw.starts_with(LOOP_WARN_PREFIX)
        && let Some((_, rest)) = raw.split_once("\n\n")
    {
        return rest;
    }
    raw
}

fn parse_section_count(line: &str, prefix: &str) -> Option<usize> {
    line.strip_prefix(prefix)
        .and_then(|s| s.strip_suffix("):"))
        .and_then(|n| n.trim().parse::<usize>().ok())
}

pub(crate) fn parse_repo_git_status_output(raw: &str) -> Option<ParsedGitStatusOutput> {
    let body = strip_loop_warning_banner(raw).trim();
    let mut lines = body.lines();
    let first = lines.next()?.trim();
    let branch = sanitize_single_line(first.strip_prefix("Branch: ")?.trim());

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum Section {
        None,
        Staged,
        Unstaged,
        Untracked,
        DiffStat,
    }

    let mut section = Section::None;
    let mut staged_hdr = 0usize;
    let mut unstaged_hdr = 0usize;
    let mut untracked_hdr = 0usize;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(n) = parse_section_count(trimmed, "Staged (") {
            staged_hdr = n;
            section = Section::Staged;
            continue;
        }
        if let Some(n) = parse_section_count(trimmed, "Unstaged (") {
            unstaged_hdr = n;
            section = Section::Unstaged;
            continue;
        }
        if let Some(n) = parse_section_count(trimmed, "Untracked (") {
            untracked_hdr = n;
            section = Section::Untracked;
            continue;
        }
        if trimmed == "Unstaged diff stat:" || trimmed == "Staged diff stat:" {
            section = Section::DiffStat;
            continue;
        }
        if trimmed == "(none)" || section == Section::DiffStat {
            continue;
        }

        match section {
            Section::Staged => {
                if let Some((code, path)) = trimmed.split_once(char::is_whitespace) {
                    let clean_path = sanitize_single_line(path.trim());
                    if !clean_path.is_empty() {
                        staged.push((sanitize_single_line(code), clean_path));
                    }
                }
            }
            Section::Unstaged => {
                if let Some((code, path)) = trimmed.split_once(char::is_whitespace) {
                    let clean_path = sanitize_single_line(path.trim());
                    if !clean_path.is_empty() {
                        unstaged.push((sanitize_single_line(code), clean_path));
                    }
                }
            }
            Section::Untracked => {
                let clean_path = sanitize_single_line(trimmed);
                if !clean_path.is_empty() {
                    untracked.push(clean_path);
                }
            }
            Section::None | Section::DiffStat => {}
        }
    }

    Some(ParsedGitStatusOutput {
        branch,
        staged_count: staged_hdr.max(staged.len()),
        unstaged_count: unstaged_hdr.max(unstaged.len()),
        untracked_count: untracked_hdr.max(untracked.len()),
        staged,
        unstaged,
        untracked,
    })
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

pub(crate) fn parse_repo_git_log_output(raw: &str) -> Option<ParsedGitLogOutput> {
    let body = strip_loop_warning_banner(raw).trim();
    if body == "(no commits found)" {
        return Some(ParsedGitLogOutput {
            no_commits: true,
            commits: Vec::new(),
        });
    }

    let mut commits = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((hash, rest)) = trimmed.split_once(' ') else {
            continue;
        };
        if !(4..=40).contains(&hash.len()) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let rest = rest.trim_start();
        let Some((date, after_date)) = rest.split_once(' ') else {
            continue;
        };
        if !is_iso_date(date) {
            continue;
        }
        let Some((_, subject)) = after_date.split_once(" | ") else {
            continue;
        };
        commits.push(GitLogEntry {
            hash: hash.to_string(),
            date: date.to_string(),
            subject: sanitize_single_line(subject.trim()),
        });
    }

    if commits.is_empty() {
        None
    } else {
        Some(ParsedGitLogOutput {
            no_commits: false,
            commits,
        })
    }
}

fn push_unique_file(files: &mut Vec<String>, raw_name: &str) {
    let name = sanitize_single_line(raw_name.trim());
    if !name.is_empty() && name != "/dev/null" && !files.contains(&name) {
        files.push(name);
    }
}

fn extract_diff_git_dest(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("diff --git ")?;
    let (_, dst) = rest.rsplit_once(" b/")?;
    let trimmed = dst.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_unified_diff(raw: &str) -> (usize, usize, usize, Vec<DiffPreviewLine>) {
    let mut files: Vec<String> = Vec::new();
    let mut stanza_dst: Option<&str> = None;
    let mut stanza_recorded = false;
    let mut pending_old: Option<&str> = None;
    let mut added = 0usize;
    let mut removed = 0usize;

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            if let Some(dst) = stanza_dst
                && !stanza_recorded
            {
                push_unique_file(&mut files, dst);
            }
            stanza_dst = extract_diff_git_dest(line);
            stanza_recorded = false;
            pending_old = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            let trimmed = rest.trim();
            pending_old = (trimmed != "/dev/null").then(|| trimmed.strip_prefix("a/").unwrap_or(trimmed));
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                if let Some(old) = pending_old.take() {
                    push_unique_file(&mut files, old);
                    stanza_recorded = true;
                }
            } else {
                push_unique_file(&mut files, trimmed.strip_prefix("b/").unwrap_or(trimmed));
                stanza_recorded = true;
                pending_old = None;
            }
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    if let Some(dst) = stanza_dst
        && !stanza_recorded
    {
        push_unique_file(&mut files, dst);
    }

    let file_count = files.len();
    let multi_file = file_count > 1;
    let mut diff_lines = Vec::new();

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            if multi_file && let Some(dst) = extract_diff_git_dest(line) {
                diff_lines.push(DiffPreviewLine::Hunk(format!(
                    "── {} ──",
                    sanitize_single_line(dst)
                )));
            }
            continue;
        }
        if [
            "index ",
            "old mode ",
            "new mode ",
            "deleted file mode ",
            "new file mode ",
            "similarity index ",
            "dissimilarity index ",
            "rename from ",
            "rename to ",
            "copy from ",
            "copy to ",
            "--- ",
            "+++ ",
        ]
        .iter()
        .any(|p| line.starts_with(p))
        {
            continue;
        }

        if line.starts_with("Binary files ") || line.starts_with("@@") {
            diff_lines.push(DiffPreviewLine::Hunk(sanitize_terminal_text(line)));
        } else if line.starts_with("... (") && line.contains("truncated at ") {
            let clean = line.trim_start_matches("... ");
            diff_lines.push(DiffPreviewLine::Hunk(format!(
                "… {}",
                sanitize_terminal_text(clean)
            )));
        } else if let Some(rest) = line.strip_prefix('+') {
            diff_lines.push(DiffPreviewLine::Added(sanitize_terminal_text(rest)));
        } else if let Some(rest) = line.strip_prefix('-') {
            diff_lines.push(DiffPreviewLine::Removed(sanitize_terminal_text(rest)));
        } else {
            let clean = line.strip_prefix(' ').unwrap_or(line);
            diff_lines.push(DiffPreviewLine::Context(sanitize_terminal_text(clean)));
        }
    }

    (file_count, added, removed, diff_lines)
}

pub(crate) fn parse_repo_git_diff_output(raw: &str) -> Option<ParsedGitDiffOutput> {
    let body = strip_loop_warning_banner(raw).trim();
    if body == "(no diff)" {
        return Some(ParsedGitDiffOutput {
            no_diff: true,
            file_count: 0,
            added: 0,
            removed: 0,
            lines: Vec::new(),
        });
    }
    if !body.contains("diff --git ")
        && !body.contains("\n@@ ")
        && !body.starts_with("@@ ")
        && !body.contains("\n+++ ")
    {
        return None;
    }

    let (file_count, added, removed, lines) = parse_unified_diff(body);
    Some(ParsedGitDiffOutput {
        no_diff: false,
        file_count,
        added,
        removed,
        lines,
    })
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

pub(crate) fn parse_repo_git_commit_output(raw: &str) -> Option<ParsedGitCommitOutput> {
    let body = strip_loop_warning_banner(raw).trim();
    if body == "(empty commit output)" {
        return Some(ParsedGitCommitOutput {
            empty: true,
            short_hash: None,
            subject: None,
            files_changed: None,
            insertions: None,
            deletions: None,
            stat_files: Vec::new(),
            diff_lines: Vec::new(),
        });
    }

    let mut short_hash = None;
    let mut subject = None;
    let mut files_changed = None;
    let mut insertions = None;
    let mut deletions = None;
    let mut stat_files = Vec::new();
    let mut diff_lines = Vec::new();

    if body.starts_with("commit ") {
        let (header_and_stat, diff_part) = match body.find("\ndiff --git ") {
            Some(idx) => (&body[..idx], Some(&body[idx + 1..])),
            None => (body, None),
        };

        let mut lines = header_and_stat.lines();
        if let Some(first) = lines.next()
            && let Some(tok) = first.strip_prefix("commit ").and_then(|s| s.split_whitespace().next())
            && tok.len() >= 7
            && tok.bytes().all(|b| b.is_ascii_hexdigit())
        {
            short_hash = Some(tok[..7].to_string());
        } else {
            return None;
        }

        let mut in_headers = true;
        for line in lines {
            if in_headers {
                if line.trim().is_empty() {
                    in_headers = false;
                }
                continue;
            }
            if line.starts_with("    ") && stat_files.is_empty() {
                let trimmed = line.trim();
                if !trimmed.is_empty() && subject.is_none() {
                    subject = Some(sanitize_single_line(trimmed));
                }
                continue;
            }
            if line.starts_with(' ') && !line.starts_with("  ") {
                if let Some((f, ins, del)) = parse_git_stat_summary_line(line) {
                    files_changed = Some(f);
                    insertions = ins;
                    deletions = del;
                } else if let Some((path, summary)) = line.trim().split_once(" | ") {
                    stat_files.push(GitStatFileLine {
                        path: sanitize_single_line(path.trim()),
                        summary: sanitize_single_line(summary.trim()),
                    });
                }
            }
        }

        if let Some(diff) = diff_part {
            let (file_count, added, removed, parsed_lines) = parse_unified_diff(diff);
            diff_lines = parsed_lines;
            if files_changed.is_none() && file_count > 0 {
                files_changed = Some(file_count);
            }
            if insertions.is_none() && deletions.is_none() && (added > 0 || removed > 0) {
                insertions = Some(added);
                deletions = Some(removed);
            }
        }
    } else if body.starts_with('[') {
        let mut lines = body.lines();
        let first = lines.next()?;
        let (hdr, subj) = first.split_once("] ")?;
        let tok = hdr.strip_prefix('[')?.split_whitespace().last()?;
        if tok.len() >= 4 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            short_hash = Some(tok.chars().take(7).collect());
        }
        let subj_clean = subj.trim();
        if !subj_clean.is_empty() {
            subject = Some(sanitize_single_line(subj_clean));
        }
        for line in lines {
            if let Some((f, ins, del)) = parse_git_stat_summary_line(line) {
                files_changed = Some(f);
                insertions = ins;
                deletions = del;
            } else if let Some((path, summary)) = line.trim().split_once(" | ") {
                stat_files.push(GitStatFileLine {
                    path: sanitize_single_line(path.trim()),
                    summary: sanitize_single_line(summary.trim()),
                });
            }
        }
    } else {
        return None;
    }

    if short_hash.is_none()
        && subject.is_none()
        && stat_files.is_empty()
        && diff_lines.is_empty()
    {
        return None;
    }

    Some(ParsedGitCommitOutput {
        empty: false,
        short_hash,
        subject,
        files_changed,
        insertions,
        deletions,
        stat_files,
        diff_lines,
    })
}
