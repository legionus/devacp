// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use serde_json::json;

fn cfg() -> LoopGuardConfig {
    LoopGuardConfig::default()
}

#[test]
fn allows_distinct_or_first_calls() {
    let mut tracker = ReadOnlyLoopTracker::new(cfg());

    let (verdict, count) =
        tracker.record_read_only("repo_search", &json!({"query": "foo"}), "out1");
    assert_eq!(verdict, LoopVerdict::Allow);
    assert_eq!(count, 1);

    let (verdict, count) =
        tracker.record_read_only("repo_search", &json!({"query": "bar"}), "out2");
    assert_eq!(verdict, LoopVerdict::Allow);
    assert_eq!(count, 1);

    let (verdict, count) = tracker.record_read_only("repo_tree", &json!({}), "out3");
    assert_eq!(verdict, LoopVerdict::Allow);
    assert_eq!(count, 1);
}

#[test]
fn period_one_and_period_two_cycles_warn_then_block() {
    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    let args = json!({"path": "src/main.rs"});

    let (verdict, count) = tracker.record_read_only("repo_read_context", &args, "same");
    assert_eq!(verdict, LoopVerdict::Allow);
    assert_eq!(count, 1);

    let (verdict, count) = tracker.record_read_only("repo_read_context", &args, "same");
    assert_eq!(verdict, LoopVerdict::Warn { count: 2, ago: 1 });
    assert_eq!(count, 2);

    let (verdict, count) = tracker.record_read_only("repo_read_context", &args, "same");
    assert_eq!(verdict, LoopVerdict::Block { count: 3 });
    assert_eq!(count, 3);

    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    let a = json!({"query": "a"});
    let b = json!({"query": "b"});

    let (verdict, _) = tracker.record_read_only("repo_search", &a, "oa");
    assert_eq!(verdict, LoopVerdict::Allow);
    let (verdict, _) = tracker.record_read_only("repo_search", &b, "ob");
    assert_eq!(verdict, LoopVerdict::Allow);

    let (verdict, _) = tracker.record_read_only("repo_search", &a, "oa");
    assert_eq!(verdict, LoopVerdict::Warn { count: 2, ago: 2 });
    let (verdict, _) = tracker.record_read_only("repo_search", &b, "ob");
    assert_eq!(verdict, LoopVerdict::Warn { count: 2, ago: 2 });

    let (verdict, _) = tracker.record_read_only("repo_search", &a, "oa");
    assert_eq!(verdict, LoopVerdict::Block { count: 3 });
    let (verdict, _) = tracker.record_read_only("repo_search", &b, "ob");
    assert_eq!(verdict, LoopVerdict::Block { count: 3 });
}

#[test]
fn output_change_resets_duplicate_streak() {
    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    let args = json!({"path": "src/lib.rs"});

    let (verdict, _) = tracker.record_read_only("repo_read_context", &args, "out1");
    assert_eq!(verdict, LoopVerdict::Allow);
    let (verdict, _) = tracker.record_read_only("repo_read_context", &args, "out1");
    assert_eq!(verdict, LoopVerdict::Warn { count: 2, ago: 1 });

    // Simulate an external file edit: raw output changed.
    let (verdict, _) = tracker.record_read_only("repo_read_context", &args, "out2");
    assert_eq!(verdict, LoopVerdict::Allow);
}

#[test]
fn json_key_order_is_canonicalized() {
    let a = fingerprint_input("repo_search", &json!({"a": 1, "b": 2}));
    let b = fingerprint_input("repo_search", &json!({"b": 2, "a": 1}));
    assert_eq!(a, b);

    let nested_a = fingerprint_input(
        "repo_tree",
        &json!({"path": "src", "glob": "*.rs", "opts": {"x": 1, "y": 2}}),
    );
    let nested_b = fingerprint_input(
        "repo_tree",
        &json!({"opts": {"y": 2, "x": 1}, "glob": "*.rs", "path": "src"}),
    );
    assert_eq!(nested_a, nested_b);

    let other_tool = fingerprint_input("repo_overview", &json!({"a": 1, "b": 2}));
    assert_ne!(a, other_tool);
}

#[test]
fn reset_clears_window() {
    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    let args = json!({"query": "x"});

    tracker.record_read_only("repo_search", &args, "out");
    tracker.record_read_only("repo_search", &args, "out");
    tracker.reset();

    let (verdict, count) = tracker.record_read_only("repo_search", &args, "out");
    assert_eq!(verdict, LoopVerdict::Allow);
    assert_eq!(count, 1);
}

#[test]
fn window_eviction_drops_old_calls() {
    let mut cfg = cfg();
    cfg.window_size = 2;
    let mut tracker = ReadOnlyLoopTracker::new(cfg);
    let args = json!({"query": "x"});

    tracker.record_read_only("repo_search", &args, "out");
    tracker.record_read_only("repo_other", &json!({}), "other");
    // Window holds 2 entries, so the original call is still present at ago == 2;
    // pushing this repeat evicts the oldest copy before recording the new one.
    let (verdict, count) = tracker.record_read_only("repo_search", &args, "out");
    assert_eq!(count, 2);
    assert_eq!(verdict, LoopVerdict::Warn { count: 2, ago: 2 });

    // Push two distinct calls so the original entry leaves the window; streak restarts.
    tracker.record_read_only("repo_other", &json!({}), "other2");
    tracker.record_read_only("repo_other", &json!({}), "other3");
    let (verdict, count) = tracker.record_read_only("repo_search", &args, "out");
    assert_eq!(count, 1);
    assert_eq!(verdict, LoopVerdict::Allow);
}

#[test]
fn tui_observation_counts_mcp_loop_warn_and_error_strings() {
    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    let args = json!({"path": "src/main.rs"});

    // Full real MCP -> TUI cycle:
    // 1) Raw output
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, "content"),
        1
    );
    // 2) Soft warning prepended by MCP on 2nd identical call
    let warn = format!("{LOOP_WARN_PREFIX} identical call #2\n\ncontent");
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &warn),
        2
    );
    // 3..5) MCP blocks with incrementing count strings
    let err3 = format!("{LOOP_ERROR_PREFIX} 'repo_read_context' was called 3 times ...");
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &err3),
        3
    );
    let err4 = format!("{LOOP_ERROR_PREFIX} 'repo_read_context' was called 4 times ...");
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &err4),
        4
    );
    let err5 = format!("{LOOP_ERROR_PREFIX} 'repo_read_context' was called 5 times ...");
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &err5),
        5
    );

    // A fresh (non-error) observation with different output is not a repeat.
    let count =
        tracker.record_tui_observation("repo_read_context", &json!({"path": "other.rs"}), "fresh");
    assert_eq!(count, 1);

    // Consecutive MCP error strings still group even without an earlier raw entry.
    tracker.reset();
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &err3),
        1
    );
    assert_eq!(
        tracker.record_tui_observation("repo_read_context", &args, &err4),
        2
    );
}

#[test]
fn off_mode_disables_tracking_and_update_config_trims_window() {
    let mut off_cfg = cfg();
    off_cfg.mode = LoopGuardMode::Off;
    let mut off_tracker = ReadOnlyLoopTracker::new(off_cfg);
    let args = json!({"query": "x"});

    for _ in 0..4 {
        assert_eq!(
            off_tracker.record_read_only("repo_search", &args, "out"),
            (LoopVerdict::Allow, 1)
        );
        assert_eq!(
            off_tracker.record_tui_observation("repo_search", &args, "out"),
            1
        );
    }

    let mut tracker = ReadOnlyLoopTracker::new(cfg());
    tracker.record_read_only("repo_search", &args, "out");
    tracker.record_read_only("repo_search", &json!({"query": "other1"}), "o1");
    tracker.record_read_only("repo_search", &json!({"query": "other2"}), "o2");

    // Shrinking the window drops the oldest matching entry.
    let mut small = cfg();
    small.window_size = 2;
    tracker.update_config(small);
    assert_eq!(
        tracker.record_read_only("repo_search", &args, "out"),
        (LoopVerdict::Allow, 1)
    );
}

#[test]
fn classifies_read_only_mutating_and_excluded_polling_tools() {
    use crate::mcp::tools::{McpCallEffect, classify_mcp_call};

    let read_only = [
        ("repo_inspect", json!({"op": "overview"})),
        ("repo_inspect", json!({"op": "tree"})),
        ("repo_inspect", json!({"op": "related", "path": "a.rs"})),
        ("repo_search", json!({"query": "x"})),
        ("repo_symbols", json!({"path": "a.rs"})),
        ("repo_read", json!({"items": [{"path": "a.rs"}]})),
        ("repo_git", json!({"op": "status"})),
        ("repo_git", json!({"op": "diff"})),
        ("repo_git", json!({"op": "show"})),
        ("repo_git", json!({"op": "log"})),
        ("session", json!({"op": "search"})),
        ("session", json!({"op": "read", "session_id": "s1"})),
        ("memory", json!({"op": "list"})),
        ("memory", json!({"op": "search"})),
        ("memory", json!({"op": "get", "key": "k"})),
        ("skill", json!({})),
        ("sandbox_job", json!({"op": "info"})),
        ("sandbox_job", json!({"op": "output", "id": "j1"})),
    ];
    let mutating = [
        ("repo_edit", json!({"op": "edit", "path": "a.rs"})),
        ("repo_edit", json!({"op": "write", "path": "a.rs"})),
        ("git_commit", json!({"message": "msg"})),
        ("sandbox_exec", json!({"run_as": "user", "argv": ["true"]})),
        ("sandbox_job", json!({"op": "cancel", "id": "j1"})),
        ("memory", json!({"op": "save", "key": "k", "content": "c"})),
        ("memory", json!({"op": "delete", "key": "k"})),
    ];

    for (name, args) in read_only {
        assert_eq!(
            classify_mcp_call(name, &args),
            McpCallEffect::ReadOnly,
            "{name} {args} should be read-only"
        );
    }
    for (name, args) in mutating {
        assert_eq!(
            classify_mcp_call(name, &args),
            McpCallEffect::Mutating,
            "{name} {args} should be mutating"
        );
    }

    // Long-poll job status call must neither be tracked nor reset the window.
    assert_eq!(
        classify_mcp_call("sandbox_job", &json!({"op": "status", "id": "j1"})),
        McpCallEffect::Poll
    );
}

#[test]
fn config_validation_rejects_invalid_thresholds() {
    assert!(cfg().validate().is_ok());

    let mut bad = cfg();
    bad.window_size = 0;
    assert!(bad.validate().is_err());

    let mut bad = cfg();
    bad.mcp_warn_after = 1;
    assert!(bad.validate().is_err());

    let mut bad = cfg();
    bad.mcp_error_after = 1;
    assert!(bad.validate().is_err());

    let mut bad = cfg();
    bad.tui_trigger_after = 2;
    assert!(bad.validate().is_err());

    let mut bad = cfg();
    bad.window_size = 4;
    bad.tui_trigger_after = 5;
    assert!(bad.validate().is_err());

    let mut off = cfg();
    off.mode = LoopGuardMode::Off;
    off.window_size = 0;
    assert!(off.validate().is_ok());
}
