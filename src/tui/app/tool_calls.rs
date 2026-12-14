// SPDX-License-Identifier: GPL-2.0-or-later

//! Tool call transcript reconciliation, sandbox job folding, and preview helpers.

use super::{AppState, ChatItem};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::truncate_chars;
use serde_json::Value;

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
            if let Some(t) = patch.title {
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
        true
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

fn is_mcp_tool_title(title: &str, tool_name: &str) -> bool {
    let base = title.trim();
    if base == tool_name {
        return true;
    }
    base.strip_suffix(tool_name).is_some_and(|prefix| {
        prefix.ends_with(['_', '/', ':', '.', ' '])
    })
}

pub(crate) fn is_sandbox_exec_title(title: &str) -> bool {
    is_mcp_tool_title(title, "sandbox_exec")
}

pub(crate) fn is_sandbox_job_status_title(title: &str) -> bool {
    is_mcp_tool_title(title, "sandbox_job_status")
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

pub(crate) fn extract_elapsed_label(output_preview: Option<&str>) -> Option<String> {
    let token = extract_elapsed_token(output_preview?)?;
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

pub(crate) fn display_tool_title(title: &str) -> &str {
    let trimmed = title.trim();
    for prefix in [
        "mcp__devacp-repo__",
        "devacp-repo_",
        "devacp-repo/",
        "devacp-repo:",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest;
        }
    }
    trimmed
}

pub(crate) fn is_compact_readonly_mcp_tool(title: &str) -> bool {
    matches!(
        display_tool_title(title),
        "repo_overview"
            | "repo_tree"
            | "repo_search"
            | "repo_symbols"
            | "repo_read_context"
            | "repo_git_status"
            | "repo_git_diff"
            | "repo_git_show"
            | "repo_git_log"
            | "repo_related_files"
            | "repo_refs_list"
            | "repo_session_search"
            | "repo_session_read"
            | "repo_memory_list"
            | "repo_memory_search"
    )
}

pub(crate) fn format_tool_arg_summary(title: &str, input_preview: Option<&str>) -> Option<String> {
    fn str_field<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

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
            if filters.is_empty() {
                format!("\"{query}\"")
            } else {
                format!("\"{query}\" ({})", filters.join(" "))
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
        "repo_git_diff" | "repo_git_show" | "repo_git_log" => {
            let mut parts = Vec::new();
            if let Some(repo) = str_field(&map, "repo") {
                parts.push(format!("repo:{repo}"));
            }
            if let Some(rev) = str_field(&map, "rev").or_else(|| str_field(&map, "base")) {
                parts.push(rev.to_string());
            }
            if let Some(path) = str_field(&map, "path") {
                parts.push(path.to_string());
            }
            if let Some(grep) = str_field(&map, "grep") {
                parts.push(format!("grep=\"{grep}\""));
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
        "repo_session_search" | "repo_memory_search" => {
            let q = str_field(&map, "query")?;
            format!("\"{q}\"")
        }
        "repo_session_read" => str_field(&map, "session_id")?.to_string(),
        "repo_memory_save" | "repo_memory_delete" => str_field(&map, "key")?.to_string(),
        _ => return None,
    };

    Some(truncate_chars(&sanitize_single_line(&summary), 180))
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
