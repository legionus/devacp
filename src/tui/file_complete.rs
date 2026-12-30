// SPDX-License-Identifier: GPL-2.0-or-later

//! `@path` file autocomplete for chat input.
//!
//! When the user types `@<query>` in a prompt word, a popup offers fuzzy-matched
//! repository-relative file paths (respecting `.gitignore` via `ignore::WalkBuilder`
//! and never descending into `.git/`). Tab/Enter replaces the active `@token`.

use ignore::WalkBuilder;
use nucleo_matcher::{Config, Matcher, Utf32Str, Utf32String};
use std::path::{Path, PathBuf};

/// Maximum number of visible file suggestion rows in the floating popup.
pub(crate) const MAX_FILE_POPUP_ROWS: usize = 8;

/// Maximum number of repository files indexed in memory for `@path` matching.
pub(crate) const MAX_INDEXED_FILES: usize = 8_000;

/// Inspect `input` at `cursor_chars` for an active `@<query>` word token.
///
/// Returns `(token_start_chars, token_end_chars, query)` where `token_start_chars`
/// points at `'@'`, `token_end_chars` is the end of the word, and `query` is the
/// substring between `'@'` and the cursor. Returns `None` when `/` command
/// completion owns the input or when `@` is in the middle of a word (such as
/// an email address).
pub(crate) fn active_at_token(input: &str, cursor_chars: usize) -> Option<(usize, usize, String)> {
    if crate::tui::slash_complete::popup_active(input, cursor_chars) {
        return None;
    }
    let chars: Vec<char> = input.chars().collect();
    let cursor = cursor_chars.min(chars.len());
    let mut start = cursor;
    while let Some(prev) = start.checked_sub(1)
        && chars.get(prev).is_some_and(|c| !c.is_whitespace())
    {
        start = prev;
    }
    if start >= cursor || chars.get(start) != Some(&'@') {
        return None;
    }
    let mut token_end = cursor;
    while chars.get(token_end).is_some_and(|c| !c.is_whitespace()) {
        token_end += 1;
    }
    let query: String = chars
        .get(start + 1..cursor)
        .unwrap_or_default()
        .iter()
        .collect();
    Some((start, token_end, query))
}

/// Collect up to `max_files` `.gitignore`-filtered repository file paths relative
/// to `repo_root`, excluding `.git/` internals.
pub(crate) fn collect_repo_files(repo_root: &Path, max_files: usize) -> Vec<String> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(repo_root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        if norm.is_empty()
            || norm
                .chars()
                .any(|c| c.is_control() || crate::sanitize::is_stripped_control_or_bidi(c))
        {
            continue;
        }
        files.push(norm);
        if files.len() >= max_files {
            break;
        }
    }
    files.sort();
    files
}

/// Pre-converted repository path ready for repeated fuzzy matching without
/// re-decoding UTF-8 into UTF-32 on every keystroke.
pub(crate) struct IndexedFile {
    path: String,
    utf32: Utf32String,
}

/// Result delivered by the background `FileMatcher` indexing task.
pub(crate) struct FileIndexResult {
    pub(crate) root: PathBuf,
    pub(crate) generation: u64,
    pub(crate) files: Vec<IndexedFile>,
}

/// Collect up to `max_files` repository paths and precompute their `Utf32String` forms.
pub(crate) fn build_indexed_files(repo_root: &Path, max_files: usize) -> Vec<IndexedFile> {
    collect_repo_files(repo_root, max_files)
        .into_iter()
        .map(|path| {
            let utf32 = Utf32String::from(path.as_str());
            IndexedFile { path, utf32 }
        })
        .collect()
}

/// Fuzzy matcher over lazily indexed repository file paths.
pub(crate) struct FileMatcher {
    loaded_root: Option<PathBuf>,
    loading_root: Option<PathBuf>,
    generation: u64,
    files: Vec<IndexedFile>,
    matcher: Matcher,
    needle_buf: Vec<char>,
}

impl FileMatcher {
    pub(crate) fn new() -> Self {
        Self {
            loaded_root: None,
            loading_root: None,
            generation: 0,
            files: Vec::new(),
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            needle_buf: Vec::new(),
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.loaded_root = None;
        self.loading_root = None;
        self.files.clear();
    }

    pub(crate) fn ensure_loaded(&mut self, repo_root: &Path) {
        if self.loaded_root.as_deref() == Some(repo_root) {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.loading_root = None;
        self.files = build_indexed_files(repo_root, MAX_INDEXED_FILES);
        self.loaded_root = Some(repo_root.to_path_buf());
    }

    pub(crate) fn begin_async_load(&mut self, repo_root: &Path) -> Option<(PathBuf, u64)> {
        if self.loaded_root.as_deref() == Some(repo_root)
            || self.loading_root.as_deref() == Some(repo_root)
        {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.loaded_root = None;
        self.files.clear();
        let root = repo_root.to_path_buf();
        self.loading_root = Some(root.clone());
        Some((root, self.generation))
    }

    pub(crate) fn apply_loaded(&mut self, result: FileIndexResult) -> bool {
        if result.generation != self.generation
            || self.loading_root.as_deref() != Some(result.root.as_path())
        {
            return false;
        }
        self.loading_root = None;
        self.loaded_root = Some(result.root);
        self.files = result.files;
        true
    }

    pub(crate) fn match_indices(&mut self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return (0..self.files.len().min(32)).collect();
        }
        let needle_str = Utf32Str::new(query, &mut self.needle_buf);
        let mut scored: Vec<(u16, usize)> = Vec::new();
        for (idx, entry) in self.files.iter().enumerate() {
            if let Some(score) = self.matcher.fuzzy_match(entry.utf32.slice(..), needle_str) {
                scored.push((score, idx));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.truncate(64);
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    pub(crate) fn path(&self, idx: usize) -> Option<&str> {
        self.files.get(idx).map(|f| f.path.as_str())
    }
}

impl Default for FileMatcher {
    fn default() -> Self {
        Self::new()
    }
}

/// Live `@path` autocomplete popup state attached to `AppState`.
#[derive(Debug, Clone)]
pub(crate) struct FileCompleteState {
    pub token_start: usize,
    pub token_end: usize,
    pub selected: usize,
    pub matches: Vec<usize>,
}

#[cfg(test)]
#[path = "../../tests/unit/tui_file_complete.rs"]
mod tests;
