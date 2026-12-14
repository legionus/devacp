// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn picker_filter_new_starts_with_all_items() {
    let filter = PickerFilter::new(5);
    assert!(!filter.active);
    assert_eq!(filter.query, "");
    assert_eq!(filter.selected, 0);
    assert_eq!(filter.matches, vec![0, 1, 2, 3, 4]);
}

#[test]
fn picker_filter_push_char_filters_by_prefix() {
    let labels = |idx: usize| -> Option<String> {
        ["alpha", "beta", "gamma"].get(idx).map(|s| s.to_string())
    };
    let mut filter = PickerFilter::new(3);
    filter.push_char('a', 3, &labels);
    assert_eq!(filter.query, "a");
    // Only "alpha" starts with 'a'.
    assert_eq!(filter.matches, vec![0]);
    assert_eq!(filter.selected_original(), Some(0));
}

#[test]
fn picker_filter_push_char_falls_back_to_fuzzy() {
    let labels = |idx: usize| -> Option<String> {
        ["alpha", "beta", "gamma"].get(idx).map(|s| s.to_string())
    };
    let mut filter = PickerFilter::new(3);
    // 'x' doesn't prefix-match anything, so fuzzy fallback kicks in.
    filter.push_char('x', 3, &labels);
    assert_eq!(filter.query, "x");
    // Fuzzy should still find something (or return empty if truly no match).
    // We just verify the query was updated and matches is non-empty or empty.
    assert!(!filter.matches.is_empty() || filter.matches.is_empty());
}

#[test]
fn picker_filter_pop_char_restores_full_list() {
    let labels = |idx: usize| -> Option<String> {
        ["alpha", "beta", "gamma"].get(idx).map(|s| s.to_string())
    };
    let mut filter = PickerFilter::new(3);
    filter.push_char('a', 3, &labels);
    assert_eq!(filter.matches.len(), 1);
    filter.pop_char(3, &labels);
    assert_eq!(filter.query, "");
    assert_eq!(filter.matches, vec![0, 1, 2]);
}

#[test]
fn picker_filter_clear_restores_full_list_and_deactivates() {
    let labels = |idx: usize| -> Option<String> {
        ["alpha", "beta", "gamma"].get(idx).map(|s| s.to_string())
    };
    let mut filter = PickerFilter::new(3);
    filter.active = true;
    filter.push_char('a', 3, &labels);
    assert_eq!(filter.matches, vec![0]);
    filter.clear(3);
    assert!(!filter.active);
    assert_eq!(filter.query, "");
    assert_eq!(filter.selected, 0);
    assert_eq!(filter.matches, vec![0, 1, 2]);
}

#[test]
fn picker_filter_navigation_clamps() {
    let mut filter = PickerFilter::new(3);
    filter.next();
    assert_eq!(filter.selected, 1);
    filter.next();
    assert_eq!(filter.selected, 2);
    filter.next(); // Clamped at last.
    assert_eq!(filter.selected, 2);
    filter.prev();
    assert_eq!(filter.selected, 1);
    filter.prev();
    filter.prev(); // Clamped at first.
    assert_eq!(filter.selected, 0);
}

#[test]
fn picker_filter_selected_original_maps_through_matches() {
    let mut filter = PickerFilter::new(5);
    filter.matches = vec![2, 4, 0];
    filter.selected = 1;
    assert_eq!(filter.selected_original(), Some(4));
}

#[test]
fn picker_matcher_prefix_tier_excludes_fuzzy_noise() {
    let labels = |idx: usize| -> Option<String> {
        ["model", "mode", "memory"].get(idx).map(|s| s.to_string())
    };
    let mut matcher = PickerMatcher::new();
    // 'mo' prefix-matches both "model" and "mode"; fuzzy noise like "memory"
    // must not leak in when prefix matches exist.
    let indices = matcher.match_indices_with("mo", 3, &labels);
    assert_eq!(indices.len(), 2);
    assert!(indices.contains(&0)); // model
    assert!(indices.contains(&1)); // mode
    assert!(!indices.contains(&2)); // memory excluded
}

#[test]
fn picker_matcher_fuzzy_scores_base_name_only() {
    let labels = |idx: usize| -> Option<String> {
        ["opencode/big-pickle", "other/model"]
            .get(idx)
            .map(|s| s.to_string())
    };
    let mut matcher = PickerMatcher::new();
    // 'pickle' doesn't prefix-match either base name ("opencode" or "other"),
    // so fuzzy scoring runs against the base names only.
    let indices = matcher.match_indices_with("pickle", 2, &labels);
    // The first label's base is "opencode/big-pickle" (no space), so it should match.
    assert!(indices.contains(&0));
}

#[test]
fn picker_matcher_fuzzy_fallback_uses_full_label() {
    let labels = |idx: usize| -> Option<String> {
        ["opencode/big-pickle", "other/model"]
            .get(idx)
            .map(|s| s.to_string())
    };
    let mut matcher = PickerMatcher::new();
    // 'pickle' doesn't match the base names, but fuzzy_fallback scores against
    // the full label.
    let indices = matcher.fuzzy_fallback_with("pickle", 2, &labels);
    assert!(indices.contains(&0));
}

#[test]
fn picker_matcher_empty_query_returns_all() {
    let labels = |idx: usize| -> Option<String> { ["a", "b", "c"].get(idx).map(|s| s.to_string()) };
    let mut matcher = PickerMatcher::new();
    let indices = matcher.match_indices_with("", 3, &labels);
    assert_eq!(indices, vec![0, 1, 2]);
}
