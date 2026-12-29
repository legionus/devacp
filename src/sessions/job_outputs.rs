// SPDX-License-Identifier: GPL-2.0-or-later

//! Persistent UUID-keyed sandbox job output storage and bounded slicing.

use super::SessionStore;
use super::schema::{SandboxJobOutputRecord, validate_output_id, validate_session_id};
use crate::sandbox::inspect::{ensure_private_dir, set_file_mode_0600};
use crate::sanitize::sanitize_terminal_text;
use crate::util::truncate_utf8_bytes;
use anyhow::{Context, Result, anyhow};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum captured bytes per stream (`stdout` / `stderr`) stored on disk.
pub(crate) const MAX_JOB_OUTPUT_CAPTURE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum bytes returned by a single `sandbox_job_output` read slice.
pub(crate) const MAX_JOB_OUTPUT_SLICE_BYTES: usize = 32 * 1024;
pub(crate) const DEFAULT_JOB_OUTPUT_MAX_LINES: usize = 200;
pub(crate) const MAX_JOB_OUTPUT_MAX_LINES: usize = 500;
/// Maximum symmetric context lines (`grep -C N`) around each match.
pub(crate) const MAX_JOB_OUTPUT_CONTEXT_LINES: usize = 20;
const MAX_JOB_OUTPUT_REGEX_BYTES: usize = 1024 * 1024;

/// Compile a bounded, case-insensitive regular expression for job output search.
pub(crate) fn compile_job_output_regex(pattern: &str) -> Result<regex::Regex> {
    regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(MAX_JOB_OUTPUT_REGEX_BYTES)
        .dfa_size_limit(MAX_JOB_OUTPUT_REGEX_BYTES)
        .build()
        .map_err(|e| anyhow!("Invalid regex '{pattern}': {e}"))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum JobOutputStream {
    #[default]
    Stdout,
    Stderr,
}

impl JobOutputStream {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct JobOutputReadParams<'a> {
    pub stream: JobOutputStream,
    pub start_line: Option<usize>,
    pub max_lines: Option<usize>,
    pub tail_lines: Option<usize>,
    pub query: Option<&'a str>,
    pub is_regex: bool,
    pub context_lines: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JobOutputSlice {
    pub stream: JobOutputStream,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub shown_start_line: usize,
    pub shown_end_line: usize,
    pub matched_lines: Option<usize>,
    pub truncated: bool,
    pub content: String,
}

pub(crate) fn job_output_dir(root: &Path, output_id: &str) -> Result<PathBuf> {
    let valid = validate_output_id(output_id)?;
    Ok(root.join(valid))
}

pub(crate) fn write_job_output_files(
    root: &Path,
    output_id: &str,
    stdout: &str,
    stderr: &str,
) -> Result<PathBuf> {
    ensure_private_dir(root)?;
    let dir = job_output_dir(root, output_id)?;
    ensure_private_dir(&dir)?;
    for (name, data) in [("stdout", stdout), ("stderr", stderr)] {
        let path = dir.join(name);
        std::fs::write(&path, data.as_bytes())
            .with_context(|| format!("Failed to write job output file '{}'", path.display()))?;
        let _ = set_file_mode_0600(&path);
    }
    Ok(dir)
}

pub(crate) fn remove_job_output_files(root: &Path, output_id: &str) {
    if let Ok(dir) = job_output_dir(root, output_id) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn push_prefixed_line(out: &mut String, prefix: &str, line: &str, max_bytes: usize) -> bool {
    let extra = usize::from(!out.is_empty()) + prefix.len() + line.len();
    if out.len() + extra > max_bytes {
        return false;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(prefix);
    out.push_str(line);
    true
}

const LONG_LINE_TRUNC_MARKER: &str = "...[line truncated]";

fn push_prefixed_line_or_truncate_first(
    out: &mut String,
    prefix: &str,
    line: &str,
    max_bytes: usize,
) -> (bool, bool) {
    if push_prefixed_line(out, prefix, line, max_bytes) {
        return (true, false);
    }
    if !out.is_empty() {
        return (false, false);
    }
    let avail = max_bytes
        .saturating_sub(prefix.len())
        .saturating_sub(LONG_LINE_TRUNC_MARKER.len());
    let head = truncate_utf8_bytes(line, avail);
    out.push_str(prefix);
    out.push_str(head);
    out.push_str(LONG_LINE_TRUNC_MARKER);
    (true, true)
}

fn push_numbered_line_or_truncate_first(
    out: &mut String,
    line_no: usize,
    line: &str,
    max_bytes: usize,
) -> (bool, bool) {
    let prefix = format!("{line_no}|");
    push_prefixed_line_or_truncate_first(out, &prefix, line, max_bytes)
}

pub(crate) fn read_job_output_slice(
    root: &Path,
    output_id: &str,
    params: &JobOutputReadParams<'_>,
) -> Result<JobOutputSlice> {
    let valid_id = validate_output_id(output_id)?;
    let path = root.join(&valid_id).join(params.stream.as_str());
    let file = std::fs::File::open(&path).map_err(|_| {
        anyhow!("Stored job output '{valid_id}' is not present on disk (it may have been pruned)")
    })?;

    let mut raw = Vec::new();
    file.take((MAX_JOB_OUTPUT_CAPTURE_BYTES + 1024) as u64)
        .read_to_end(&mut raw)
        .with_context(|| format!("Failed to read job output file '{}'", path.display()))?;
    let total_bytes = raw.len();
    let lossy = String::from_utf8_lossy(&raw);
    let clean = sanitize_terminal_text(&lossy);
    let lines: Vec<&str> = clean.lines().collect();
    let total_lines = lines.len();

    if total_lines == 0 {
        return Ok(JobOutputSlice {
            stream: params.stream,
            total_lines: 0,
            total_bytes,
            shown_start_line: 0,
            shown_end_line: 0,
            matched_lines: params
                .query
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .map(|_| 0),
            truncated: false,
            content: String::new(),
        });
    }

    if let Some(query) = params.query.map(str::trim).filter(|q| !q.is_empty()) {
        let compiled = if params.is_regex {
            Some(compile_job_output_regex(query)?)
        } else {
            None
        };
        let needle = if compiled.is_none() {
            query.to_lowercase()
        } else {
            String::new()
        };
        let start_floor = params.start_line.unwrap_or(1).max(1);
        let limit = params
            .max_lines
            .unwrap_or(DEFAULT_JOB_OUTPUT_MAX_LINES)
            .clamp(1, MAX_JOB_OUTPUT_MAX_LINES);
        let ctx = params
            .context_lines
            .unwrap_or(0)
            .min(MAX_JOB_OUTPUT_CONTEXT_LINES);

        let mut match_indices: Vec<usize> = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            let line_no = idx + 1;
            if line_no < start_floor {
                continue;
            }
            let is_match = match &compiled {
                Some(re) => re.is_match(line),
                None => line.to_lowercase().contains(&needle),
            };
            if is_match {
                match_indices.push(idx);
            }
        }
        let matched_lines = match_indices.len();
        let mut shown_count = 0usize;
        let mut shown_start = 0usize;
        let mut shown_end = 0usize;
        let mut truncated = false;
        let mut content = String::new();

        if ctx == 0 {
            for &idx in &match_indices {
                if shown_count >= limit || truncated {
                    truncated = true;
                    break;
                }
                let Some(line) = lines.get(idx) else {
                    continue;
                };
                let line_no = idx + 1;
                let (pushed, line_truncated) = push_numbered_line_or_truncate_first(
                    &mut content,
                    line_no,
                    line,
                    MAX_JOB_OUTPUT_SLICE_BYTES,
                );
                if pushed {
                    if shown_start == 0 {
                        shown_start = line_no;
                    }
                    shown_end = line_no;
                    shown_count += 1;
                    if line_truncated {
                        truncated = true;
                        break;
                    }
                } else {
                    truncated = true;
                    break;
                }
            }
        } else {
            let match_set: HashSet<usize> = match_indices.iter().copied().collect();
            let last_idx = total_lines - 1;
            let mut intervals: Vec<(usize, usize)> = Vec::new();
            for &idx in &match_indices {
                let lo = idx.saturating_sub(ctx);
                let hi = idx.saturating_add(ctx).min(last_idx);
                if let Some(prev) = intervals.last_mut()
                    && lo <= prev.1.saturating_add(1)
                {
                    prev.1 = prev.1.max(hi);
                } else {
                    intervals.push((lo, hi));
                }
            }

            'groups: for (group_idx, &(lo, hi)) in intervals.iter().enumerate() {
                if group_idx > 0
                    && !push_prefixed_line(&mut content, "", "--", MAX_JOB_OUTPUT_SLICE_BYTES)
                {
                    truncated = true;
                    break;
                }
                for idx in lo..=hi {
                    if shown_count >= limit {
                        truncated = true;
                        break 'groups;
                    }
                    let Some(line) = lines.get(idx) else {
                        continue;
                    };
                    let line_no = idx + 1;
                    let prefix = if match_set.contains(&idx) {
                        format!("{line_no}:")
                    } else {
                        format!("{line_no}-")
                    };
                    let (pushed, line_truncated) = push_prefixed_line_or_truncate_first(
                        &mut content,
                        &prefix,
                        line,
                        MAX_JOB_OUTPUT_SLICE_BYTES,
                    );
                    if pushed {
                        if shown_start == 0 {
                            shown_start = line_no;
                        }
                        shown_end = line_no;
                        shown_count += 1;
                        if line_truncated {
                            truncated = true;
                            break 'groups;
                        }
                    } else {
                        truncated = true;
                        break 'groups;
                    }
                }
            }
        }

        return Ok(JobOutputSlice {
            stream: params.stream,
            total_lines,
            total_bytes,
            shown_start_line: shown_start,
            shown_end_line: shown_end,
            matched_lines: Some(matched_lines),
            truncated,
            content,
        });
    }

    if let Some(tail_req) = params.tail_lines {
        let count = tail_req.clamp(1, MAX_JOB_OUTPUT_MAX_LINES).min(total_lines);
        let start_idx = total_lines - count;
        let mut selected: Vec<(usize, &str)> = Vec::new();
        let mut used = 0usize;
        let mut truncated = start_idx > 0;
        for (idx, line) in lines.iter().enumerate().skip(start_idx).rev() {
            let line_no = idx + 1;
            let prefix = format!("{line_no}|");
            let extra = usize::from(!selected.is_empty()) + prefix.len() + line.len();
            if used + extra > MAX_JOB_OUTPUT_SLICE_BYTES {
                truncated = true;
                if selected.is_empty() {
                    let mut single = String::new();
                    let _ = push_prefixed_line_or_truncate_first(
                        &mut single,
                        &prefix,
                        line,
                        MAX_JOB_OUTPUT_SLICE_BYTES,
                    );
                    return Ok(JobOutputSlice {
                        stream: params.stream,
                        total_lines,
                        total_bytes,
                        shown_start_line: line_no,
                        shown_end_line: line_no,
                        matched_lines: None,
                        truncated: true,
                        content: single,
                    });
                }
                break;
            }
            used += extra;
            selected.push((line_no, *line));
        }
        selected.reverse();
        let mut content = String::with_capacity(used);
        for (line_no, line) in &selected {
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&format!("{line_no}|{line}"));
        }
        let shown_start_line = selected.first().map_or(0, |(n, _)| *n);
        let shown_end_line = selected.last().map_or(0, |(n, _)| *n);
        return Ok(JobOutputSlice {
            stream: params.stream,
            total_lines,
            total_bytes,
            shown_start_line,
            shown_end_line,
            matched_lines: None,
            truncated,
            content,
        });
    }

    let start_line = params.start_line.unwrap_or(1).max(1);
    let limit = params
        .max_lines
        .unwrap_or(DEFAULT_JOB_OUTPUT_MAX_LINES)
        .clamp(1, MAX_JOB_OUTPUT_MAX_LINES);
    let start_idx = start_line - 1;
    let mut content = String::new();
    let mut shown_start_line = 0usize;
    let mut shown_end_line = 0usize;
    let mut shown_count = 0usize;
    let mut truncated = false;

    for (idx, line) in lines.iter().enumerate().skip(start_idx) {
        if shown_count >= limit {
            truncated = true;
            break;
        }
        let line_no = idx + 1;
        let (pushed, line_truncated) = push_numbered_line_or_truncate_first(
            &mut content,
            line_no,
            line,
            MAX_JOB_OUTPUT_SLICE_BYTES,
        );
        if pushed {
            if shown_start_line == 0 {
                shown_start_line = line_no;
            }
            shown_end_line = line_no;
            shown_count += 1;
            if line_truncated {
                truncated = true;
                break;
            }
        } else {
            truncated = true;
            break;
        }
    }

    Ok(JobOutputSlice {
        stream: params.stream,
        total_lines,
        total_bytes,
        shown_start_line,
        shown_end_line,
        matched_lines: None,
        truncated,
        content,
    })
}

impl SessionStore {
    pub(crate) fn record_sandbox_job_output(
        &self,
        session_id: &str,
        rec: &SandboxJobOutputRecord,
    ) -> Result<bool> {
        validate_session_id(session_id)?;
        let valid_output_id = validate_output_id(&rec.output_id)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let tx = conn.transaction()?;
        let session_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if session_exists.is_none() {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO sandbox_job_outputs (
                output_id, repo_root, job_id, argv_json, exit_code, timed_out, truncated,
                stdout_bytes, stderr_bytes, stdout_lines, stderr_lines, created_ts
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(output_id) DO UPDATE SET
                repo_root = excluded.repo_root,
                job_id = excluded.job_id,
                argv_json = excluded.argv_json,
                exit_code = excluded.exit_code,
                timed_out = excluded.timed_out,
                truncated = excluded.truncated,
                stdout_bytes = excluded.stdout_bytes,
                stderr_bytes = excluded.stderr_bytes,
                stdout_lines = excluded.stdout_lines,
                stderr_lines = excluded.stderr_lines,
                created_ts = excluded.created_ts",
            params![
                valid_output_id,
                rec.repo_root,
                rec.job_id,
                rec.argv_json,
                rec.exit_code,
                i32::from(rec.timed_out),
                i32::from(rec.truncated),
                rec.stdout_bytes as i64,
                rec.stderr_bytes as i64,
                rec.stdout_lines as i64,
                rec.stderr_lines as i64,
                rec.created_ts as i64,
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO session_job_outputs (session_id, output_id)
             VALUES (?1, ?2)",
            params![session_id, valid_output_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn get_sandbox_job_output(
        &self,
        output_id: &str,
        repo_root: &str,
    ) -> Result<Option<SandboxJobOutputRecord>> {
        let valid_output_id = validate_output_id(output_id)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let row = conn
            .query_row(
                "SELECT output_id, repo_root, job_id, argv_json, exit_code, timed_out, truncated,
                        stdout_bytes, stderr_bytes, stdout_lines, stderr_lines, created_ts
                 FROM sandbox_job_outputs
                 WHERE output_id = ?1 AND repo_root = ?2",
                params![valid_output_id, repo_root],
                |r| {
                    Ok(SandboxJobOutputRecord {
                        output_id: r.get(0)?,
                        repo_root: r.get(1)?,
                        job_id: r.get(2)?,
                        argv_json: r.get(3)?,
                        exit_code: r.get(4)?,
                        timed_out: r.get::<_, i32>(5)? != 0,
                        truncated: r.get::<_, i32>(6)? != 0,
                        stdout_bytes: r.get::<_, i64>(7)?.max(0) as u64,
                        stderr_bytes: r.get::<_, i64>(8)?.max(0) as u64,
                        stdout_lines: r.get::<_, i64>(9)?.max(0) as u64,
                        stderr_lines: r.get::<_, i64>(10)?.max(0) as u64,
                        created_ts: r.get::<_, i64>(11)?.max(0) as u64,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub(crate) fn list_live_job_output_ids(&self) -> Result<HashSet<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("Session DB lock poisoned"))?;
        let mut stmt = conn.prepare("SELECT DISTINCT output_id FROM session_job_outputs")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = HashSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    pub(crate) fn delete_session_with_outputs_dir(
        &self,
        session_id: &str,
        outputs_dir: &Path,
    ) -> Result<bool> {
        validate_session_id(session_id)?;
        let (deleted, orphaned_ids) = {
            let mut conn = self
                .conn
                .lock()
                .map_err(|_| anyhow!("Session DB lock poisoned"))?;
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM session_fts WHERE session_id = ?1",
                params![session_id],
            )?;
            let affected = tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
            let mut orphans = Vec::new();
            if affected > 0 {
                let mut stmt = tx.prepare(
                    "SELECT output_id FROM sandbox_job_outputs
                     WHERE NOT EXISTS (
                         SELECT 1 FROM session_job_outputs sjo
                         WHERE sjo.output_id = sandbox_job_outputs.output_id
                     )",
                )?;
                let mapped = stmt.query_map([], |r| r.get::<_, String>(0))?;
                for row in mapped {
                    orphans.push(row?);
                }
                drop(stmt);
                tx.execute(
                    "DELETE FROM sandbox_job_outputs
                     WHERE NOT EXISTS (
                         SELECT 1 FROM session_job_outputs sjo
                         WHERE sjo.output_id = sandbox_job_outputs.output_id
                     )",
                    [],
                )?;
            }
            tx.commit()?;
            (affected > 0, orphans)
        };
        for id in orphaned_ids {
            remove_job_output_files(outputs_dir, &id);
        }
        Ok(deleted)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sessions_job_outputs.rs"]
mod tests;
