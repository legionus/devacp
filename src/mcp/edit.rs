// SPDX-License-Identifier: GPL-2.0-or-later

//! Controlled primary-repository write, targeted edit, and unified patch tools.

use crate::checkpoint::CheckpointManager;
use crate::mcp::tools::{ToolError, resolve_public_repo_path};
use crate::repo::RepoContext;
use crate::tool_display::{
    ToolDisplay, ToolDisplayBody, build_lcs_edit_diff, build_write_file_diff,
};
use crate::util::{Sha256, sha256_hex};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_WRITE_FILE_BYTES: usize = 1024 * 1024;
const MAX_PREVIEW_LINES: usize = 80;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RepoEditKind {
    #[default]
    Edit,
    Write,
    Delete,
    Move,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoEditOp {
    /// Exact existing text to replace.
    pub old_text: String,
    /// Replacement text.
    pub new_text: String,
    /// Replace all occurrences.
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoEditArgs {
    /// Operation: edit (default), write, delete, or move.
    #[serde(default)]
    pub op: RepoEditKind,
    /// Target file path (source path for move).
    pub path: String,
    /// Exact snippet to replace (edit).
    #[serde(default)]
    pub old_text: Option<String>,
    /// Replacement text (edit).
    #[serde(default)]
    pub new_text: Option<String>,
    /// Replace all occurrences (edit).
    #[serde(default)]
    pub replace_all: bool,
    /// Sequential edits batch, max 50 (edit; omit old_text/new_text).
    #[serde(default)]
    pub edits: Vec<RepoEditOp>,
    /// Full UTF-8 file contents, max 1 MiB (write).
    #[serde(default)]
    pub content: Option<String>,
    /// Destination path (move).
    #[serde(default)]
    pub to: Option<String>,
    /// Allow overwriting destination (move).
    #[serde(default)]
    pub overwrite: bool,
}

struct WriteFileInput {
    path: String,
    content: String,
}

struct EditFileInput {
    path: String,
    old_text: Option<String>,
    new_text: Option<String>,
    replace_all: bool,
    edits: Vec<RepoEditOp>,
}

struct MoveFileInput {
    from: String,
    to: String,
    overwrite: bool,
}

pub(crate) fn prepare_repo_edit(
    repo: &RepoContext,
    args: RepoEditArgs,
) -> Result<PreparedWrite, ToolError> {
    match args.op {
        RepoEditKind::Edit => prepare_edit(
            repo,
            EditFileInput {
                path: args.path,
                old_text: args.old_text,
                new_text: args.new_text,
                replace_all: args.replace_all,
                edits: args.edits,
            },
        ),
        RepoEditKind::Write => {
            let content = args.content.ok_or_else(|| {
                ToolError::InvalidArgs("`content` is required for op=\"write\"".into())
            })?;
            prepare_write_file(
                repo,
                WriteFileInput {
                    path: args.path,
                    content,
                },
            )
        }
        RepoEditKind::Delete => prepare_delete_file(repo, &args.path),
        RepoEditKind::Move => {
            let to = args
                .to
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ToolError::InvalidArgs("`to` is required for op=\"move\"".into()))?;
            prepare_move_file(
                repo,
                MoveFileInput {
                    from: args.path,
                    to,
                    overwrite: args.overwrite,
                },
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ExpectedFileState {
    MustNotExist,
    Sha256 { digest: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PreparedFileOp {
    Write {
        rel_path: String,
        content: String,
        summary_note: Option<String>,
        #[serde(default)]
        expected_state: Option<ExpectedFileState>,
    },
    Delete {
        rel_path: String,
    },
    Move {
        from_rel: String,
        to_rel: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PreparedWrite {
    pub ops: Vec<PreparedFileOp>,
    pub approval_title: String,
    pub diff_preview: String,
    pub display: ToolDisplay,
}

fn validate_write_text(text: &str, max_bytes: usize, label: &str) -> Result<(), ToolError> {
    if text.len() > max_bytes {
        return Err(ToolError::InvalidArgs(format!(
            "{label} ({} bytes) exceeds maximum limit of {max_bytes} bytes",
            text.len()
        )));
    }
    if text.contains('\0') {
        return Err(ToolError::InvalidArgs(format!("{label} contains NUL byte")));
    }
    Ok(())
}

fn clamp_preview(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.lines().take(MAX_PREVIEW_LINES + 1).collect();
    let truncated = lines.len() > MAX_PREVIEW_LINES;
    if truncated {
        lines.truncate(MAX_PREVIEW_LINES);
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str("\n... (preview truncated)");
    }
    out
}

fn hash_std_file(file: &mut std::fs::File, rel_path: &str) -> Result<String, ToolError> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            ToolError::Execution(format!("Failed to read '{rel_path}' for hashing: {e}"))
        })?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    Ok(hasher.finalize_hex())
}

fn prepare_write_file(
    repo: &RepoContext,
    args: WriteFileInput,
) -> Result<PreparedWrite, ToolError> {
    validate_write_text(&args.content, MAX_WRITE_FILE_BYTES, "content")?;
    let abs_path = resolve_public_repo_path(repo, &args.path)?;
    if abs_path.is_dir() {
        return Err(ToolError::Execution(format!(
            "Target '{}' is a directory",
            repo.relative_display(&abs_path)
        )));
    }
    let rel_path = repo.relative_display(&abs_path);
    let (action, expected_state) = if abs_path.exists() {
        let mut existing = repo
            .open_public_file(&abs_path, None)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let digest = hash_std_file(&mut existing, &rel_path)?;
        ("Overwrite", Some(ExpectedFileState::Sha256 { digest }))
    } else {
        ("Create", Some(ExpectedFileState::MustNotExist))
    };
    let line_count = args.content.lines().count();
    let mut preview = format!(
        "{action} {rel_path} ({} bytes, {line_count} lines):\n",
        args.content.len()
    );
    for line in args.content.lines().take(MAX_PREVIEW_LINES - 2) {
        let _ = writeln!(preview, "+ {line}");
    }

    let (stats, diff_lines) = build_write_file_diff(&args.content);
    let display = ToolDisplay {
        tool: "write".to_string(),
        summary: Some(rel_path.clone()),
        stats: Some(stats),
        badge: None,
        body: ToolDisplayBody::Diff {
            header_row: None,
            lines: diff_lines,
            footer: None,
        },
    };

    Ok(PreparedWrite {
        ops: vec![PreparedFileOp::Write {
            rel_path: rel_path.clone(),
            content: args.content,
            summary_note: Some(format!("{line_count} lines")),
            expected_state,
        }],
        approval_title: format!("{action} {rel_path}"),
        diff_preview: clamp_preview(&preview),
        display,
    })
}

fn line_number_at_offset(text: &str, byte_offset: usize) -> usize {
    text.as_bytes()
        .get(..byte_offset)
        .unwrap_or(text.as_bytes())
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn format_no_match_hint(current: &str, needle: &str) -> String {
    let cur_lf = current.replace("\r\n", "\n");
    let needle_lf = needle.replace("\r\n", "\n");
    if cur_lf != *current && cur_lf.contains(&needle_lf) {
        return "; hint: line endings differ (file uses CRLF, old_text uses LF or mixed)".into();
    }
    if cur_lf.contains(&needle_lf) && needle != needle_lf {
        return "; hint: line endings differ (file uses LF, old_text uses CRLF)".into();
    }
    let trim_trailing = |s: &str| s.lines().map(str::trim_end).collect::<Vec<_>>().join("\n");
    if trim_trailing(&cur_lf).contains(&trim_trailing(&needle_lf)) {
        return "; hint: trailing whitespace differs".into();
    }
    if let Some(first_line) = needle_lf.lines().map(str::trim).find(|l| !l.is_empty()) {
        let mut hits = Vec::new();
        for (idx, line) in current.lines().enumerate() {
            if line.trim() == first_line {
                hits.push((idx + 1).to_string());
                if hits.len() >= 5 {
                    break;
                }
            }
        }
        if !hits.is_empty() {
            return format!(
                "; hint: first line of old_text appears at line(s) {}",
                hits.join(", ")
            );
        }
    }
    String::new()
}

fn compute_edit_line_summary(original: &str, updated: &str) -> String {
    let old_lines: Vec<&str> = original.lines().collect();
    let new_lines: Vec<&str> = updated.lines().collect();
    let mut prefix = 0usize;
    while let (Some(old), Some(new)) = (old_lines.get(prefix), new_lines.get(prefix))
        && old == new
    {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix
        && new_end > prefix
        && old_lines.get(old_end - 1) == new_lines.get(new_end - 1)
    {
        old_end -= 1;
        new_end -= 1;
    }
    let removed = old_end - prefix;
    let added = new_end - prefix;
    let total = new_lines.len();
    if added == 0 && removed == 0 {
        return format!("no line change, total {total} lines");
    }
    let start_1 = prefix + 1;
    let end_1 = new_end.max(start_1);
    format!("L{start_1}-L{end_1}, +{added}/-{removed}, total {total} lines")
}

fn projected_replaced_len(
    current_len: usize,
    matches: usize,
    old_len: usize,
    new_len: usize,
) -> Option<usize> {
    let removed = matches.checked_mul(old_len)?;
    let added = matches.checked_mul(new_len)?;
    current_len.checked_sub(removed)?.checked_add(added)
}

fn prepare_edit(repo: &RepoContext, args: EditFileInput) -> Result<PreparedWrite, ToolError> {
    const MAX_BATCH_EDITS: usize = 50;
    let has_single = args.old_text.is_some() || args.new_text.is_some();
    let ops_to_apply: Vec<RepoEditOp> = if !args.edits.is_empty() {
        if has_single {
            return Err(ToolError::InvalidArgs(
                "Cannot combine `edits` with `old_text`/`new_text`".into(),
            ));
        }
        if args.edits.len() > MAX_BATCH_EDITS {
            return Err(ToolError::InvalidArgs(format!(
                "edits ({}) exceeds maximum of {MAX_BATCH_EDITS} operations",
                args.edits.len()
            )));
        }
        args.edits
    } else {
        match (args.old_text, args.new_text) {
            (Some(old_text), Some(new_text)) => vec![RepoEditOp {
                old_text,
                new_text,
                replace_all: args.replace_all,
            }],
            _ => {
                return Err(ToolError::InvalidArgs(
                    "Provide either (`old_text` and `new_text`) or non-empty `edits`".into(),
                ));
            }
        }
    };

    let abs_path = resolve_public_repo_path(repo, &args.path)?;
    if !abs_path.is_file() {
        return Err(ToolError::Execution(format!(
            "File does not exist: {}",
            repo.relative_display(&abs_path)
        )));
    }
    let rel_path = repo.relative_display(&abs_path);
    let original = repo
        .read_public_file_bounded(&abs_path, MAX_WRITE_FILE_BYTES as u64)
        .map_err(|e| ToolError::Execution(e.to_string()))?;
    let is_multi = ops_to_apply.len() > 1;
    let mut updated = original.clone();
    let mut total_replacements = 0usize;

    for (idx, op) in ops_to_apply.iter().enumerate() {
        let label = |msg: String| {
            if is_multi {
                format!("edit #{}: {msg}", idx + 1)
            } else {
                msg
            }
        };
        if op.old_text.is_empty() {
            return Err(ToolError::InvalidArgs(label(
                "old_text cannot be empty".into(),
            )));
        }
        validate_write_text(&op.old_text, MAX_WRITE_FILE_BYTES, "old_text")?;
        validate_write_text(&op.new_text, MAX_WRITE_FILE_BYTES, "new_text")?;

        let matches = if op.replace_all {
            let count = updated.match_indices(&op.old_text).count();
            if count == 0 {
                let hint = format_no_match_hint(&updated, &op.old_text);
                return Err(ToolError::Execution(label(format!(
                    "old_text not found in '{rel_path}'{hint}"
                ))));
            }
            count
        } else {
            let first_offsets: Vec<usize> = updated
                .match_indices(&op.old_text)
                .map(|(off, _)| off)
                .take(11)
                .collect();
            if first_offsets.is_empty() {
                let hint = format_no_match_hint(&updated, &op.old_text);
                return Err(ToolError::Execution(label(format!(
                    "old_text not found in '{rel_path}'{hint}"
                ))));
            }
            if first_offsets.len() > 1 {
                let total_matches = if first_offsets.len() > 10 {
                    updated.match_indices(&op.old_text).count()
                } else {
                    first_offsets.len()
                };
                let line_list: Vec<String> = first_offsets
                    .iter()
                    .take(10)
                    .map(|&off| line_number_at_offset(&updated, off).to_string())
                    .collect();
                let suffix = if total_matches > 10 { ", ..." } else { "" };
                return Err(ToolError::Execution(label(format!(
                    "Found {total_matches} matches of old_text in '{rel_path}' at lines {}{suffix}; provide more context or set replace_all=true",
                    line_list.join(", ")
                ))));
            }
            1
        };

        let projected =
            projected_replaced_len(updated.len(), matches, op.old_text.len(), op.new_text.len());
        match projected {
            Some(len) if len <= MAX_WRITE_FILE_BYTES => {}
            Some(len) => {
                return Err(ToolError::InvalidArgs(label(format!(
                    "updated file ({len} bytes) exceeds maximum limit of {MAX_WRITE_FILE_BYTES} bytes"
                ))));
            }
            None => {
                return Err(ToolError::InvalidArgs(label(format!(
                    "updated file exceeds maximum limit of {MAX_WRITE_FILE_BYTES} bytes"
                ))));
            }
        }

        updated = if op.replace_all {
            updated.replace(&op.old_text, &op.new_text)
        } else {
            updated.replacen(&op.old_text, &op.new_text, 1)
        };
        validate_write_text(&updated, MAX_WRITE_FILE_BYTES, "updated file")?;
        total_replacements += matches;
    }

    let mut preview = format!("Edit {rel_path} ({total_replacements} replacement(s)):\n");
    let per_op_budget = (MAX_PREVIEW_LINES / ops_to_apply.len().max(1)).max(4);
    for op in &ops_to_apply {
        for line in op.old_text.lines().take(per_op_budget / 2) {
            let _ = writeln!(preview, "-{line}");
        }
        for line in op.new_text.lines().take(per_op_budget / 2) {
            let _ = writeln!(preview, "+{line}");
        }
    }

    let (stats, diff_lines) = if let (false, Some(only)) = (is_multi, ops_to_apply.first()) {
        build_lcs_edit_diff(&only.old_text, &only.new_text, only.replace_all)
    } else {
        build_lcs_edit_diff(&original, &updated, false)
    };
    let summary_note = compute_edit_line_summary(&original, &updated);
    let display = ToolDisplay {
        tool: "edit".to_string(),
        summary: Some(rel_path.clone()),
        stats: Some(stats),
        badge: None,
        body: ToolDisplayBody::Diff {
            header_row: None,
            lines: diff_lines,
            footer: None,
        },
    };

    let approval_title = if is_multi {
        format!("Edit {rel_path} ({} edits)", ops_to_apply.len())
    } else {
        format!("Edit {rel_path}")
    };
    Ok(PreparedWrite {
        ops: vec![PreparedFileOp::Write {
            rel_path,
            content: updated,
            summary_note: Some(summary_note),
            expected_state: Some(ExpectedFileState::Sha256 {
                digest: sha256_hex(original.as_bytes()),
            }),
        }],
        approval_title,
        diff_preview: clamp_preview(&preview),
        display,
    })
}

fn prepare_delete_file(repo: &RepoContext, path: &str) -> Result<PreparedWrite, ToolError> {
    let abs_path = resolve_public_repo_path(repo, path)?;
    let rel_path = repo.relative_display(&abs_path);
    let root_dir = repo
        .open_root_dir()
        .map_err(|e| ToolError::Execution(e.to_string()))?;
    let (parent_dir, file_name) = verify_parent_inside_root(&root_dir, repo, &rel_path, false)?;
    let meta = parent_dir
        .symlink_metadata(&file_name)
        .map_err(|e| ToolError::Execution(format!("Target '{rel_path}' does not exist: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ToolError::Execution(format!(
            "Target '{rel_path}' does not exist or is not a regular file"
        )));
    }
    let line_count = (meta.len() as usize <= MAX_WRITE_FILE_BYTES)
        .then(|| {
            repo.read_public_file_bounded(&abs_path, MAX_WRITE_FILE_BYTES as u64)
                .ok()
        })
        .flatten()
        .map(|s| s.lines().count());
    let stats = line_count.map(|n| format!("(-{n})"));
    let detail = match line_count {
        Some(n) => format!("Delete {rel_path} ({} bytes, {n} lines)", meta.len()),
        None => format!("Delete {rel_path} ({} bytes)", meta.len()),
    };
    let display = ToolDisplay {
        tool: "delete".to_string(),
        summary: Some(rel_path.clone()),
        stats,
        badge: None,
        body: ToolDisplayBody::None,
    };
    Ok(PreparedWrite {
        ops: vec![PreparedFileOp::Delete {
            rel_path: rel_path.clone(),
        }],
        approval_title: format!("Delete {rel_path}"),
        diff_preview: detail,
        display,
    })
}

fn prepare_move_file(repo: &RepoContext, args: MoveFileInput) -> Result<PreparedWrite, ToolError> {
    let from_abs = resolve_public_repo_path(repo, &args.from)?;
    let to_abs = resolve_public_repo_path(repo, &args.to)?;
    let from_rel = repo.relative_display(&from_abs);
    let to_rel = repo.relative_display(&to_abs);
    if !from_abs.is_file() {
        return Err(ToolError::Execution(format!(
            "Source '{from_rel}' does not exist or is not a regular file"
        )));
    }
    if from_abs == to_abs {
        return Err(ToolError::InvalidArgs(format!(
            "Source and destination are the same path ('{from_rel}')"
        )));
    }
    if to_abs.is_dir() {
        return Err(ToolError::Execution(format!(
            "Destination '{to_rel}' is a directory"
        )));
    }
    let overwriting = to_abs.exists();
    if overwriting && !args.overwrite {
        return Err(ToolError::Execution(format!(
            "Destination '{to_rel}' already exists (set overwrite=true to replace)"
        )));
    }
    let summary = format!("{from_rel} -> {to_rel}");
    let preview = if overwriting {
        format!("Move {summary} (overwrite existing destination)")
    } else {
        format!("Move {summary}")
    };
    let display = ToolDisplay {
        tool: "move".to_string(),
        summary: Some(summary.clone()),
        stats: None,
        badge: None,
        body: ToolDisplayBody::None,
    };
    Ok(PreparedWrite {
        ops: vec![PreparedFileOp::Move { from_rel, to_rel }],
        approval_title: format!("Move {summary}"),
        diff_preview: preview,
        display,
    })
}

fn verify_parent_inside_root(
    root_dir: &cap_std::fs::Dir,
    repo: &RepoContext,
    rel_path: &str,
    create_missing: bool,
) -> Result<(cap_std::fs::Dir, OsString), ToolError> {
    let rel_candidate = Path::new(rel_path);
    if rel_path.trim().is_empty() || rel_candidate.is_absolute() {
        return Err(ToolError::Execution(format!(
            "Refusing non-relative edit path '{rel_path}'"
        )));
    }
    let abs_path = repo.root.join(rel_candidate);
    let rel = repo
        .relative_public_path(&abs_path)
        .map_err(|e| ToolError::Execution(format!("{e} ('{rel_path}')")))?;
    let rel_parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel
        .file_name()
        .ok_or_else(|| ToolError::Execution(format!("Target '{rel_path}' has no file name")))?
        .to_os_string();
    if crate::repo::is_forbidden_component(&file_name) {
        return Err(ToolError::Execution(format!(
            "Refusing to modify forbidden path '{rel_path}'"
        )));
    }
    let parent_dir = RepoContext::open_dir_no_symlink(root_dir, rel_parent, create_missing)
        .map_err(|e| ToolError::Execution(format!("{e} ('{rel_path}')")))?;
    Ok((parent_dir, file_name))
}

fn ensure_parent_inside_root(
    root_dir: &cap_std::fs::Dir,
    repo: &RepoContext,
    rel_path: &str,
) -> Result<(cap_std::fs::Dir, OsString), ToolError> {
    verify_parent_inside_root(root_dir, repo, rel_path, true)
}

fn verify_existing_parent_inside_root(
    root_dir: &cap_std::fs::Dir,
    repo: &RepoContext,
    rel_path: &str,
) -> Result<(cap_std::fs::Dir, OsString), ToolError> {
    verify_parent_inside_root(root_dir, repo, rel_path, false)
}

fn hash_cap_file(
    parent_dir: &cap_std::fs::Dir,
    file_name: &OsStr,
    rel_path: &str,
    expected_meta: &cap_std::fs::Metadata,
) -> Result<String, ToolError> {
    let file = parent_dir
        .open(file_name)
        .map_err(|e| ToolError::Execution(format!("Failed to open '{rel_path}': {e}")))?;
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt as _;
        let opened_meta = file.metadata().map_err(|e| {
            ToolError::Execution(format!("Failed to verify opened '{rel_path}': {e}"))
        })?;
        if expected_meta.dev() != opened_meta.dev() || expected_meta.ino() != opened_meta.ino() {
            return Err(ToolError::Execution(format!(
                "File '{rel_path}' changed concurrently while verifying; re-read and retry"
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = expected_meta;
    let mut std_file = file.into_std();
    hash_std_file(&mut std_file, rel_path)
}

fn write_file_atomically_no_symlink(
    parent_dir: &cap_std::fs::Dir,
    file_name: &OsStr,
    rel_path: &str,
    bytes: &[u8],
    expected_state: Option<&ExpectedFileState>,
) -> Result<(), ToolError> {
    if crate::repo::is_forbidden_component(file_name) {
        return Err(ToolError::Execution(format!(
            "Refusing to write forbidden path '{rel_path}'"
        )));
    }
    let existing_meta = match parent_dir.symlink_metadata(file_name) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ToolError::Execution(format!(
                "Target '{rel_path}' is a symbolic link"
            )));
        }
        Ok(meta) if meta.is_dir() => {
            return Err(ToolError::Execution(format!(
                "Target '{rel_path}' is a directory"
            )));
        }
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(ToolError::Execution(format!(
                "Failed to inspect '{rel_path}': {e}"
            )));
        }
    };

    match (expected_state, &existing_meta) {
        (Some(ExpectedFileState::MustNotExist), Some(_)) => {
            return Err(ToolError::Execution(format!(
                "File '{rel_path}' was created concurrently while awaiting approval; re-read and retry"
            )));
        }
        (Some(ExpectedFileState::Sha256 { .. }), None) => {
            return Err(ToolError::Execution(format!(
                "File '{rel_path}' was removed while awaiting approval; re-read and retry"
            )));
        }
        (Some(ExpectedFileState::Sha256 { digest }), Some(meta)) => {
            let actual = hash_cap_file(parent_dir, file_name, rel_path, meta)?;
            if actual != *digest {
                return Err(ToolError::Execution(format!(
                    "File '{rel_path}' changed on disk while awaiting approval; re-read and retry"
                )));
            }
        }
        (Some(ExpectedFileState::MustNotExist), None) | (None, _) => {}
    }

    let tmp_name = format!(".devacp-tmp-{}", Uuid::new_v4());
    let write_res = (|| -> Result<(), ToolError> {
        let mut opts = cap_std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        let mut tmp_file = parent_dir.open_with(&tmp_name, &opts).map_err(|e| {
            ToolError::Execution(format!("Failed to create temp file for '{rel_path}': {e}"))
        })?;
        tmp_file.write_all(bytes).map_err(|e| {
            ToolError::Execution(format!("Failed to write temp file for '{rel_path}': {e}"))
        })?;
        drop(tmp_file);
        if let Some(ref meta) = existing_meta {
            let _ = parent_dir.set_permissions(&tmp_name, meta.permissions());
        }
        match parent_dir.symlink_metadata(file_name) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ToolError::Execution(format!(
                    "Target '{rel_path}' is a symbolic link"
                )));
            }
            Ok(meta) if meta.is_dir() => {
                return Err(ToolError::Execution(format!(
                    "Target '{rel_path}' is a directory"
                )));
            }
            Ok(meta) => {
                if matches!(expected_state, Some(ExpectedFileState::MustNotExist)) {
                    return Err(ToolError::Execution(format!(
                        "File '{rel_path}' was created concurrently while awaiting approval; re-read and retry"
                    )));
                }
                #[cfg(unix)]
                if matches!(expected_state, Some(ExpectedFileState::Sha256 { .. }))
                    && let Some(ref prev) = existing_meta
                {
                    use cap_std::fs::MetadataExt as _;
                    if prev.dev() != meta.dev() || prev.ino() != meta.ino() {
                        return Err(ToolError::Execution(format!(
                            "File '{rel_path}' changed on disk while awaiting approval; re-read and retry"
                        )));
                    }
                }
                let _ = meta;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if matches!(expected_state, Some(ExpectedFileState::Sha256 { .. })) {
                    return Err(ToolError::Execution(format!(
                        "File '{rel_path}' was removed while awaiting approval; re-read and retry"
                    )));
                }
            }
            Err(e) => {
                return Err(ToolError::Execution(format!(
                    "Failed to inspect '{rel_path}': {e}"
                )));
            }
        }
        parent_dir
            .rename(&tmp_name, parent_dir, file_name)
            .map_err(|e| ToolError::Execution(format!("Failed to write '{rel_path}': {e}")))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = parent_dir.remove_file(&tmp_name);
    }
    write_res
}

fn ensure_non_symlink_regular_file(
    parent_dir: &cap_std::fs::Dir,
    file_name: &OsStr,
    label: &str,
    rel_path: &str,
) -> Result<(), ToolError> {
    let meta = parent_dir.symlink_metadata(file_name).map_err(|e| {
        ToolError::Execution(format!("Failed to inspect {label} '{rel_path}': {e}"))
    })?;
    if meta.file_type().is_symlink() {
        return Err(ToolError::Execution(format!(
            "{label} '{rel_path}' is a symbolic link"
        )));
    }
    if !meta.is_file() {
        return Err(ToolError::Execution(format!(
            "{label} '{rel_path}' is not a regular file"
        )));
    }
    Ok(())
}

pub(crate) async fn create_edit_checkpoint(
    repo: &RepoContext,
    approval_title: &str,
    checkpoints: Option<&Arc<Mutex<CheckpointManager>>>,
) -> Result<Option<u64>, ToolError> {
    if repo.is_git
        && let Some(mgr) = checkpoints
    {
        let mut guard = Arc::clone(mgr).lock_owned().await;
        let label = approval_title.to_string();
        let cp = tokio::task::spawn_blocking(move || guard.ensure_turn_checkpoint(&label))
            .await
            .map_err(|e| ToolError::Execution(format!("Checkpoint task failed: {e}")))?
            .map_err(|e| ToolError::Execution(format!("Failed to create git checkpoint: {e}")))?;
        Ok(Some(cp.id))
    } else {
        Ok(None)
    }
}

pub(crate) fn attach_checkpoint_footer(display: &mut ToolDisplay, checkpoint_id: Option<u64>) {
    if let Some(id) = checkpoint_id
        && let ToolDisplayBody::Diff { ref mut footer, .. } = display.body
    {
        *footer = Some(format!("checkpoint #{id}"));
    }
}

pub(crate) fn apply_prepared_ops_blocking(
    repo: &RepoContext,
    ops: Vec<PreparedFileOp>,
    checkpoint_id: Option<u64>,
) -> Result<String, ToolError> {
    let root_dir = repo
        .open_root_dir()
        .map_err(|e| ToolError::Execution(e.to_string()))?;
    let mut written = Vec::new();
    let mut deleted = Vec::new();
    let mut moved = Vec::new();
    for op in ops {
        match op {
            PreparedFileOp::Write {
                rel_path,
                content,
                summary_note,
                expected_state,
            } => {
                let (parent_dir, file_name) =
                    ensure_parent_inside_root(&root_dir, repo, &rel_path)?;
                write_file_atomically_no_symlink(
                    &parent_dir,
                    &file_name,
                    &rel_path,
                    content.as_bytes(),
                    expected_state.as_ref(),
                )?;
                match summary_note {
                    Some(note) => written.push(format!("{rel_path} ({note})")),
                    None => written.push(rel_path),
                }
            }
            PreparedFileOp::Delete { rel_path } => {
                let (parent_dir, file_name) =
                    verify_existing_parent_inside_root(&root_dir, repo, &rel_path)?;
                ensure_non_symlink_regular_file(&parent_dir, &file_name, "Target", &rel_path)?;
                parent_dir.remove_file(&file_name).map_err(|e| {
                    ToolError::Execution(format!("Failed to delete '{rel_path}': {e}"))
                })?;
                deleted.push(rel_path);
            }
            PreparedFileOp::Move { from_rel, to_rel } => {
                let (from_dir, from_name) =
                    verify_existing_parent_inside_root(&root_dir, repo, &from_rel)?;
                ensure_non_symlink_regular_file(&from_dir, &from_name, "Source", &from_rel)?;

                let (to_dir, to_name) = ensure_parent_inside_root(&root_dir, repo, &to_rel)?;
                match to_dir.symlink_metadata(&to_name) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(ToolError::Execution(format!(
                            "Destination '{to_rel}' is a symbolic link"
                        )));
                    }
                    Ok(meta) if meta.is_dir() => {
                        return Err(ToolError::Execution(format!(
                            "Destination '{to_rel}' is a directory"
                        )));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(ToolError::Execution(format!(
                            "Failed to inspect destination '{to_rel}': {e}"
                        )));
                    }
                }
                from_dir
                    .rename(&from_name, &to_dir, &to_name)
                    .map_err(|e| {
                        ToolError::Execution(format!(
                            "Failed to move '{from_rel}' to '{to_rel}': {e}"
                        ))
                    })?;
                moved.push(format!("{from_rel} -> {to_rel}"));
            }
        }
    }

    let mut parts = vec!["ok".to_string()];
    if !written.is_empty() {
        parts.push(format!("wrote={}", written.join(", ")));
    }
    if !deleted.is_empty() {
        parts.push(format!("deleted={}", deleted.join(", ")));
    }
    if !moved.is_empty() {
        parts.push(format!("moved={}", moved.join(", ")));
    }
    if let Some(id) = checkpoint_id {
        parts.push(format!("checkpoint=#{id}"));
    }
    Ok(parts.join(" | "))
}

#[cfg(test)]
pub(crate) async fn apply_prepared_write(
    repo: &RepoContext,
    prepared: PreparedWrite,
    checkpoints: Option<&Arc<Mutex<CheckpointManager>>>,
) -> Result<(String, ToolDisplay), ToolError> {
    let PreparedWrite {
        ops,
        approval_title,
        diff_preview: _,
        mut display,
    } = prepared;
    let checkpoint_id = create_edit_checkpoint(repo, &approval_title, checkpoints).await?;

    let repo_owned = repo.clone();
    let text = tokio::task::spawn_blocking(move || {
        apply_prepared_ops_blocking(&repo_owned, ops, checkpoint_id)
    })
    .await
    .map_err(|e| ToolError::Execution(format!("Write task panicked: {e}")))??;

    attach_checkpoint_footer(&mut display, checkpoint_id);
    Ok((text, display))
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_edit.rs"]
mod tests;
