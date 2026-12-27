// SPDX-License-Identifier: GPL-2.0-or-later

//! Title-independent MCP tool-event correlation, sandbox job folding, and preview helpers.

use super::{AppState, ChatItem};
use crate::loop_guard::LoopGuardMode;
use crate::mcp::tools::{
    McpCallEffect, TuiToolClass, canonical_mcp_tool_name, classify_mcp_call,
    classify_tui_tool_label, short_mcp_display_label,
};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::tool_display::{McpToolEvent, ToolDisplay};
use crate::util::truncate_chars;
use serde_json::{Value, json};

const MAX_PENDING_MCP_EVENTS: usize = 64;
const MAX_TRACKED_HASHES: usize = 128;

pub(crate) struct ToolCallIncoming {
    pub id: String,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub input_preview: Option<String>,
    pub output_preview: Option<String>,
    pub args_hash: Option<String>,
    pub output_hash: Option<String>,
    pub acp_display: Option<Box<ToolDisplay>>,
    pub location: Option<String>,
    pub mime_type: Option<String>,
}

fn hashes_match_tier(
    tracked_args: Option<&str>,
    tracked_out: Option<&str>,
    ev: &McpToolEvent,
) -> Option<u8> {
    let args_match = tracked_args.is_some_and(|a| a == ev.args_hash);
    let out_match = tracked_out
        .zip(ev.output_hash.as_deref())
        .is_some_and(|(a, b)| a == b);
    match (args_match, out_match) {
        (true, true) => Some(3),
        (false, true) => Some(2),
        (true, false) => Some(1),
        (false, false) => None,
    }
}

impl AppState {
    fn find_unflushed_job_block_by_job_id(&self, job_id: &str) -> Option<usize> {
        let floor = self
            .flushed_item_count
            .max(self.items.len().saturating_sub(64));
        for (idx, item) in self.items.iter().enumerate().skip(floor).rev() {
            match item {
                ChatItem::UserMessage { .. } => break,
                ChatItem::ToolCallBlock {
                    job_id: Some(jid), ..
                } if jid == job_id => return Some(idx),
                _ => {}
            }
        }
        None
    }

    fn take_matching_pending_event(
        &mut self,
        args_hash: Option<&str>,
        output_hash: Option<&str>,
    ) -> Option<McpToolEvent> {
        let mut best: Option<(usize, u8)> = None;
        for (idx, ev) in self.pending_mcp_events.iter().enumerate() {
            let Some(tier) = hashes_match_tier(args_hash, output_hash, ev) else {
                continue;
            };
            if best.is_none_or(|(_, best_tier)| tier > best_tier) {
                best = Some((idx, tier));
                if tier == 3 {
                    break;
                }
            }
        }
        best.and_then(|(idx, _)| self.pending_mcp_events.remove(idx))
    }

    fn push_pending_mcp_event(&mut self, ev: McpToolEvent) {
        while self.pending_mcp_events.len() >= MAX_PENDING_MCP_EVENTS {
            self.pending_mcp_events.pop_front();
        }
        self.pending_mcp_events.push_back(ev);
    }

    fn find_matching_tail_block_for_event(&self, ev: &McpToolEvent) -> Option<(usize, u8)> {
        let start = self.items.len().saturating_sub(32);
        let mut best: Option<(usize, u8)> = None;
        for (idx, item) in self.items.iter().enumerate().skip(start).rev() {
            let ChatItem::ToolCallBlock {
                id, display: None, ..
            } = item
            else {
                continue;
            };
            let Some((tracked_args, tracked_out)) = self.tool_call_hashes.get(id) else {
                continue;
            };
            let Some(tier) = hashes_match_tier(tracked_args.as_deref(), tracked_out.as_deref(), ev)
            else {
                continue;
            };
            if best.is_none_or(|(_, best_tier)| tier > best_tier) {
                best = Some((idx, tier));
                if tier == 3 {
                    break;
                }
            }
        }
        best
    }

    fn apply_mcp_event_to_block(&mut self, idx: usize, ev: &McpToolEvent, is_poll: bool) {
        if let Some(ChatItem::ToolCallBlock {
            status,
            display,
            job_id,
            ..
        }) = self.items.get_mut(idx)
        {
            *display = Some(Box::new(ev.display.clone()));
            if let Some(jid) = &ev.job_id {
                *job_id = Some(jid.clone());
            }
            if let Some(st) = &ev.status_override {
                *status = st.clone();
            }
        }
        self.transcript_cache.invalidate_item(idx);
        if is_poll {
            if matches!(
                ev.status_override.as_deref(),
                Some("completed" | "failed" | "error")
            ) {
                self.loop_tracker.reset();
                self.loop_warning = None;
            }
        } else {
            self.observe_tool_call_for_loop_guard(idx);
        }
    }

    /// Record a structured event emitted directly by `ToolRegistry` and correlate it
    /// with an existing or upcoming ACP `ToolCallBlock` independently of its `title`.
    pub(crate) fn record_mcp_tool_event(&mut self, ev: McpToolEvent) {
        if ev.is_job_status_poll {
            if let Some(ref jid) = ev.job_id
                && let Some(exec_idx) = self.find_unflushed_job_block_by_job_id(jid)
            {
                self.apply_mcp_event_to_block(exec_idx, &ev, true);
                if let Some((stray_idx, _)) = self.find_matching_tail_block_for_event(&ev)
                    && stray_idx != exec_idx
                    && stray_idx >= self.flushed_item_count
                    && let Some(ChatItem::ToolCallBlock {
                        id: stray_id,
                        job_id: None,
                        status: stray_status,
                        ..
                    }) = self.items.get(stray_idx)
                {
                    if !matches!(stray_status.as_str(), "completed" | "failed" | "error") {
                        if self.hidden_job_status_calls.len() >= 64 {
                            self.hidden_job_status_calls.clear();
                        }
                        self.hidden_job_status_calls
                            .insert(stray_id.clone(), ev.job_id.clone());
                    }
                    self.items.remove(stray_idx);
                    self.transcript_cache.invalidate_all();
                }
            }
            // Keep in pending_mcp_events so a subsequent ACP notification for this poll
            // still recognizes `is_job_status_poll` and stays hidden even with an
            // arbitrary ACP title.
            self.push_pending_mcp_event(ev);
            return;
        }

        if let Some((idx, _)) = self.find_matching_tail_block_for_event(&ev) {
            self.apply_mcp_event_to_block(idx, &ev, false);
            return;
        }

        self.push_pending_mcp_event(ev);
    }

    fn apply_tool_call_update_at(
        &mut self,
        idx: usize,
        inc: ToolCallIncoming,
        matched_ev: Option<McpToolEvent>,
    ) {
        let (prefer_new_display, new_display, new_job_id, new_status) = match matched_ev {
            Some(ev) => (
                true,
                Some(Box::new(ev.display)),
                ev.job_id,
                ev.status_override.or(inc.status),
            ),
            None => (false, inc.acp_display, None, inc.status),
        };
        if let Some(ChatItem::ToolCallBlock {
            id: existing_id,
            title: existing_title,
            kind: existing_kind,
            status: existing_status,
            input_preview: existing_in,
            output_preview: existing_out,
            display: existing_display,
            job_id: existing_job_id,
            location: existing_location,
            mime_type: existing_mime,
            ..
        }) = self.items.get_mut(idx)
        {
            *existing_id = inc.id;
            if let Some(t) = inc.title
                && (canonical_mcp_tool_name(existing_title).is_none()
                    || canonical_mcp_tool_name(&t).is_some())
            {
                *existing_title = t;
            }
            if inc.kind.is_some() {
                *existing_kind = inc.kind;
            }
            if let Some(jid) = new_job_id {
                *existing_job_id = Some(jid);
            }
            if let Some(s) = new_status {
                let keep_live_job = existing_job_id.is_some()
                    && matches!(existing_status.as_str(), "pending" | "in_progress")
                    && !prefer_new_display
                    && s == "completed";
                if !keep_live_job {
                    *existing_status = s;
                }
            }
            if inc.input_preview.is_some() {
                *existing_in = inc.input_preview;
            }
            if inc.output_preview.is_some() {
                *existing_out = inc.output_preview;
            }
            if let Some(disp) = new_display
                && (prefer_new_display || existing_display.is_none())
            {
                *existing_display = Some(disp);
            }
            if inc.location.is_some() {
                *existing_location = inc.location;
            }
            if inc.mime_type.is_some() {
                *existing_mime = inc.mime_type;
            }
        }
        self.transcript_cache.invalidate_item(idx);
    }

    pub(super) fn upsert_tool_call(&mut self, inc: ToolCallIncoming) -> bool {
        if !inc.id.is_empty() {
            if !self.tool_call_hashes.contains_key(&inc.id)
                && self.tool_call_hashes.len() >= MAX_TRACKED_HASHES
            {
                self.tool_call_hashes.clear();
            }
            let entry = self
                .tool_call_hashes
                .entry(inc.id.clone())
                .or_insert((None, None));
            if inc.args_hash.is_some() {
                entry.0 = inc.args_hash.clone();
            }
            if inc.output_hash.is_some() {
                entry.1 = inc.output_hash.clone();
            }
        }

        let (merged_args, merged_out) = self
            .tool_call_hashes
            .get(&inc.id)
            .cloned()
            .unwrap_or_else(|| (inc.args_hash.clone(), inc.output_hash.clone()));

        let matched_ev =
            self.take_matching_pending_event(merged_args.as_deref(), merged_out.as_deref());

        let is_poll = matched_ev.as_ref().is_some_and(|e| e.is_job_status_poll)
            || is_sandbox_job_status_call(inc.title.as_deref(), inc.input_preview.as_deref())
            || self.hidden_job_status_calls.contains_key(&inc.id);

        if is_poll {
            if !self.hidden_job_status_calls.contains_key(&inc.id)
                && self.hidden_job_status_calls.len() >= 64
            {
                self.hidden_job_status_calls.clear();
            }
            let discovered_job_id = matched_ev
                .as_ref()
                .and_then(|e| e.job_id.clone())
                .or_else(|| self.hidden_job_status_calls.get(&inc.id).cloned().flatten());
            self.hidden_job_status_calls
                .insert(inc.id.clone(), discovered_job_id.clone());

            let acp_done = matches!(
                inc.status.as_deref(),
                Some("completed" | "failed" | "error")
            );
            let mut updated_exec = false;
            if let Some(ref jid) = discovered_job_id
                && let Some(exec_idx) = self.find_unflushed_job_block_by_job_id(jid)
            {
                if let Some(ref ev) = matched_ev {
                    self.apply_mcp_event_to_block(exec_idx, ev, true);
                    updated_exec = true;
                }
                if inc.output_preview.is_some() {
                    if let Some(ChatItem::ToolCallBlock {
                        output_preview: exec_out,
                        ..
                    }) = self.items.get_mut(exec_idx)
                    {
                        *exec_out = inc.output_preview.clone();
                    }
                    self.transcript_cache.invalidate_item(exec_idx);
                    updated_exec = true;
                }
                if acp_done {
                    self.hidden_job_status_calls.remove(&inc.id);
                }
                return updated_exec;
            }

            if acp_done {
                self.hidden_job_status_calls.remove(&inc.id);
                if matched_ev.is_none() && inc.output_preview.is_some() {
                    // No matching `sandbox_exec` block exists (e.g., `--mcp-transport stdio` or
                    // orphan poll): render visibly as a standard ACP tool block so output is not lost.
                    self.items.push(ChatItem::ToolCallBlock {
                        seq: None,
                        id: inc.id,
                        title: inc.title.unwrap_or_else(|| "sandbox job".to_string()),
                        kind: inc.kind,
                        status: inc.status.unwrap_or_else(|| "completed".to_string()),
                        input_preview: inc.input_preview,
                        output_preview: inc.output_preview,
                        display: inc.acp_display,
                        job_id: None,
                        location: inc.location,
                        mime_type: inc.mime_type,
                    });
                    return true;
                }
            }
            return false;
        }

        // Tool calls are updated while active, so the matching block is almost
        // always near the tail. Bound the reverse scan to avoid O(n) walks over
        // a large resident window; if not found in the tail, push a new block.
        const TOOL_SCAN_TAIL: usize = 64;
        let start = self.items.len().saturating_sub(TOOL_SCAN_TAIL);
        for (idx, item) in self.items.iter().enumerate().skip(start).rev() {
            let matches_block = matches!(
                item,
                ChatItem::ToolCallBlock { id: existing_id, .. } if *existing_id == inc.id
            );
            if !matches_block {
                continue;
            }
            self.apply_tool_call_update_at(idx, inc, matched_ev);
            self.observe_tool_call_for_loop_guard(idx);
            return true;
        }

        let (ev_display, ev_job_id, resolved_status) = match matched_ev {
            Some(ev) => (
                Some(Box::new(ev.display)),
                ev.job_id,
                ev.status_override.or(inc.status),
            ),
            None => (inc.acp_display, None, inc.status),
        };
        self.items.push(ChatItem::ToolCallBlock {
            seq: None,
            id: inc.id,
            title: inc.title.unwrap_or_else(|| "tool".to_string()),
            kind: inc.kind,
            status: resolved_status.unwrap_or_else(|| "pending".to_string()),
            input_preview: inc.input_preview,
            output_preview: inc.output_preview,
            display: ev_display,
            job_id: ev_job_id,
            location: inc.location,
            mime_type: inc.mime_type,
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
            display,
            ..
        }) = self.items.get(idx)
        else {
            return;
        };
        if !matches!(status.as_str(), "completed" | "failed" | "error") {
            return;
        }
        let args_val = match input_preview.as_deref() {
            Some(raw) => serde_json::from_str::<Value>(raw)
                .unwrap_or_else(|_| Value::String(raw.to_string())),
            None => json!({}),
        };
        let (short_title, effect) = if let Some(disp) = display.as_deref() {
            let eff = match classify_tui_tool_label(&disp.tool) {
                TuiToolClass::Read | TuiToolClass::Search | TuiToolClass::OtherReadOnly => {
                    McpCallEffect::ReadOnly
                }
                TuiToolClass::Mutating => McpCallEffect::Mutating,
                TuiToolClass::Poll => McpCallEffect::Poll,
                TuiToolClass::Unknown => McpCallEffect::Unknown,
            };
            (disp.tool.as_str(), eff)
        } else if let Some(canonical) = canonical_mcp_tool_name(title) {
            (
                short_mcp_display_label(title),
                classify_mcp_call(canonical, &args_val),
            )
        } else {
            (display_tool_title(title), McpCallEffect::Unknown)
        };
        if effect == McpCallEffect::Poll {
            return;
        }
        let is_mut = effect == McpCallEffect::Mutating
            || matches!(kind.as_deref(), Some("edit" | "execute"));
        if is_mut {
            if !id.is_empty() && !self.counted_loop_ids.insert(id.clone()) {
                return;
            }
            self.loop_tracker.reset();
            self.loop_warning = None;
            return;
        }
        let is_ro =
            effect == McpCallEffect::ReadOnly || matches!(kind.as_deref(), Some("read" | "search"));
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
        let count = self
            .loop_tracker
            .record_tui_observation(&short_owned, &args_val, &out_owned);
        if count >= self.loop_guard.tui_trigger_after {
            self.loop_warning = Some(format!(" ⚠ Loop: {short_owned} x{count} "));
        }
    }
}

pub(crate) fn is_sandbox_job_status_call(title: Option<&str>, input_preview: Option<&str>) -> bool {
    let Some(raw_title) = title else {
        return false;
    };
    if canonical_mcp_tool_name(raw_title) != Some("sandbox_job") {
        return false;
    }
    input_preview
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned))
        .as_deref()
        == Some("status")
}

/// Return a short TUI display label for an ACP tool-call `title`.
pub(crate) fn display_tool_title(title: &str) -> &str {
    short_mcp_display_label(title)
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

pub(crate) fn compact_json_preview(val: &Value) -> String {
    compact_json_preview_bounded(val, 160, false)
}
