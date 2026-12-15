// SPDX-License-Identifier: GPL-2.0-or-later

// Approved exception per AGENTS.md §9: maintainer explicitly allowed
// `#![allow(dead_code)]` temporarily until TUI wiring lands (TODO.md section 4);
// `record_tui_observation` and `update_config` are currently only used in tests.
#![allow(dead_code)]

use crate::util::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

pub const LOOP_WARN_PREFIX: &str = "Note (loop guard):";
pub const LOOP_ERROR_PREFIX: &str = "Loop detected:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopGuardMode {
    Off,
    #[default]
    Warn,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopGuardConfig {
    pub mode: LoopGuardMode,
    /// Sliding window capacity of recent read-only calls.
    pub window_size: usize,
    /// Return a soft warning header on the N-th identical (in, out) call in the window.
    pub mcp_warn_after: usize,
    /// Return `isError: true` without payload on the N-th identical (in, out) call.
    pub mcp_error_after: usize,
    /// Trigger TUI divider warning / auto-cancel on the N-th repeat in the window.
    pub tui_trigger_after: usize,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        Self {
            mode: LoopGuardMode::Warn,
            window_size: 16,
            mcp_warn_after: 2,
            mcp_error_after: 3,
            tui_trigger_after: 5,
        }
    }
}

impl LoopGuardConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.mode == LoopGuardMode::Off {
            return Ok(());
        }
        if self.window_size == 0 {
            anyhow::bail!("loop_guard.window_size must be >= 1 when loop_guard is enabled");
        }
        if self.mcp_warn_after < 2 {
            anyhow::bail!("loop_guard.mcp_warn_after must be >= 2");
        }
        if self.mcp_error_after < self.mcp_warn_after {
            anyhow::bail!("loop_guard.mcp_error_after must be >= loop_guard.mcp_warn_after");
        }
        if self.tui_trigger_after < self.mcp_error_after {
            anyhow::bail!("loop_guard.tui_trigger_after must be >= loop_guard.mcp_error_after");
        }
        if self.window_size < self.tui_trigger_after {
            anyhow::bail!("loop_guard.window_size must be >= loop_guard.tui_trigger_after");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopVerdict {
    Allow,
    /// `count` is the total occurrences including this call (e.g. 2),
    /// `ago` is how many calls back the previous matching call occurred.
    Warn { count: usize, ago: usize },
    /// `count` is the total occurrences including this call (e.g. 3+).
    Block { count: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallFingerprint {
    in_hash: String,
    out_hash: String,
}

#[derive(Debug, Clone)]
pub struct ReadOnlyLoopTracker {
    cfg: LoopGuardConfig,
    recent: VecDeque<CallFingerprint>,
}

impl ReadOnlyLoopTracker {
    pub fn new(cfg: LoopGuardConfig) -> Self {
        Self {
            cfg,
            recent: VecDeque::new(),
        }
    }

    pub fn update_config(&mut self, cfg: LoopGuardConfig) {
        self.cfg = cfg;
        self.trim_to_window();
    }

    pub fn reset(&mut self) {
        self.recent.clear();
    }

    /// Record a completed read-only tool call with its raw output.
    /// Returns `(verdict, occurrences_in_window)`.
    pub fn record_read_only(
        &mut self,
        tool_name: &str,
        args: &Value,
        raw_output: &str,
    ) -> (LoopVerdict, usize) {
        if self.cfg.mode == LoopGuardMode::Off || self.cfg.window_size == 0 {
            return (LoopVerdict::Allow, 1);
        }

        let in_hash = fingerprint_input(tool_name, args);
        let out_hash = sha256_hex(raw_output.as_bytes());
        let fp = CallFingerprint { in_hash, out_hash };

        let mut prior_count = 0usize;
        let mut last_idx = None;
        for (idx, prev) in self.recent.iter().enumerate() {
            if *prev == fp {
                prior_count += 1;
                last_idx = Some(idx);
            }
        }
        let total = prior_count + 1;
        let ago = last_idx.map_or(0, |idx| self.recent.len() - idx);

        self.push_entry(fp);

        let verdict = if total >= self.cfg.mcp_error_after {
            LoopVerdict::Block { count: total }
        } else if total >= self.cfg.mcp_warn_after {
            LoopVerdict::Warn { count: total, ago }
        } else {
            LoopVerdict::Allow
        };
        (verdict, total)
    }

    /// TUI helper: when a call includes a loop-guard warning banner or failed
    /// with `Loop detected:...`, match by `in_hash` against the most recent
    /// entry in the window with the same `in_hash` so repeated warned/blocked
    /// calls continue increasing the count.
    pub fn record_tui_observation(
        &mut self,
        tool_name: &str,
        args: &Value,
        output_preview: &str,
    ) -> usize {
        if self.cfg.mode == LoopGuardMode::Off || self.cfg.window_size == 0 {
            return 1;
        }
        let in_hash = fingerprint_input(tool_name, args);
        let trimmed = output_preview.trim_start();
        let is_loop_warn = trimmed.starts_with(LOOP_WARN_PREFIX);
        let is_loop_err = trimmed.starts_with(LOOP_ERROR_PREFIX);
        if is_loop_warn || is_loop_err {
            let out_hash = self
                .recent
                .iter()
                .rev()
                .find(|e| e.in_hash == in_hash)
                .map(|e| e.out_hash.clone())
                // Group consecutive loop-error strings together even if the
                // original raw-output entry was already evicted from the window.
                .or_else(|| is_loop_err.then(|| LOOP_ERROR_PREFIX.to_string()));
            if let Some(out_hash) = out_hash {
                let fp = CallFingerprint { in_hash, out_hash };
                let count = self.recent.iter().filter(|e| **e == fp).count() + 1;
                self.push_entry(fp);
                return count;
            }
        }
        let (_, count) = self.record_read_only(tool_name, args, output_preview);
        count
    }

    fn push_entry(&mut self, fp: CallFingerprint) {
        self.recent.push_back(fp);
        self.trim_to_window();
    }

    fn trim_to_window(&mut self) {
        while self.recent.len() > self.cfg.window_size {
            self.recent.pop_front();
        }
    }
}

pub fn fingerprint_input(tool_name: &str, args: &Value) -> String {
    let canonical = canonicalize_json(args);
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    sha256_hex(format!("{tool_name}\0{serialized}").as_bytes())
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Returns `true` for read-only repository/session/memory tools tracked by the
/// loop guard. Excludes `sandbox_job_status` because agents legitimately poll it
/// with identical `job_id` arguments.
pub fn is_tracked_read_only_tool(name: &str) -> bool {
    matches!(
        name,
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

/// Returns `true` for state-mutating tools whose execution invalidates the
/// read-only loop window. Excludes `sandbox_job_status`.
pub fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "repo_write_file"
            | "repo_edit"
            | "repo_apply_patch"
            | "sandbox_exec"
            | "sandbox_job_cancel"
            | "repo_memory_save"
            | "repo_memory_delete"
    )
}

#[cfg(test)]
#[path = "../tests/unit/loop_guard.rs"]
mod tests;
