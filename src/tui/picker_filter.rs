// SPDX-License-Identifier: GPL-2.0-or-later

//! Fuzzy filtering for list-picker modals (mode/model/agent/sandbox/refs/folder).
//!
//! Pressing `/` inside a picker opens an inline filter query; typed characters
//! narrow the visible rows with the same two-tier fuzzy strategy as the
//! slash-command popup (strict prefix first, then fuzzy on the base name, then
//! a full-name fallback). Up/Down navigate the filtered list and Enter applies
//! the highlighted row's original index.

use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::borrow::Cow;

/// Live filter state of an open list picker. `matches` maps visible (filtered)
/// rows to their original index in the picker's full list; `selected` indexes
/// into `matches`. Mirrors [`crate::tui::slash_complete::SlashCompleteState`].
#[derive(Debug, Clone)]
pub(crate) struct PickerFilter {
    /// Whether `/` has been pressed: typed characters go to the query instead
    /// of acting as picker shortcuts.
    pub active: bool,
    /// Current filter query (empty until a character is typed in filter mode).
    pub query: String,
    /// Index into `matches` of the highlighted row.
    pub selected: usize,
    /// Original indices of visible rows, best match first.
    pub matches: Vec<usize>,
}

impl PickerFilter {
    /// Fresh filter over a list of `total` items with no query: every item is
    /// visible in its original order.
    pub(crate) fn new(total: usize) -> Self {
        Self {
            active: false,
            query: String::new(),
            selected: 0,
            matches: (0..total).collect(),
        }
    }

    /// The original index of the highlighted row, if any.
    pub(crate) fn selected_original(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    /// Move the highlight down within the filtered list (clamped).
    pub(crate) fn next(&mut self) {
        if !self.matches.is_empty() {
            self.selected = (self.selected + 1).min(self.matches.len() - 1);
        }
    }

    /// Move the highlight up within the filtered list (clamped).
    pub(crate) fn prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Append a typed character to the query and re-filter. `label_at` yields
    /// the label of each row in the picker's full list (original order).
    pub(crate) fn push_char(
        &mut self,
        c: char,
        total: usize,
        label_at: &dyn Fn(usize) -> Option<String>,
    ) {
        self.query.push(c);
        self.refilter(total, label_at);
        // Keep the highlight on the first match after a query change.
        self.selected = 0;
    }

    /// Remove the last query character and re-filter (no-op when empty).
    pub(crate) fn pop_char(&mut self, total: usize, label_at: &dyn Fn(usize) -> Option<String>) {
        if self.query.pop().is_none() {
            return;
        }
        self.refilter(total, label_at);
        self.selected = 0;
    }

    /// Leave filter mode and restore the full unfiltered list. `total` is the
    /// picker's full row count (the current `matches` may be filtered).
    pub(crate) fn clear(&mut self, total: usize) {
        self.active = false;
        self.query.clear();
        self.selected = 0;
        self.matches = (0..total).collect();
    }

    fn refilter(&mut self, total: usize, label_at: &dyn Fn(usize) -> Option<String>) {
        let mut matcher = PickerMatcher::new();
        self.matches = matcher.match_indices_with(&self.query, total, label_at);
        if self.matches.is_empty() && !self.query.is_empty() {
            self.matches = matcher.fuzzy_fallback_with(&self.query, total, label_at);
        }
    }
}

/// Fuzzy matcher over a picker's row labels. Stateless per query (the caller
/// supplies the row count and a label accessor), so it can be created on demand
/// while a picker is open. Uses the same two-tier strategy as
/// [`crate::tui::slash_complete::SlashMatcher`]: strict prefix matches win
/// outright, otherwise fuzzy scoring against the base name (text before any
/// space), with an optional full-label fallback.
pub(crate) struct PickerMatcher {
    matcher: Matcher,
    needle_buf: Vec<char>,
    haystack_buf: Vec<char>,
}

impl PickerMatcher {
    pub(crate) fn new() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            needle_buf: Vec::new(),
            haystack_buf: Vec::new(),
        }
    }

    /// Match `query` against the labels of a list of `total` items. An empty
    /// query returns all indices in original order; when any label starts with
    /// the query, *only* those prefix matches are returned (fuzzy noise is
    /// deliberately excluded). Otherwise fuzzy-score against each label's base
    /// name (text before the first space), best score first.
    pub(crate) fn match_indices_with(
        &mut self,
        query: &str,
        total: usize,
        label_at: &dyn Fn(usize) -> Option<String>,
    ) -> Vec<usize> {
        if query.is_empty() {
            return (0..total).collect();
        }
        let prefix: Vec<usize> = (0..total)
            .filter(|&idx| {
                label_at(idx).is_some_and(|l| l.to_lowercase().starts_with(&query.to_lowercase()))
            })
            .collect();
        if !prefix.is_empty() {
            return prefix;
        }
        self.fuzzy_score(query, total, false, label_at)
    }

    /// Fuzzy fallback for queries that produced no matches at all: score the
    /// query against the *full* label so e.g. `pickle` can still find a row
    /// whose base name does not contain it.
    pub(crate) fn fuzzy_fallback_with(
        &mut self,
        query: &str,
        total: usize,
        label_at: &dyn Fn(usize) -> Option<String>,
    ) -> Vec<usize> {
        self.fuzzy_score(query, total, true, label_at)
    }

    fn fuzzy_score(
        &mut self,
        query: &str,
        total: usize,
        full_label: bool,
        label_at: &dyn Fn(usize) -> Option<String>,
    ) -> Vec<usize> {
        let needle_str = Utf32Str::new(query, &mut self.needle_buf);
        let mut scored: Vec<(u16, usize)> = Vec::new();
        for idx in 0..total {
            let Some(label) = label_at(idx) else { continue };
            let haystack_src = if full_label {
                Cow::Owned(label)
            } else {
                Cow::Owned(label.split(' ').next().unwrap_or(&label).to_string())
            };
            let haystack = Utf32Str::new(&haystack_src, &mut self.haystack_buf);
            if let Some(score) = self.matcher.fuzzy_match(haystack, needle_str) {
                scored.push((score, idx));
            }
        }
        // Higher score first; stable tie-break by original order.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }
}

impl Default for PickerMatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_picker_filter.rs"]
mod tests;
