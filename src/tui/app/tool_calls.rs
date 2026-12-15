// SPDX-License-Identifier: GPL-2.0-or-later

//! Tool call transcript reconciliation, sandbox job folding, and preview helpers.

use super::{AppState, ChatItem};
use crate::loop_guard::{LoopGuardMode, is_mutating_tool, is_tracked_read_only_tool};
use crate::mcp::tools::{EDIT_MCP_TOOLS, canonical_mcp_tool_name, normalize_mcp_tool_title};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::truncate_chars;
use serde_json::{Value, json};

const MAX_EDIT_PREVIEW_STORAGE_CHARS: usize = 16 * 1024;
const MAX_GENERIC_INPUT_PREVIEW_CHARS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DiffPreviewLine {
    Added(String),
    Removed(String),
    Context(String),
    Hunk(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedEditPreview {
    pub target: String,
    pub stats: Option<String>,
    pub lines: Vec<DiffPreviewLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchMatchLine {
    pub location: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedRepoSearchOutput {
    pub badge: String,
    pub no_hits: bool,
    pub total_matches: usize,
    pub matches: Vec<SearchMatchLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedAgentFileRead {
    McpSchema {
        server: Option<String>,
        tool: String,
    },
    FileRead {
        summary: String,
        badge: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ParsedSandboxOutput {
    pub job_id: Option<String>,
    pub status: Option<String>,
    pub sandbox: Option<String>,
    pub timeout: Option<String>,
    pub elapsed: Option<String>,
    pub exit_code: Option<String>,
    pub timed_out: bool,
    pub truncated: bool,
    pub error: Option<String>,
    pub stdout_lines: Vec<String>,
    pub stderr_lines: Vec<String>,
}

impl AppState {
    fn find_unflushed_job_block_idx(&self, job_id: &str, match_exec: bool) -> Option<usize> {
        let floor = self
            .flushed_item_count
            .max(self.items.len().saturating_sub(64));
        for idx in (floor..self.items.len()).rev() {
            match &self.items[idx] {
                ChatItem::UserMessage { .. } => break,
                ChatItem::ToolCallBlock {
                    title,
                    input_preview,
                    output_preview,
                    ..
                } if (if match_exec {
                    is_sandbox_exec_title(title)
                } else {
                    is_sandbox_job_status_title(title)
                }) && extract_sandbox_job_id(
                    input_preview.as_deref(),
                    output_preview.as_deref(),
                )
                .as_deref()
                    == Some(job_id) =>
                {
                    return Some(idx);
                }
                _ => {}
            }
        }
        None
    }

    fn apply_tool_call_update_at(&mut self, idx: usize, patch: ToolCallPatch) {
        if let ChatItem::ToolCallBlock {
            id: existing_id,
            title: existing_title,
            kind: existing_kind,
            status: existing_status,
            input_preview: existing_in,
            output_preview: existing_out,
            ..
        } = &mut self.items[idx]
        {
            *existing_id = patch.id;
            if let Some(t) = patch.title
                && (canonical_mcp_tool_name(existing_title).is_none()
                    || canonical_mcp_tool_name(&t).is_some())
            {
                *existing_title = t;
            }
            if patch.kind.is_some() {
                *existing_kind = patch.kind;
            }
            if let Some(s) = patch.status {
                *existing_status = s;
            }
            if patch.input_preview.is_some() {
                *existing_in = patch.input_preview;
            }
            if patch.output_preview.is_some() {
                *existing_out = patch.output_preview;
            }
        }
        self.transcript_cache.invalidate_item(idx);
    }

    pub(super) fn upsert_tool_call(
        &mut self,
        id: String,
        title: Option<String>,
        kind: Option<String>,
        mut status: Option<String>,
        input_preview: Option<String>,
        mut output_preview: Option<String>,
    ) -> bool {
        if title.as_deref().is_some_and(is_sandbox_job_status_title)
            || self.hidden_job_status_calls.contains_key(&id)
        {
            if !self.hidden_job_status_calls.contains_key(&id)
                && self.hidden_job_status_calls.len() >= 64
            {
                self.hidden_job_status_calls.clear();
            }
            let discovered_job_id =
                extract_sandbox_job_id(input_preview.as_deref(), output_preview.as_deref())
                    .or_else(|| self.hidden_job_status_calls.get(&id).cloned().flatten());
            self.hidden_job_status_calls
                .insert(id.clone(), discovered_job_id.clone());

            let acp_done = matches!(status.as_deref(), Some("completed" | "failed" | "error"));
            if let Some(out_text) = output_preview.as_deref() {
                if let Some(ref job_id) = discovered_job_id
                    && let Some(exec_idx) = self.find_unflushed_job_block_idx(job_id, true)
                {
                    if let ChatItem::ToolCallBlock {
                        status: exec_status,
                        output_preview: exec_out,
                        ..
                    } = &mut self.items[exec_idx]
                    {
                        match derive_sandbox_job_status(out_text) {
                            Some(st @ ("pending" | "in_progress")) => {
                                let raw_label = if st == "pending" {
                                    "pending_approval"
                                } else {
                                    "running"
                                };
                                *exec_status = st.to_string();
                                *exec_out = Some(match extract_elapsed_token(out_text) {
                                    Some(raw) => {
                                        format!("job_id={job_id} | status={raw_label} | elapsed={raw}")
                                    }
                                    None => out_text.to_string(),
                                });
                            }
                            Some(final_st) => {
                                *exec_status = final_st.to_string();
                                *exec_out = Some(out_text.to_string());
                                self.loop_tracker.reset();
                                self.loop_warning = None;
                            }
                            None => {
                                if matches!(status.as_deref(), Some("failed" | "error")) {
                                    *exec_status = "failed".to_string();
                                }
                                *exec_out = Some(out_text.to_string());
                            }
                        }
                    }
                    self.transcript_cache.invalidate_item(exec_idx);
                    if acp_done {
                        self.hidden_job_status_calls.remove(&id);
                    }
                    return true;
                }

                if acp_done {
                    self.hidden_job_status_calls.remove(&id);
                    if let Some(ref job_id) = discovered_job_id
                        && let Some(prev_idx) = self.find_unflushed_job_block_idx(job_id, false)
                    {
                        self.apply_tool_call_update_at(
                            prev_idx,
                            ToolCallPatch {
                                id,
                                title,
                                kind,
                                status,
                                input_preview,
                                output_preview,
                            },
                        );
                    } else {
                        self.items.push(ChatItem::ToolCallBlock {
                            seq: None,
                            id,
                            title: title.unwrap_or_else(|| "sandbox_job_status".to_string()),
                            kind,
                            status: status.unwrap_or_else(|| "completed".to_string()),
                            input_preview,
                            output_preview,
                        });
                    }
                    return true;
                }
            }

            if acp_done {
                self.hidden_job_status_calls.remove(&id);
            }
            return false;
        }

        // Tool calls are updated while active, so the matching block is almost
        // always near the tail. Bound the reverse scan to avoid O(n) walks over
        // a large resident window; if not found in the tail, push a new block.
        const TOOL_SCAN_TAIL: usize = 64;
        let start = self.items.len().saturating_sub(TOOL_SCAN_TAIL);
        for idx in (start..self.items.len()).rev() {
            let matches_block = matches!(
                &self.items[idx],
                ChatItem::ToolCallBlock { id: existing_id, .. } if *existing_id == id
            );
            if !matches_block {
                continue;
            }
            let is_exec = title.as_deref().is_some_and(is_sandbox_exec_title)
                || matches!(
                    &self.items[idx],
                    ChatItem::ToolCallBlock { title: existing_title, .. }
                        if is_sandbox_exec_title(existing_title)
                );
            if is_exec
                && let Some(ref out) = output_preview
                && let Some((derived_st, trimmed)) = normalize_sandbox_exec_launch_output(out)
            {
                output_preview = Some(trimmed);
                status = Some(derived_st.to_string());
            }
            self.apply_tool_call_update_at(
                idx,
                ToolCallPatch {
                    id,
                    title,
                    kind,
                    status,
                    input_preview,
                    output_preview,
                },
            );
            self.observe_tool_call_for_loop_guard(idx);
            return true;
        }

        if title.as_deref().is_some_and(is_sandbox_exec_title)
            && let Some(ref out) = output_preview
            && let Some((derived_st, trimmed)) = normalize_sandbox_exec_launch_output(out)
        {
            output_preview = Some(trimmed);
            status = Some(derived_st.to_string());
        }

        self.items.push(ChatItem::ToolCallBlock {
            seq: None,
            id,
            title: title.unwrap_or_else(|| "tool".to_string()),
            kind,
            status: status.unwrap_or_else(|| "pending".to_string()),
            input_preview,
            output_preview,
        });
        let idx = self.items.len() - 1;
        self.observe_tool_call_for_loop_guard(idx);
        true
    }

    fn observe_tool_call_for_loop_guard(&mut self, idx: usize) {
        if self.loop_guard.mode == LoopGuardMode::Off {
            return;
        }
        let Some(ChatItem::ToolCallBlock {
            id,
            title,
            kind,
            status,
            input_preview,
            output_preview,
            ..
        }) = self.items.get(idx)
        else {
            return;
        };
        if !matches!(status.as_str(), "completed" | "failed" | "error") {
            return;
        }
        let short_title = display_tool_title(title);
        if is_sandbox_job_status_title(short_title) {
            return;
        }
        let is_mut =
            is_mutating_tool(short_title) || matches!(kind.as_deref(), Some("edit" | "execute"));
        if is_mut {
            if !id.is_empty() && !self.counted_loop_ids.insert(id.clone()) {
                return;
            }
            self.loop_tracker.reset();
            self.loop_warning = None;
            return;
        }
        let is_ro = is_tracked_read_only_tool(short_title)
            || matches!(kind.as_deref(), Some("read" | "search"));
        if !is_ro {
            return;
        }
        let Some(out_preview) = output_preview.as_deref() else {
            return;
        };
        if !id.is_empty() {
            if self.counted_loop_ids.len() >= 256 {
                self.counted_loop_ids.clear();
            }
            if !self.counted_loop_ids.insert(id.clone()) {
                return;
            }
        }
        let short_owned = short_title.to_string();
        let out_owned = out_preview.to_string();
        let args_val = match input_preview.as_deref() {
            Some(raw) => serde_json::from_str::<Value>(raw)
                .unwrap_or_else(|_| Value::String(raw.to_string())),
            None => json!({}),
        };
        let count = self
            .loop_tracker
            .record_tui_observation(&short_owned, &args_val, &out_owned);
        if count >= self.loop_guard.tui_trigger_after {
            self.loop_warning = Some(format!(" ⚠ Loop: {short_owned} x{count} "));
        }
    }
}

struct ToolCallPatch {
    id: String,
    title: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    input_preview: Option<String>,
    output_preview: Option<String>,
}

pub(crate) fn is_sandbox_exec_title(title: &str) -> bool {
    display_tool_title(title) == "sandbox_exec"
}

pub(crate) fn is_sandbox_job_status_title(title: &str) -> bool {
    display_tool_title(title) == "sandbox_job_status"
}

fn extract_elapsed_token(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("elapsed=")?;
    let len = rest
        .bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || b == b'.')
        .count();
    if len < 2 {
        return None;
    }
    let token = &rest[..len];
    if token.as_bytes()[0].is_ascii_digit() && token.ends_with('s') {
        Some(token)
    } else {
        None
    }
}

fn format_elapsed_value(token: &str) -> Option<String> {
    if !token.as_bytes().first().is_some_and(u8::is_ascii_digit) || !token.ends_with('s') {
        return None;
    }
    if let Some(raw_secs) = token.strip_suffix('s')
        && let Ok(secs) = raw_secs.parse::<u64>()
        && secs >= 60
    {
        return Some(crate::util::format_duration_compact(
            std::time::Duration::from_secs(secs),
        ));
    }
    Some(token.to_string())
}

pub(crate) fn extract_elapsed_label(output_preview: Option<&str>) -> Option<String> {
    format_elapsed_value(extract_elapsed_token(output_preview?)?)
}

fn derive_sandbox_job_status(output: &str) -> Option<&'static str> {
    if output.contains("status=pending_approval") {
        Some("pending")
    } else if output.contains("status=running") {
        Some("in_progress")
    } else if output.contains("status=cancelled") || output.contains("status=denied") {
        Some("failed")
    } else if output.contains("status=finished") {
        if output.contains("exit_code=0")
            && !output.contains("timed_out=true")
            && !output.contains("error=")
        {
            Some("completed")
        } else {
            Some("failed")
        }
    } else {
        None
    }
}

fn trim_sandbox_exec_hint(output: &str) -> &str {
    output
        .split_once("Waiting for interactive user approval")
        .or_else(|| output.split_once("Poll sandbox_job_status"))
        .map_or(output, |(head, _)| head.trim_end())
}

fn normalize_sandbox_exec_launch_output(out: &str) -> Option<(&'static str, String)> {
    let status = if out.contains("status=pending_approval") {
        "pending"
    } else if out.contains("status=running") {
        "in_progress"
    } else {
        return None;
    };
    Some((status, trim_sandbox_exec_hint(out).to_string()))
}

fn extract_sandbox_job_id(
    input_preview: Option<&str>,
    output_preview: Option<&str>,
) -> Option<String> {
    if let Some(inp) = input_preview
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inp)
        && let Some(Value::String(id)) = map.get("job_id")
        && !id.is_empty()
    {
        return Some(id.clone());
    }
    for text in [input_preview, output_preview].into_iter().flatten() {
        if let Some((_, rest)) = text.split_once("job_id=") {
            let trimmed = rest.trim_start_matches(['\'', '"']);
            let id: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

/// Normalize an ACP tool-call `title` to its canonical `devacp-repo` MCP tool
/// name when possible.
pub(crate) fn display_tool_title(title: &str) -> &str {
    normalize_mcp_tool_title(title)
}

pub(crate) fn is_edit_mcp_tool(title: &str) -> bool {
    EDIT_MCP_TOOLS.contains(&display_tool_title(title))
}

pub(crate) fn is_compact_readonly_mcp_tool(title: &str) -> bool {
    is_tracked_read_only_tool(display_tool_title(title))
}

pub(crate) fn format_tool_arg_summary(title: &str, input_preview: Option<&str>) -> Option<String> {
    let raw = input_preview?;
    let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let tool = display_tool_title(title);

    let summary = match tool {
        "sandbox_exec" => {
            let argv: Vec<&str> = map
                .get("argv")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if argv.is_empty() {
                return None;
            }
            let cmd = if argv.len() >= 3
                && matches!(argv[0], "sh" | "/bin/sh" | "bash" | "/bin/bash")
                && matches!(argv[1], "-c" | "-lc" | "-ec" | "-euc" | "-ce")
            {
                argv[2].trim().to_string()
            } else {
                argv.join(" ")
            };
            match str_field(&map, "cwd") {
                Some(cwd) => format!("{cmd} ({cwd})"),
                None => cmd,
            }
        }
        "repo_read_context" => {
            let path = str_field(&map, "path")?;
            let mut out = match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            };
            let start = map.get("start_line").and_then(Value::as_u64);
            let end = map.get("end_line").and_then(Value::as_u64);
            match (start, end) {
                (Some(s), Some(e)) => out.push_str(&format!(":{s}-{e}")),
                (Some(s), None) => out.push_str(&format!(":{s}")),
                _ => {
                    if let Some(sym) = str_field(&map, "symbol") {
                        out.push_str(&format!("::{sym}"));
                    }
                }
            }
            out
        }
        "repo_search" => {
            let query = str_field(&map, "query")?;
            let is_regex = map.get("is_regex").and_then(Value::as_bool) == Some(true);
            let case_sensitive = map.get("case_sensitive").and_then(Value::as_bool) == Some(true);
            let files_only = map.get("files_only").and_then(Value::as_bool) == Some(true);
            let mut filters = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                filters.push(format!("repo:{repo}"));
            }
            if let Some(path) = str_field(&map, "path") {
                filters.push(path.to_string());
            }
            if let Some(glob) = str_field(&map, "glob") {
                filters.push(glob.to_string());
            }
            if case_sensitive {
                filters.push("case".to_string());
            }
            if files_only {
                filters.push("files".to_string());
            }
            let rendered_q = if is_regex {
                format!("/{query}/")
            } else {
                format!("\"{query}\"")
            };
            if filters.is_empty() {
                rendered_q
            } else {
                format!("{rendered_q} ({})", filters.join(" "))
            }
        }
        "repo_tree" => {
            let path = str_field(&map, "path").unwrap_or(".");
            let mut out = match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            };
            if let Some(depth) = map.get("max_depth").and_then(Value::as_u64) {
                out.push_str(&format!(" depth={depth}"));
            }
            out
        }
        "repo_symbols" | "repo_related_files" | "repo_write_file" | "repo_edit" => {
            let path = str_field(&map, "path")?;
            match str_field(&map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            }
        }
        "repo_git_diff" => {
            let mut parts = Vec::new();
            if map.get("staged").and_then(Value::as_bool) == Some(true) {
                parts.push("--staged".to_string());
            }
            if let Some(repo) = str_field(&map, "repo") {
                parts.push(format!("repo:{repo}"));
            }
            if let Some(base) = str_field(&map, "base") {
                parts.push(base.to_string());
            }
            if let Some(path) = str_field(&map, "path") {
                parts.push(path.to_string());
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "repo_git_show" => {
            let mut parts = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                parts.push(format!("repo:{repo}"));
            }
            if let Some(rev) = str_field(&map, "rev") {
                parts.push(rev.to_string());
            }
            if let Some(path) = str_field(&map, "path") {
                parts.push(path.to_string());
            }
            if map.get("patch").and_then(Value::as_bool) == Some(false) {
                parts.push("--no-patch".to_string());
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "repo_git_log" => {
            let mut parts = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                parts.push(format!("repo:{repo}"));
            }
            if let Some(path) = str_field(&map, "path") {
                parts.push(path.to_string());
            }
            if let Some(grep) = str_field(&map, "grep") {
                parts.push(format!("grep=\"{grep}\""));
            }
            if let Some(limit) = map.get("limit").and_then(Value::as_u64) {
                parts.push(format!("-n{limit}"));
            }
            if map.get("stat").and_then(Value::as_bool) == Some(true) {
                parts.push("--stat".to_string());
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "repo_overview" | "repo_git_status" => {
            let repo = str_field(&map, "repo")?;
            format!("repo={repo}")
        }
        "repo_git_commit" => {
            let mut parts = Vec::new();
            for (key, flag) in [
                ("amend", "--amend"),
                ("signoff", "--signoff"),
                ("all", "--all"),
                ("no_edit", "--no-edit"),
                ("allow_empty", "--allow-empty"),
            ] {
                if map.get(key).and_then(Value::as_bool) == Some(true) {
                    parts.push(flag.to_string());
                }
            }
            if let Some(msg) = str_field(&map, "message")
                && let Some(first) = msg.lines().map(str::trim).find(|l| !l.is_empty())
            {
                parts.push(format!("\"{}\"", truncate_chars(first, 64)));
            }
            if let Some(paths) = map.get("paths").and_then(Value::as_array)
                && !paths.is_empty()
            {
                parts.push(format!("({} path(s))", paths.len()));
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "repo_session_search" | "repo_memory_search" => {
            let q = str_field(&map, "query")?;
            format!("\"{q}\"")
        }
        "repo_session_read" => str_field(&map, "session_id")?.to_string(),
        "repo_memory_save" | "repo_memory_delete" => str_field(&map, "key")?.to_string(),
        _ => format_generic_json_summary(&map)?,
    };

    Some(truncate_chars(&sanitize_single_line(&summary), 180))
}

fn format_generic_json_summary(map: &serde_json::Map<String, Value>) -> Option<String> {
    if map.is_empty() {
        return None;
    }
    const PRIORITY_KEYS: &[&str] = &[
        "path", "file", "command", "cmd", "query", "pattern", "url", "key", "name",
    ];
    let mut keys: Vec<&str> = Vec::new();
    for &k in PRIORITY_KEYS {
        if map.contains_key(k) {
            keys.push(k);
        }
    }
    for k in map.keys() {
        if !PRIORITY_KEYS.contains(&k.as_str()) {
            keys.push(k.as_str());
        }
    }

    let mut parts = Vec::new();
    for k in keys.into_iter().take(3) {
        let Some(val) = map.get(k) else {
            continue;
        };
        let rendered = match val {
            Value::String(s) => truncate_chars(&sanitize_single_line(s), 64),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => continue,
            _ => truncate_chars(&sanitize_single_line(&val.to_string()), 48),
        };
        if !rendered.is_empty() {
            parts.push(format!("{k}={rendered}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn str_field<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn join_bounded_preview_lines<I>(header: String, body_lines: I) -> String
where
    I: IntoIterator<Item = String>,
{
    let mut out = header;
    let mut used = out.chars().count();
    let mut truncated = false;
    for line in body_lines {
        let line_chars = 1 + line.chars().count();
        if used + line_chars > MAX_EDIT_PREVIEW_STORAGE_CHARS {
            truncated = true;
            break;
        }
        out.push('\n');
        out.push_str(&line);
        used += line_chars;
    }
    if truncated {
        let suffix = "\n… (preview truncated)";
        if used + suffix.chars().count() <= MAX_EDIT_PREVIEW_STORAGE_CHARS {
            out.push_str(suffix);
        }
    }
    out
}

enum MidDiffOp<'a> {
    Equal(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

fn diff_mid_lines<'a>(old_mid: &[&'a str], new_mid: &[&'a str]) -> Vec<MidDiffOp<'a>> {
    let m = old_mid.len();
    let n = new_mid.len();
    if m == 0 {
        return new_mid.iter().copied().map(MidDiffOp::Add).collect();
    }
    if n == 0 {
        return old_mid.iter().copied().map(MidDiffOp::Remove).collect();
    }
    if m.saturating_mul(n) > 20_000 {
        let mut ops: Vec<MidDiffOp<'a>> = old_mid.iter().copied().map(MidDiffOp::Remove).collect();
        ops.extend(new_mid.iter().copied().map(MidDiffOp::Add));
        return ops;
    }

    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    let mut ops = Vec::with_capacity(m + n);
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_mid[i] == new_mid[j] {
            ops.push(MidDiffOp::Equal(old_mid[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            ops.push(MidDiffOp::Remove(old_mid[i]));
            i += 1;
        } else {
            ops.push(MidDiffOp::Add(new_mid[j]));
            j += 1;
        }
    }
    while i < m {
        ops.push(MidDiffOp::Remove(old_mid[i]));
        i += 1;
    }
    while j < n {
        ops.push(MidDiffOp::Add(new_mid[j]));
        j += 1;
    }
    ops
}

fn min_common_space_indent<'a, I>(lines: I) -> usize
where
    I: IntoIterator<Item = &'a str>,
{
    lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ').count())
        .min()
        .unwrap_or(0)
}

fn dedent_by(line: &str, indent: usize) -> String {
    if line.trim().is_empty() {
        String::new()
    } else {
        line[indent.min(line.len())..].to_string()
    }
}

fn format_repo_edit_from_parts(
    path: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> String {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let max_suffix = (old_lines.len() - prefix).min(new_lines.len() - prefix);
    let suffix = (0..max_suffix)
        .take_while(|&k| {
            old_lines[old_lines.len() - 1 - k] == new_lines[new_lines.len() - 1 - k]
        })
        .count();

    let mid_ops = diff_mid_lines(
        &old_lines[prefix..old_lines.len() - suffix],
        &new_lines[prefix..new_lines.len() - suffix],
    );

    enum RawEntry {
        Removed(String),
        Added(String),
        Context(String),
        Gap(usize),
    }

    let mut entries: Vec<RawEntry> = Vec::new();
    let mut removed_count = 0usize;
    let mut added_count = 0usize;
    let mut eq_run: Vec<&str> = Vec::new();
    let flush_eq = |eq_run: &mut Vec<&str>, entries: &mut Vec<RawEntry>| {
        if eq_run.len() == 1 {
            entries.push(RawEntry::Context(sanitize_terminal_text(eq_run[0])));
        } else if eq_run.len() > 1 {
            entries.push(RawEntry::Gap(eq_run.len()));
        }
        eq_run.clear();
    };
    for op in mid_ops {
        match op {
            MidDiffOp::Equal(s) => eq_run.push(s),
            MidDiffOp::Remove(s) => {
                flush_eq(&mut eq_run, &mut entries);
                removed_count += 1;
                entries.push(RawEntry::Removed(sanitize_terminal_text(s)));
            }
            MidDiffOp::Add(s) => {
                flush_eq(&mut eq_run, &mut entries);
                added_count += 1;
                entries.push(RawEntry::Added(sanitize_terminal_text(s)));
            }
        }
    }

    let min_indent = min_common_space_indent(entries.iter().filter_map(|e| match e {
        RawEntry::Removed(s) | RawEntry::Added(s) | RawEntry::Context(s) => Some(s.as_str()),
        RawEntry::Gap(_) => None,
    }));

    let stats = if replace_all {
        format!("(+{added_count}/-{removed_count}, replace_all)")
    } else {
        format!("(+{added_count}/-{removed_count})")
    };
    let header = format!("path: {path} {stats}");
    let body = entries.into_iter().map(|e| match e {
        RawEntry::Removed(s) => format!("- {}", dedent_by(&s, min_indent)),
        RawEntry::Added(s) => format!("+ {}", dedent_by(&s, min_indent)),
        RawEntry::Context(s) => format!("  {}", dedent_by(&s, min_indent)),
        RawEntry::Gap(n) => format!("@@ ... ({n} unchanged lines)"),
    });
    join_bounded_preview_lines(header, body)
}

fn format_repo_edit_preview(map: &serde_json::Map<String, Value>) -> Option<String> {
    let path = sanitize_single_line(str_field(map, "path")?);
    let old_text = map.get("old_text").and_then(Value::as_str)?;
    let new_text = map.get("new_text").and_then(Value::as_str)?;
    let replace_all = map.get("replace_all").and_then(Value::as_bool) == Some(true);
    Some(format_repo_edit_from_parts(
        &path,
        old_text,
        new_text,
        replace_all,
    ))
}

fn format_repo_write_preview(map: &serde_json::Map<String, Value>) -> Option<String> {
    let path = sanitize_single_line(str_field(map, "path")?);
    let content = map.get("content").and_then(Value::as_str)?;
    let lines: Vec<String> = content.lines().map(sanitize_terminal_text).collect();
    let header = format!("path: {path} (+{} lines, {} bytes)", lines.len(), content.len());
    Some(join_bounded_preview_lines(
        header,
        lines.into_iter().map(|l| format!("+ {l}")),
    ))
}

fn format_repo_patch_from_str(patch: &str) -> String {
    let mut targets: Vec<String> = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed != "/dev/null" {
                let name = sanitize_single_line(trimmed.strip_prefix("b/").unwrap_or(trimmed));
                if !name.is_empty() && !targets.contains(&name) {
                    targets.push(name);
                }
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    if targets.is_empty() {
        for line in patch.lines() {
            if let Some(rest) = line.strip_prefix("--- ") {
                let trimmed = rest.trim();
                if trimmed != "/dev/null" {
                    let name = sanitize_single_line(trimmed.strip_prefix("a/").unwrap_or(trimmed));
                    if !name.is_empty() && !targets.contains(&name) {
                        targets.push(name);
                    }
                }
            }
        }
    }

    let target_label = if targets.is_empty() {
        "patch".to_string()
    } else {
        targets.join(", ")
    };
    let header = format!("patch: {target_label} (+{added}/-{removed})");
    let multi_file = targets.len() > 1;
    let body = patch.lines().filter_map(move |line| {
        if line.starts_with("diff --git ") || line.starts_with("index ") {
            return None;
        }
        if (line.starts_with("--- ") || line.starts_with("+++ ")) && !multi_file {
            return None;
        }
        Some(sanitize_terminal_text(line))
    });
    join_bounded_preview_lines(header, body)
}

fn format_repo_patch_preview(map: &serde_json::Map<String, Value>) -> Option<String> {
    let patch = map.get("patch").and_then(Value::as_str)?;
    Some(format_repo_patch_from_str(patch))
}

fn format_edit_object_map(title: Option<&str>, map: &serde_json::Map<String, Value>) -> Option<String> {
    match title.map(display_tool_title) {
        Some("repo_edit") => format_repo_edit_preview(map),
        Some("repo_write_file") => format_repo_write_preview(map),
        Some("repo_apply_patch") => format_repo_patch_preview(map),
        None => format_repo_edit_preview(map)
            .or_else(|| format_repo_write_preview(map))
            .or_else(|| format_repo_patch_preview(map)),
        _ => None,
    }
}

/// Format an ACP tool call's raw JSON input for TUI storage. Edit tools
/// (`repo_edit`, `repo_write_file`, `repo_apply_patch`) are converted into a
/// compact, dedented diff before truncation so long replacements never drop `path`.
pub(crate) fn format_tool_input_preview(title: Option<&str>, raw_input: &Value) -> String {
    match raw_input {
        Value::Object(map) => {
            if let Some(s) = format_edit_object_map(title, map) {
                return s;
            }
        }
        Value::String(raw) => {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw)
                && let Some(s) = format_edit_object_map(title, &map)
            {
                return s;
            }
        }
        _ => {}
    }
    compact_json_preview_bounded(raw_input, MAX_GENERIC_INPUT_PREVIEW_CHARS, false)
}

fn parse_formatted_edit_preview(formatted: &str) -> Option<ParsedEditPreview> {
    let mut lines_iter = formatted.lines();
    let header_line = lines_iter.next()?;
    let rest = header_line
        .strip_prefix("path: ")
        .or_else(|| header_line.strip_prefix("patch: "))?;
    let (target, stats) = if rest.ends_with(')')
        && let Some((t, s)) = rest.rsplit_once(" (")
    {
        (t.trim().to_string(), Some(format!("({s}")))
    } else {
        (rest.trim().to_string(), None)
    };
    let mut lines = Vec::new();
    for line in lines_iter {
        if line.starts_with("@@") || line == "… (preview truncated)" {
            lines.push(DiffPreviewLine::Hunk(line.to_string()));
        } else if let Some(s) = line.strip_prefix("- ") {
            lines.push(DiffPreviewLine::Removed(s.to_string()));
        } else if let Some(s) = line.strip_prefix("+ ") {
            lines.push(DiffPreviewLine::Added(s.to_string()));
        } else if let Some(s) = line.strip_prefix('-') {
            lines.push(DiffPreviewLine::Removed(s.to_string()));
        } else if let Some(s) = line.strip_prefix('+') {
            lines.push(DiffPreviewLine::Added(s.to_string()));
        } else {
            let clean = line.strip_prefix(' ').unwrap_or(line);
            lines.push(DiffPreviewLine::Context(clean.to_string()));
        }
    }
    Some(ParsedEditPreview {
        target,
        stats,
        lines,
    })
}

struct JsonScan<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> JsonScan<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_ascii_whitespace() {
                self.next();
            } else {
                break;
            }
        }
    }

    fn read_hex4(&mut self) -> Result<u16, bool> {
        let mut val = 0u16;
        for _ in 0..4 {
            let Some(ch) = self.next() else {
                return Err(true);
            };
            let Some(d) = ch.to_digit(16) else {
                return Err(false);
            };
            val = (val << 4) | (d as u16);
        }
        Ok(val)
    }

    /// Read a JSON string starting right after its opening `"`. Returns
    /// `(decoded, was_truncated)`, stripping a trailing `"..."` added by
    /// `truncate_chars` when EOF is hit before a closing quote.
    fn read_string(&mut self) -> (String, bool) {
        let mut out = String::new();
        while let Some(ch) = self.next() {
            match ch {
                '"' => return (out, false),
                '\\' => match self.next() {
                    None => {
                        if let Some(stripped) = out.strip_suffix("...") {
                            out.truncate(stripped.len());
                        }
                        return (out, true);
                    }
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\x08'),
                    Some('f') => out.push('\x0c'),
                    Some('u') => match self.read_hex4() {
                        Ok(u1) => {
                            if (0xD800..=0xDBFF).contains(&u1)
                                && self.s[self.pos..].starts_with("\\u")
                            {
                                let saved = self.pos;
                                self.pos += 2;
                                if let Ok(u2) = self.read_hex4()
                                    && (0xDC00..=0xDFFF).contains(&u2)
                                {
                                    let cp =
                                        0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                    if let Some(decoded) = char::from_u32(cp) {
                                        out.push(decoded);
                                        continue;
                                    }
                                }
                                self.pos = saved;
                            } else if let Some(decoded) = char::from_u32(u1 as u32) {
                                out.push(decoded);
                            }
                        }
                        Err(true) => {
                            if let Some(stripped) = out.strip_suffix("...") {
                                out.truncate(stripped.len());
                            }
                            return (out, true);
                        }
                        Err(false) => {}
                    },
                    Some(other) => out.push(other),
                },
                other => out.push(other),
            }
        }
        if let Some(stripped) = out.strip_suffix("...") {
            out.truncate(stripped.len());
        }
        (out, true)
    }

    fn skip_non_string_value(&mut self) -> bool {
        self.skip_ws();
        match self.peek() {
            Some('{') | Some('[') => {
                let mut depth = 0usize;
                while let Some(ch) = self.next() {
                    match ch {
                        '{' | '[' => depth += 1,
                        '}' | ']' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                return true;
                            }
                        }
                        '"' => {
                            let (_, trunc) = self.read_string();
                            if trunc {
                                return false;
                            }
                        }
                        _ => {}
                    }
                }
                false
            }
            Some(_) => {
                while let Some(ch) = self.peek() {
                    if ch == ',' || ch == '}' {
                        return true;
                    }
                    self.next();
                }
                false
            }
            None => false,
        }
    }
}

/// Extract top-level string fields from a (possibly truncated) JSON object
/// without matching keys inside string values.
fn parse_partial_json_strings(raw: &str) -> Vec<(String, String, bool)> {
    let mut scan = JsonScan::new(raw);
    scan.skip_ws();
    if scan.next() != Some('{') {
        return Vec::new();
    }

    let mut out = Vec::new();
    loop {
        scan.skip_ws();
        match scan.next() {
            Some('}') | None => break,
            Some(',') => continue,
            Some('"') => {
                let (key, key_trunc) = scan.read_string();
                if key_trunc {
                    break;
                }
                scan.skip_ws();
                if scan.next() != Some(':') {
                    break;
                }
                scan.skip_ws();
                match scan.peek() {
                    Some('"') => {
                        scan.next();
                        let (val, val_trunc) = scan.read_string();
                        out.push((key, val, val_trunc));
                        if val_trunc {
                            break;
                        }
                    }
                    Some(_) => {
                        if !scan.skip_non_string_value() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            Some(_) => break,
        }
    }
    out
}

fn extract_target_from_edit_output(output_preview: Option<&str>) -> Option<String> {
    let raw = output_preview?.trim();
    for prefix in ["Wrote: ", "Deleted: "] {
        let rest = raw.strip_prefix(prefix).or_else(|| {
            raw.split_once(&format!(" | {prefix}"))
                .map(|(_, tail)| tail)
        });
        if let Some(after) = rest {
            let path = after
                .split(" | ")
                .next()
                .unwrap_or(after)
                .lines()
                .next()
                .unwrap_or("")
                .trim();
            if !path.is_empty() {
                return Some(sanitize_single_line(path));
            }
        }
    }
    None
}

fn parse_truncated_legacy_edit_json(
    title: &str,
    raw: &str,
    output_preview: Option<&str>,
) -> Option<ParsedEditPreview> {
    let fields = parse_partial_json_strings(raw);
    if fields.is_empty() {
        return None;
    }
    let find_field = |key: &str| -> Option<(&str, bool)> {
        fields
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, v, trunc)| (v.as_str(), *trunc))
    };

    let target = find_field("path")
        .filter(|(_, trunc)| !trunc)
        .map(|(v, _)| sanitize_single_line(v))
        .filter(|s| !s.is_empty())
        .or_else(|| extract_target_from_edit_output(output_preview))
        .unwrap_or_else(|| display_tool_title(title).to_string());

    match display_tool_title(title) {
        "repo_edit" => {
            let old = find_field("old_text");
            let new = find_field("new_text");
            if let (Some((old_s, false)), Some((new_s, false))) = (old, new) {
                let formatted = format_repo_edit_from_parts(&target, old_s, new_s, false);
                return parse_formatted_edit_preview(&formatted);
            }
            if old.is_none() && new.is_none() {
                return None;
            }
            let old_raw: Vec<&str> = old.map_or_else(Vec::new, |(s, _)| s.lines().collect());
            let new_raw: Vec<&str> = new.map_or_else(Vec::new, |(s, _)| s.lines().collect());
            let prefix = if !old_raw.is_empty() && !new_raw.is_empty() {
                old_raw
                    .iter()
                    .zip(&new_raw)
                    .take_while(|(a, b)| a == b)
                    .count()
            } else {
                0
            };

            let old_clean: Vec<String> = old_raw[prefix..]
                .iter()
                .map(|l| sanitize_terminal_text(l))
                .collect();
            let new_clean: Vec<String> = new_raw[prefix..]
                .iter()
                .map(|l| sanitize_terminal_text(l))
                .collect();
            let min_indent = min_common_space_indent(
                old_clean
                    .iter()
                    .chain(new_clean.iter())
                    .map(String::as_str),
            );

            let mut lines: Vec<DiffPreviewLine> = old_clean
                .iter()
                .map(|l| DiffPreviewLine::Removed(dedent_by(l, min_indent)))
                .collect();
            lines.extend(
                new_clean
                    .iter()
                    .map(|l| DiffPreviewLine::Added(dedent_by(l, min_indent))),
            );
            let truncated = old.is_none()
                || new.is_none()
                || old.is_some_and(|(_, t)| t)
                || new.is_some_and(|(_, t)| t);
            if truncated {
                lines.push(DiffPreviewLine::Hunk(
                    "… (truncated in saved session)".to_string(),
                ));
            }
            Some(ParsedEditPreview {
                target,
                stats: None,
                lines,
            })
        }
        "repo_write_file" => {
            let (content, trunc) = find_field("content")?;
            let mut lines: Vec<DiffPreviewLine> = content
                .lines()
                .map(|l| DiffPreviewLine::Added(sanitize_terminal_text(l)))
                .collect();
            if trunc {
                lines.push(DiffPreviewLine::Hunk(
                    "… (truncated in saved session)".to_string(),
                ));
            }
            Some(ParsedEditPreview {
                target,
                stats: None,
                lines,
            })
        }
        "repo_apply_patch" => {
            let (patch, trunc) = find_field("patch")?;
            let formatted = format_repo_patch_from_str(patch);
            let mut parsed = parse_formatted_edit_preview(&formatted)?;
            if parsed.target == "patch"
                && let Some(out_target) = extract_target_from_edit_output(output_preview)
            {
                parsed.target = out_target;
            }
            if trunc {
                parsed.stats = None;
                parsed.lines.push(DiffPreviewLine::Hunk(
                    "… (truncated in saved session)".to_string(),
                ));
            }
            Some(parsed)
        }
        _ => None,
    }
}

pub(crate) fn format_parsed_edit_for_viewer(preview: &ParsedEditPreview) -> String {
    let mut out = match &preview.stats {
        Some(s) => format!("{} {s}", preview.target),
        None => preview.target.clone(),
    };
    for line in &preview.lines {
        out.push('\n');
        match line {
            DiffPreviewLine::Removed(s) => out.push_str(&format!("- {s}")),
            DiffPreviewLine::Added(s) => out.push_str(&format!("+ {s}")),
            DiffPreviewLine::Hunk(s) => out.push_str(s),
            DiffPreviewLine::Context(s) => out.push_str(&format!("  {s}")),
        }
    }
    out
}

pub(crate) fn parse_edit_preview(
    title: &str,
    input_preview: Option<&str>,
    output_preview: Option<&str>,
) -> Option<ParsedEditPreview> {
    if !is_edit_mcp_tool(title) {
        return None;
    }
    let raw = input_preview?;
    if raw.starts_with("path: ") || raw.starts_with("patch: ") {
        return parse_formatted_edit_preview(raw);
    }
    if let Ok(val) = serde_json::from_str::<Value>(raw) {
        let formatted = format_tool_input_preview(Some(title), &val);
        return parse_formatted_edit_preview(&formatted);
    }
    if raw.trim_start().starts_with('{') {
        return parse_truncated_legacy_edit_json(title, raw, output_preview);
    }
    None
}

pub(crate) fn compact_edit_output_footer(
    target: &str,
    status: &str,
    output: &str,
) -> Option<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return None;
    }
    if status == "completed" {
        let wrote_exact = format!("Wrote: {target}");
        if trimmed == wrote_exact {
            return None;
        }
        let wrote_prefix = format!("{wrote_exact} | ");
        if let Some(rest) = trimmed.strip_prefix(&wrote_prefix) {
            return (!rest.trim().is_empty()).then(|| rest.trim().to_string());
        }
    }
    Some(trimmed.to_string())
}

fn strip_argv_clause(line: &str) -> String {
    let Some(argv_idx) = line.find("argv: [") else {
        return line.to_string();
    };
    let json_slice = &line[argv_idx + "argv: ".len()..];
    let mut stream = serde_json::Deserializer::from_str(json_slice).into_iter::<Value>();
    if let Some(Ok(_)) = stream.next() {
        let after = argv_idx + "argv: ".len() + stream.byte_offset();
        let head = line[..argv_idx].trim_end();
        let tail = line[after..].trim_start();
        if head.is_empty() {
            tail.strip_prefix('|').map_or(tail, str::trim_start).to_string()
        } else if tail.is_empty() {
            head.to_string()
        } else if tail.starts_with('|') {
            format!("{head} {tail}")
        } else {
            format!("{head} | {tail}")
        }
    } else {
        line[..argv_idx].trim_end().to_string()
    }
}

fn trim_empty_edge_lines(lines: &mut Vec<String>) {
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
}

pub(crate) fn parse_sandbox_output(raw: &str) -> Option<ParsedSandboxOutput> {
    if !raw.contains("job_id=")
        && !raw.contains("exit_code=")
        && !raw.contains("[stdout]")
        && !raw.contains("[stderr]")
    {
        return None;
    }

    enum Section {
        Header,
        Stdout,
        Stderr,
    }

    let mut parsed = ParsedSandboxOutput::default();
    let mut section = Section::Header;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "[stdout]" {
            section = Section::Stdout;
            continue;
        }
        if trimmed == "[stderr]" {
            section = Section::Stderr;
            continue;
        }

        match section {
            Section::Stdout => parsed.stdout_lines.push(line.to_string()),
            Section::Stderr => parsed.stderr_lines.push(line.to_string()),
            Section::Header => {
                if trimmed.is_empty() {
                    continue;
                }
                let cleaned = strip_argv_clause(trimmed);
                let (meta_part, err_part) = if let Some((head, err)) = cleaned.split_once(" | error=")
                {
                    (head, Some(err.trim()))
                } else if let Some(err) = cleaned.strip_prefix("error=") {
                    ("", Some(err.trim()))
                } else {
                    (cleaned.as_str(), None)
                };
                if let Some(err) = err_part
                    && !err.is_empty()
                {
                    parsed.error = Some(err.to_string());
                }
                for seg in meta_part.split(" | ") {
                    let seg = seg.trim();
                    if let Some(v) = seg.strip_prefix("job_id=") {
                        parsed.job_id = Some(v.to_string());
                    } else if let Some(v) = seg.strip_prefix("status=") {
                        parsed.status = Some(v.to_string());
                    } else if let Some(v) = seg.strip_prefix("sandbox=") {
                        parsed.sandbox = Some(v.to_string());
                    } else if let Some(v) = seg.strip_prefix("timeout=") {
                        parsed.timeout = Some(v.to_string());
                    } else if let Some(v) = seg.strip_prefix("elapsed=") {
                        let tok: String = v
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
                            .collect();
                        if let Some(fmt) = format_elapsed_value(&tok) {
                            parsed.elapsed = Some(fmt);
                        }
                    } else if let Some(v) = seg.strip_prefix("exit_code=") {
                        parsed.exit_code = Some(v.to_string());
                    } else if seg == "timed_out=true" {
                        parsed.timed_out = true;
                    } else if seg == "truncated=true" {
                        parsed.truncated = true;
                    }
                }
            }
        }
    }

    trim_empty_edge_lines(&mut parsed.stdout_lines);
    trim_empty_edge_lines(&mut parsed.stderr_lines);
    Some(parsed)
}

fn format_search_hit_badge(matches: usize, files: usize, truncated: bool) -> String {
    let hit_word = if matches == 1 { "hit" } else { "hits" };
    let file_word = if files == 1 { "file" } else { "files" };
    let plus = if truncated { "+" } else { "" };
    format!("{matches}{plus} {hit_word} · {files} {file_word}")
}

pub(crate) fn parse_repo_search_output(raw: &str) -> Option<ParsedRepoSearchOutput> {
    let trimmed = raw.trim();
    if trimmed.starts_with("No matches for '") {
        return Some(ParsedRepoSearchOutput {
            badge: "no hits".to_string(),
            no_hits: true,
            total_matches: 0,
            matches: Vec::new(),
        });
    }

    let mut lines = trimmed.lines();
    let first = lines.next()?.trim();
    let truncated = trimmed.contains("\n... truncated at ");

    if let Some(inner) = first
        .strip_prefix("Matching files (")
        .and_then(|s| s.strip_suffix("):"))
        && let Some((f_part, m_part)) = inner.split_once(", ")
    {
        let files: usize = f_part.split_whitespace().next()?.parse().ok()?;
        let total_matches: usize = m_part.split_whitespace().next()?.parse().ok()?;
        let mut matches = Vec::new();
        for line in lines {
            let l = line.trim();
            if l.is_empty() || l.starts_with("... truncated at ") {
                continue;
            }
            if let Some((path, cnt)) = l.rsplit_once(" (")
                && cnt.ends_with(')')
            {
                matches.push(SearchMatchLine {
                    location: path.trim().to_string(),
                    text: format!("({cnt}"),
                });
            }
        }
        return Some(ParsedRepoSearchOutput {
            badge: format_search_hit_badge(total_matches, files, truncated),
            no_hits: false,
            total_matches,
            matches,
        });
    }

    let rest = first.strip_prefix("Found ")?;
    let (m_str, after_m) = rest.split_once(" matches across ")?;
    let f_str = after_m.strip_suffix(" files:")?;
    let total_matches: usize = m_str.trim().parse().ok()?;
    let files: usize = f_str.trim().parse().ok()?;

    let mut matches = Vec::new();
    let mut current_file = String::new();
    for line in lines {
        if let Some(hdr) = line
            .strip_prefix("=== ")
            .and_then(|s| s.strip_suffix(" ==="))
        {
            current_file = hdr.trim().to_string();
            continue;
        }
        if line.trim().starts_with("... truncated at ") {
            continue;
        }
        let s = line.trim_start();
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && let Some(text) = s[digits..].strip_prefix(": ")
        {
            let line_no = &s[..digits];
            let location = if current_file.is_empty() {
                line_no.to_string()
            } else {
                format!("{current_file}:{line_no}")
            };
            matches.push(SearchMatchLine {
                location,
                text: text.trim().to_string(),
            });
        }
    }

    Some(ParsedRepoSearchOutput {
        badge: format_search_hit_badge(total_matches, files, truncated),
        no_hits: false,
        total_matches,
        matches,
    })
}

pub(crate) fn parse_read_context_badge(
    arg_summary: Option<&str>,
    output_preview: Option<&str>,
) -> Option<String> {
    let first = output_preview?.lines().next()?.trim();
    if first.ends_with("(empty file, 0 lines)") {
        return Some("empty".to_string());
    }
    let (_, bracket) = first.split_once('[')?;
    let (inside, _) = bracket.split_once(']')?;
    let (range_part, total_part) = inside.split_once(" | total ")?;
    let total = total_part.strip_suffix(" lines")?.trim();

    if range_part.starts_with("symbol ") {
        let (_, range) = range_part.rsplit_once(", lines ")?;
        let range = range.strip_suffix(')')?.trim();
        return Some(format!("L{range} / {total}"));
    }
    if let Some(range) = range_part.strip_prefix("lines ") {
        let range = range.trim();
        if arg_summary.is_some_and(|s| s.ends_with(&format!(":{range}")))
            && let Some((s_str, e_str)) = range.split_once('-')
            && let (Ok(s), Ok(e)) = (s_str.parse::<usize>(), e_str.parse::<usize>())
        {
            return Some(format!("{} lines / {total}", e.saturating_sub(s) + 1));
        }
        return Some(format!("L{range} / {total}"));
    }
    None
}

fn extract_schema_tool_name(output_preview: Option<&str>) -> Option<String> {
    let raw = output_preview?;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        let candidate = if let Some(idx) = trimmed.find(": {")
            && trimmed[..idx].bytes().all(|b| b.is_ascii_digit())
        {
            &trimmed[idx + 2..]
        } else {
            trimmed
        };
        if candidate.starts_with('{')
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(candidate)
            && let Some(name) = str_field(&map, "name")
        {
            return Some(sanitize_single_line(name));
        }
    }
    None
}

fn parse_mcp_schema_read(
    norm_path: &str,
    output_preview: Option<&str>,
) -> Option<(Option<String>, String)> {
    if !norm_path.ends_with(".json") {
        return None;
    }
    let (before_mcp, after_mcp) = norm_path.rsplit_once("/mcp/")?;
    let (server, file_name) = match after_mcp.split_once('/') {
        Some((srv, rest)) if !srv.is_empty() && !rest.is_empty() && !rest.contains('/') => (
            Some(sanitize_single_line(srv)).filter(|s| !s.is_empty()),
            rest,
        ),
        None if !after_mcp.is_empty() => (None, after_mcp),
        _ => return None,
    };

    let is_agy_schema_dir =
        before_mcp.contains(".gemini/") || before_mcp.to_ascii_lowercase().contains("antigravity");
    let has_schema_body = output_preview.is_some_and(|o| {
        o.contains("\"name\":") && (o.contains("\"parameters\":") || o.contains("\"inputSchema\":"))
    });
    if !is_agy_schema_dir && !has_schema_body {
        return None;
    }

    let file_stem = sanitize_single_line(file_name.strip_suffix(".json")?);
    let tool = extract_schema_tool_name(output_preview)
        .filter(|s| !s.is_empty())
        .unwrap_or(file_stem);
    if tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

fn parse_showing_lines_badge(summary: &str, output_preview: Option<&str>) -> Option<String> {
    let first = output_preview?.lines().next()?.trim();
    let rest = first.strip_prefix("Showing lines ")?;
    let (range_part, total_str) = rest.split_once(" of ")?;
    let (s_str, e_str) = range_part.split_once('-')?;
    let s: usize = s_str.trim().parse().ok()?;
    let e: usize = e_str.trim().parse().ok()?;
    let t: usize = total_str.trim().parse().ok()?;
    if s == 1 && e == 1 && t == 1 {
        return Some("1 line".to_string());
    }
    if summary.ends_with(&format!(":{s}-{e}")) {
        Some(format!("{} lines / {t}", e.saturating_sub(s) + 1))
    } else {
        Some(format!("L{s}-{e} / {t}"))
    }
}

pub(crate) fn parse_agent_file_read(
    title: &str,
    kind: Option<&str>,
    input_preview: Option<&str>,
    output_preview: Option<&str>,
) -> Option<ParsedAgentFileRead> {
    let title_path = title.trim().strip_prefix("File ")?.trim();
    if title_path.is_empty() || kind.is_some_and(|k| k != "read") {
        return None;
    }

    let parsed_input = input_preview.and_then(|raw| match serde_json::from_str::<Value>(raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    });
    let json_path = parsed_input
        .as_ref()
        .and_then(|m| str_field(m, "Path").or_else(|| str_field(m, "path")));
    let start_line = parsed_input
        .as_ref()
        .and_then(|m| m.get("StartLine").or_else(|| m.get("start_line")))
        .and_then(Value::as_u64);
    let end_line = parsed_input
        .as_ref()
        .and_then(|m| m.get("EndLine").or_else(|| m.get("end_line")))
        .and_then(Value::as_u64);

    let has_read_signal = kind == Some("read")
        || json_path.is_some()
        || output_preview.is_some_and(|o| o.trim_start().starts_with("Showing lines "));
    if !has_read_signal {
        return None;
    }

    let effective_path = json_path.unwrap_or(title_path);
    let norm = effective_path.replace('\\', "/");
    if let Some((server, tool)) = parse_mcp_schema_read(&norm, output_preview) {
        return Some(ParsedAgentFileRead::McpSchema { server, tool });
    }

    let mut summary = sanitize_single_line(effective_path);
    match (start_line, end_line) {
        (Some(s), Some(e)) => summary.push_str(&format!(":{s}-{e}")),
        (Some(s), None) => summary.push_str(&format!(":{s}")),
        _ => {}
    }
    let badge = parse_showing_lines_badge(&summary, output_preview);
    Some(ParsedAgentFileRead::FileRead { summary, badge })
}

pub(crate) fn compact_json_preview_bounded(
    val: &Value,
    max_chars: usize,
    multiline_strings: bool,
) -> String {
    match val {
        Value::String(s) if multiline_strings => {
            truncate_chars(&sanitize_terminal_text(s), max_chars)
        }
        Value::String(s) => truncate_chars(&sanitize_single_line(s), max_chars),
        _ => {
            let raw = serde_json::to_string(val).unwrap_or_default();
            truncate_chars(&sanitize_single_line(&raw), max_chars)
        }
    }
}

pub fn compact_json_preview(val: &Value) -> String {
    compact_json_preview_bounded(val, 160, false)
}
