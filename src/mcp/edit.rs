// SPDX-License-Identifier: GPL-2.0-or-later

//! Controlled primary-repository write, targeted edit, and unified patch tools.

use crate::checkpoint::CheckpointManager;
use crate::mcp::tools::{ToolError, resolve_public_repo_path};
use crate::repo::RepoContext;
use crate::tool_display::{
    ToolDisplay, ToolDisplayBody, build_lcs_edit_diff, build_unified_diff, build_write_file_diff,
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_WRITE_FILE_BYTES: usize = 1024 * 1024;
const MAX_PATCH_BYTES: usize = 512 * 1024;
const MAX_PREVIEW_LINES: usize = 80;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoWriteFileArgs {
    /// Target file path relative to the primary repository root.
    pub path: String,
    /// Full UTF-8 file contents to write (max 1 MiB, no NUL bytes).
    pub content: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoEditArgs {
    /// Target file path relative to the primary repository root.
    pub path: String,
    /// Exact existing text snippet to replace.
    pub old_text: String,
    /// Replacement text snippet.
    pub new_text: String,
    /// Replace all occurrences instead of requiring a unique match (default: false).
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoApplyPatchArgs {
    /// Standard unified diff targeting primary repository files (max 512 KiB).
    pub patch: String,
}

#[derive(Debug, Clone)]
pub enum PreparedFileOp {
    Write {
        abs_path: PathBuf,
        rel_path: String,
        content: String,
    },
    Delete {
        abs_path: PathBuf,
        rel_path: String,
    },
}

#[derive(Debug, Clone)]
pub struct PreparedWrite {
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
        return Err(ToolError::InvalidArgs(format!(
            "{label} contains NUL byte"
        )));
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

pub(crate) fn prepare_write_file(
    repo: &RepoContext,
    args: RepoWriteFileArgs,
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
    let action = if abs_path.exists() { "Overwrite" } else { "Create" };
    let line_count = args.content.lines().count();
    let mut preview = format!(
        "{action} {rel_path} ({} bytes, {line_count} lines):\n",
        args.content.len()
    );
    for line in args.content.lines().take(MAX_PREVIEW_LINES - 2) {
        writeln!(preview, "+ {line}").unwrap();
    }

    let (stats, diff_lines) = build_write_file_diff(&args.content);
    let display = ToolDisplay {
        tool: "repo_write_file".to_string(),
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
            abs_path,
            rel_path: rel_path.clone(),
            content: args.content,
        }],
        approval_title: format!("{action} {rel_path}"),
        diff_preview: clamp_preview(&preview),
        display,
    })
}

pub(crate) fn prepare_edit(
    repo: &RepoContext,
    args: RepoEditArgs,
) -> Result<PreparedWrite, ToolError> {
    if args.old_text.is_empty() {
        return Err(ToolError::InvalidArgs("old_text cannot be empty".into()));
    }
    validate_write_text(&args.old_text, MAX_WRITE_FILE_BYTES, "old_text")?;
    validate_write_text(&args.new_text, MAX_WRITE_FILE_BYTES, "new_text")?;

    let abs_path = resolve_public_repo_path(repo, &args.path)?;
    if !abs_path.is_file() {
        return Err(ToolError::Execution(format!(
            "File does not exist: {}",
            repo.relative_display(&abs_path)
        )));
    }
    let rel_path = repo.relative_display(&abs_path);
    let meta = std::fs::metadata(&abs_path)
        .map_err(|e| ToolError::Execution(format!("Failed to stat '{rel_path}': {e}")))?;
    if meta.len() as usize > MAX_WRITE_FILE_BYTES {
        return Err(ToolError::Execution(format!(
            "File '{rel_path}' ({} bytes) exceeds edit limit of {MAX_WRITE_FILE_BYTES} bytes",
            meta.len()
        )));
    }

    let original = std::fs::read_to_string(&abs_path)
        .map_err(|e| ToolError::Execution(format!("Failed to read '{rel_path}': {e}")))?;
    let matches = original.match_indices(&args.old_text).count();
    if matches == 0 {
        return Err(ToolError::Execution(format!(
            "old_text not found in '{rel_path}'"
        )));
    }
    if matches > 1 && !args.replace_all {
        return Err(ToolError::Execution(format!(
            "Found {matches} matches of old_text in '{rel_path}'; provide more context or set replace_all=true"
        )));
    }

    let updated = if args.replace_all {
        original.replace(&args.old_text, &args.new_text)
    } else {
        original.replacen(&args.old_text, &args.new_text, 1)
    };
    validate_write_text(&updated, MAX_WRITE_FILE_BYTES, "updated file")?;

    let mut preview = format!("Edit {rel_path} ({matches} replacement(s)):\n");
    for line in args.old_text.lines().take(MAX_PREVIEW_LINES / 2) {
        writeln!(preview, "-{line}").unwrap();
    }
    for line in args.new_text.lines().take(MAX_PREVIEW_LINES / 2) {
        writeln!(preview, "+{line}").unwrap();
    }

    let (stats, diff_lines) = build_lcs_edit_diff(&args.old_text, &args.new_text, args.replace_all);
    let display = ToolDisplay {
        tool: "repo_edit".to_string(),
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
            abs_path,
            rel_path: rel_path.clone(),
            content: updated,
        }],
        approval_title: format!("Edit {rel_path}"),
        diff_preview: clamp_preview(&preview),
        display,
    })
}

pub(crate) fn prepare_apply_patch(
    repo: &RepoContext,
    args: RepoApplyPatchArgs,
) -> Result<PreparedWrite, ToolError> {
    validate_write_text(&args.patch, MAX_PATCH_BYTES, "patch")?;
    let file_patches = parse_unified_diff(&args.patch)?;
    if file_patches.is_empty() {
        return Err(ToolError::InvalidArgs(
            "Patch contains no file hunks".to_string(),
        ));
    }

    let mut ops = Vec::with_capacity(file_patches.len());
    let mut seen_paths = HashSet::new();
    let mut touched = Vec::with_capacity(file_patches.len());

    for fp in file_patches {
        let target_raw = match (&fp.old_path, &fp.new_path) {
            (Some(old_p), Some(new_p)) => {
                if old_p != new_p {
                    return Err(ToolError::InvalidArgs(format!(
                        "Renames in patch are not supported ('{old_p}' -> '{new_p}')"
                    )));
                }
                new_p.as_str()
            }
            (None, Some(new_p)) => new_p.as_str(),
            (Some(old_p), None) => old_p.as_str(),
            (None, None) => {
                return Err(ToolError::InvalidArgs(
                    "Patch header missing valid target file path".to_string(),
                ));
            }
        };

        let abs_path = resolve_public_repo_path(repo, target_raw)?;
        let rel_path = repo.relative_display(&abs_path);
        if !seen_paths.insert(rel_path.clone()) {
            return Err(ToolError::InvalidArgs(format!(
                "Duplicate patch target '{rel_path}'"
            )));
        }

        let is_create = fp.old_path.is_none();
        let is_delete = fp.new_path.is_none();

        let original = if is_create {
            if abs_path.exists() {
                return Err(ToolError::Execution(format!(
                    "Cannot create '{rel_path}': file already exists"
                )));
            }
            String::new()
        } else {
            if !abs_path.is_file() {
                return Err(ToolError::Execution(format!(
                    "Cannot patch '{rel_path}': file does not exist"
                )));
            }
            let meta = std::fs::metadata(&abs_path).map_err(|e| {
                ToolError::Execution(format!("Failed to stat '{rel_path}': {e}"))
            })?;
            if meta.len() as usize > MAX_WRITE_FILE_BYTES {
                return Err(ToolError::Execution(format!(
                    "File '{rel_path}' exceeds patch size limit ({MAX_WRITE_FILE_BYTES} bytes)"
                )));
            }
            std::fs::read_to_string(&abs_path).map_err(|e| {
                ToolError::Execution(format!("Failed to read '{rel_path}': {e}"))
            })?
        };

        let patched = apply_hunks_in_memory(&rel_path, &original, &fp.hunks)?;
        if is_delete {
            if !patched.is_empty() {
                return Err(ToolError::InvalidArgs(format!(
                    "Delete patch for '{rel_path}' did not remove all content"
                )));
            }
            touched.push(format!("{rel_path} (delete)"));
            ops.push(PreparedFileOp::Delete { abs_path, rel_path });
        } else {
            validate_write_text(&patched, MAX_WRITE_FILE_BYTES, "patched file")?;
            touched.push(rel_path.clone());
            ops.push(PreparedFileOp::Write {
                abs_path,
                rel_path,
                content: patched,
            });
        }
    }

    let approval_title = format!("Apply patch to {}", touched.join(", "));
    let target_label = if touched.is_empty() {
        "patch".to_string()
    } else {
        touched.join(", ")
    };
    let (_fc, added, removed, diff_lines) = build_unified_diff(&args.patch);
    let display = ToolDisplay {
        tool: "repo_apply_patch".to_string(),
        summary: Some(target_label),
        stats: Some(format!("(+{added}/-{removed})")),
        badge: None,
        body: ToolDisplayBody::Diff {
            header_row: None,
            lines: diff_lines,
            footer: None,
        },
    };

    Ok(PreparedWrite {
        ops,
        approval_title,
        diff_preview: clamp_preview(&args.patch),
        display,
    })
}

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
    let checkpoint_id = if repo.is_git
        && let Some(mgr) = checkpoints
    {
        let mut guard = mgr.lock().await;
        let cp = guard
            .ensure_turn_checkpoint(&approval_title)
            .map_err(|e| ToolError::Execution(format!("Failed to create git checkpoint: {e}")))?;
        Some(cp.id)
    } else {
        None
    };

    let root = repo.root.clone();
    let text = tokio::task::spawn_blocking(move || {
        let mut written = Vec::new();
        let mut deleted = Vec::new();
        for op in ops {
            match op {
                PreparedFileOp::Write {
                    abs_path,
                    rel_path,
                    content,
                } => {
                    if let Some(parent) = abs_path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            ToolError::Execution(format!(
                                "Failed to create parent directory for '{rel_path}': {e}"
                            ))
                        })?;
                        let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
                            ToolError::Execution(format!(
                                "Failed to verify parent directory for '{rel_path}': {e}"
                            ))
                        })?;
                        if !canon_parent.starts_with(&root) {
                            return Err(ToolError::Execution(format!(
                                "Parent directory for '{rel_path}' escapes repository root"
                            )));
                        }
                    }
                    std::fs::write(&abs_path, content.as_bytes()).map_err(|e| {
                        ToolError::Execution(format!("Failed to write '{rel_path}': {e}"))
                    })?;
                    written.push(rel_path);
                }
                PreparedFileOp::Delete { abs_path, rel_path } => {
                    std::fs::remove_file(&abs_path).map_err(|e| {
                        ToolError::Execution(format!("Failed to delete '{rel_path}': {e}"))
                    })?;
                    deleted.push(rel_path);
                }
            }
        }

        let mut parts = Vec::new();
        if !written.is_empty() {
            parts.push(format!("Wrote: {}", written.join(", ")));
        }
        if !deleted.is_empty() {
            parts.push(format!("Deleted: {}", deleted.join(", ")));
        }
        if let Some(id) = checkpoint_id {
            parts.push(format!("checkpoint #{id}"));
        }
        Ok(parts.join(" | "))
    })
    .await
    .map_err(|e| ToolError::Execution(format!("Write task panicked: {e}")))??;

    if let Some(id) = checkpoint_id
        && let ToolDisplayBody::Diff { ref mut footer, .. } = display.body
    {
        *footer = Some(format!("checkpoint #{id}"));
    }
    Ok((text, display))
}

struct FilePatch {
    old_path: Option<String>,
    new_path: Option<String>,
    hunks: Vec<PatchHunk>,
}

struct PatchHunk {
    old_start: usize,
    old_count: usize,
    new_count: usize,
    lines: Vec<HunkLine>,
}

enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

fn strip_diff_prefix(raw: &str) -> Option<String> {
    let path = raw.split('\t').next().unwrap_or(raw).trim();
    if path == "/dev/null" {
        return None;
    }
    let stripped = path
        .strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path);
    Some(stripped.to_string())
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize), ToolError> {
    let rest = line
        .strip_prefix("@@ ")
        .and_then(|s| s.split(" @@").next())
        .ok_or_else(|| ToolError::InvalidArgs(format!("Malformed hunk header: {line}")))?;
    let mut parts = rest.split_whitespace();
    let old_part = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| ToolError::InvalidArgs(format!("Malformed hunk old range: {line}")))?;
    let new_part = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .ok_or_else(|| ToolError::InvalidArgs(format!("Malformed hunk new range: {line}")))?;

    let (old_start, old_count) = parse_range(old_part, line)?;
    let (_, new_count) = parse_range(new_part, line)?;
    Ok((old_start, old_count, new_count))
}

fn parse_range(spec: &str, full_line: &str) -> Result<(usize, usize), ToolError> {
    if let Some((a, b)) = spec.split_once(',') {
        let start = a
            .parse::<usize>()
            .map_err(|_| ToolError::InvalidArgs(format!("Invalid hunk number: {full_line}")))?;
        let count = b
            .parse::<usize>()
            .map_err(|_| ToolError::InvalidArgs(format!("Invalid hunk count: {full_line}")))?;
        Ok((start, count))
    } else {
        let start = spec
            .parse::<usize>()
            .map_err(|_| ToolError::InvalidArgs(format!("Invalid hunk number: {full_line}")))?;
        Ok((start, 1))
    }
}

fn parse_unified_diff(patch: &str) -> Result<Vec<FilePatch>, ToolError> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut idx = 0usize;
    let mut files = Vec::new();

    while idx < lines.len() {
        let line = lines[idx];
        if let Some(old_raw) = line.strip_prefix("--- ") {
            let old_path = strip_diff_prefix(old_raw);
            idx += 1;
            let Some(new_raw) = lines.get(idx).and_then(|l| l.strip_prefix("+++ ")) else {
                return Err(ToolError::InvalidArgs(
                    "Expected '+++' header after '---'".to_string(),
                ));
            };
            let new_path = strip_diff_prefix(new_raw);
            idx += 1;

            let mut hunks = Vec::new();
            while idx < lines.len() && lines[idx].starts_with("@@ ") {
                let (old_start, old_count, new_count) = parse_hunk_header(lines[idx])?;
                idx += 1;

                let mut hunk_lines = Vec::new();
                let mut seen_old = 0usize;
                let mut seen_new = 0usize;

                while idx < lines.len() && (seen_old < old_count || seen_new < new_count) {
                    let hl = lines[idx];
                    if hl.starts_with("\\ No newline at end of file") {
                        idx += 1;
                        continue;
                    }
                    if let Some(rest) = hl.strip_prefix(' ') {
                        hunk_lines.push(HunkLine::Context(rest.to_string()));
                        seen_old += 1;
                        seen_new += 1;
                    } else if let Some(rest) = hl.strip_prefix('-') {
                        hunk_lines.push(HunkLine::Remove(rest.to_string()));
                        seen_old += 1;
                    } else if let Some(rest) = hl.strip_prefix('+') {
                        hunk_lines.push(HunkLine::Add(rest.to_string()));
                        seen_new += 1;
                    } else {
                        return Err(ToolError::InvalidArgs(format!(
                            "Unexpected line in hunk: {hl}"
                        )));
                    }
                    idx += 1;
                }
                if idx < lines.len() && lines[idx].starts_with("\\ No newline at end of file") {
                    idx += 1;
                }
                if seen_old != old_count || seen_new != new_count {
                    return Err(ToolError::InvalidArgs(
                        "Hunk line count does not match header".to_string(),
                    ));
                }
                hunks.push(PatchHunk {
                    old_start,
                    old_count,
                    new_count,
                    lines: hunk_lines,
                });
            }

            if hunks.is_empty() {
                return Err(ToolError::InvalidArgs(
                    "File patch header contains no hunks".to_string(),
                ));
            }
            files.push(FilePatch {
                old_path,
                new_path,
                hunks,
            });
        } else {
            idx += 1;
        }
    }

    Ok(files)
}

fn apply_hunks_in_memory(
    rel_path: &str,
    original: &str,
    hunks: &[PatchHunk],
) -> Result<String, ToolError> {
    let had_trailing_nl = original.ends_with('\n');
    let orig_lines: Vec<&str> = original.lines().collect();
    let mut cursor = 0usize;
    let mut out_lines: Vec<String> = Vec::new();
    let mut last_hunk_added = false;

    for hunk in hunks {
        let target_idx = hunk.old_start.saturating_sub(1);
        if target_idx < cursor || target_idx > orig_lines.len() {
            return Err(ToolError::Execution(format!(
                "Hunk at line {} out of bounds for '{rel_path}'",
                hunk.old_start
            )));
        }
        while cursor < target_idx {
            out_lines.push(orig_lines[cursor].to_string());
            cursor += 1;
        }
        for hl in &hunk.lines {
            match hl {
                HunkLine::Context(expected) => {
                    let actual = orig_lines.get(cursor).ok_or_else(|| {
                        ToolError::Execution(format!(
                            "Patch context past EOF in '{rel_path}' near line {}",
                            cursor + 1
                        ))
                    })?;
                    if actual != expected {
                        return Err(ToolError::Execution(format!(
                            "Patch context mismatch in '{rel_path}' at line {}: expected '{expected}', found '{actual}'",
                            cursor + 1
                        )));
                    }
                    out_lines.push((*actual).to_string());
                    cursor += 1;
                    last_hunk_added = false;
                }
                HunkLine::Remove(expected) => {
                    let actual = orig_lines.get(cursor).ok_or_else(|| {
                        ToolError::Execution(format!(
                            "Patch removal past EOF in '{rel_path}' near line {}",
                            cursor + 1
                        ))
                    })?;
                    if actual != expected {
                        return Err(ToolError::Execution(format!(
                            "Patch removal mismatch in '{rel_path}' at line {}: expected '{expected}', found '{actual}'",
                            cursor + 1
                        )));
                    }
                    cursor += 1;
                    last_hunk_added = false;
                }
                HunkLine::Add(added) => {
                    out_lines.push(added.clone());
                    last_hunk_added = true;
                }
            }
        }
        let _ = (hunk.old_count, hunk.new_count);
    }

    while cursor < orig_lines.len() {
        out_lines.push(orig_lines[cursor].to_string());
        cursor += 1;
        last_hunk_added = false;
    }

    if out_lines.is_empty() {
        return Ok(String::new());
    }
    let mut joined = out_lines.join("\n");
    if had_trailing_nl || (original.is_empty() && last_hunk_added) {
        joined.push('\n');
    }
    Ok(joined)
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_edit.rs"]
mod tests;
