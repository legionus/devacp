// SPDX-License-Identifier: GPL-2.0-or-later

//! Per-item rendered-line cache for the virtualized transcript view.
//!
//! The transcript renderer walks `AppState::items` and produces one
//! `Vec<Line>` block per item. Only the visible window of lines is
//! handed to ratatui; blocks outside the viewport are never re-rendered
//! until their item or a render-affecting setting changes.

use crate::config::MessageFormat;
use crate::keybindings::BindContext;
use crate::theme::Theme;
use ratatui::style::Color;
use ratatui::text::Line;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Cached slot classification for collapsible read-only tool call runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolGroupSlot {
    Normal,
    GroupHeader {
        count: usize,
        reads: usize,
        searches: usize,
        other: usize,
    },
    FoldedMember,
}

/// Upper bound on cached per-item blocks, so the cache cannot double the
/// memory footprint of very long transcripts.
pub(crate) const MAX_CACHED_BLOCKS: usize = 512;
/// Upper bound on total rendered lines retained across all cached blocks.
pub(crate) const MAX_CACHED_LINES: usize = 16_384;

/// Render-affecting settings that invalidate the whole cache when changed.
#[derive(PartialEq)]
struct CacheKey {
    width: usize,
    show_thoughts: bool,
    message_format: MessageFormat,
    edit_preview_lines: usize,
    search_preview_lines: usize,
    theme: Theme,
}

/// One cached rendered block for a single `ChatItem`.
pub(crate) struct CachedBlock {
    /// Rendered lines of the item body.
    pub lines: Vec<Line<'static>>,
    /// Inclusive start of the selectable message body inside `lines`
    /// (used to apply the selection highlight without mutating the cache).
    pub msg_start: usize,
    /// Exclusive end of the selectable message body inside `lines`.
    pub msg_end: usize,
}

pub(crate) struct TranscriptRenderCache {
    key: Option<CacheKey>,
    /// Cached blocks aligned with `AppState::items` by index.
    blocks: Vec<Option<CachedBlock>>,
    /// Number of `Some` entries currently stored in `blocks`.
    cached_len: usize,
    /// Total rendered lines across all `Some` entries currently in `blocks`.
    cached_lines: usize,
    /// Per-item rendered line counts. Survives block eviction so the
    /// renderer can compute `total_lines` and selection ranges without
    /// re-rendering; `None` means the count is unknown (stale or evicted).
    counts: Vec<Option<usize>>,
    /// Cached collapsible tool group slots keyed by `collapse_tools`.
    tool_group_slots: Option<(bool, Vec<ToolGroupSlot>)>,
}

impl TranscriptRenderCache {
    pub(crate) fn new() -> Self {
        Self {
            key: None,
            blocks: Vec::new(),
            cached_len: 0,
            cached_lines: 0,
            counts: Vec::new(),
            tool_group_slots: None,
        }
    }

    /// Drop every cached block. Called when render-affecting settings
    /// change or when `items` is replaced wholesale.
    pub(crate) fn invalidate_all(&mut self) {
        self.key = None;
        self.blocks.clear();
        self.cached_len = 0;
        self.cached_lines = 0;
        self.counts.clear();
        self.tool_group_slots = None;
    }

    /// Reset the cache if render-affecting settings changed since the last
    /// draw. Returns whether the cache was reset.
    pub(crate) fn sync_key(
        &mut self,
        width: usize,
        show_thoughts: bool,
        message_format: MessageFormat,
        edit_preview_lines: usize,
        search_preview_lines: usize,
        theme: &Theme,
    ) -> bool {
        let key = CacheKey {
            width,
            show_thoughts,
            message_format,
            edit_preview_lines,
            search_preview_lines,
            theme: theme.clone(),
        };
        if self.key.as_ref() == Some(&key) {
            return false;
        }
        self.invalidate_all();
        self.key = Some(key);
        true
    }

    /// Ensure the block and count lists have a slot for every current item,
    /// preserving already-cached blocks. Shrinks (after removals) drop
    /// trailing slots.
    pub(crate) fn sync_len(&mut self, items_len: usize) {
        if self.blocks.len() != items_len {
            self.tool_group_slots = None;
        }
        if self.blocks.len() > items_len {
            let mut dropped_blocks = 0usize;
            let mut dropped_lines = 0usize;
            for b in self.blocks.iter().skip(items_len).flatten() {
                dropped_blocks += 1;
                dropped_lines = dropped_lines.saturating_add(b.lines.len());
            }
            self.cached_len = self.cached_len.saturating_sub(dropped_blocks);
            self.cached_lines = self.cached_lines.saturating_sub(dropped_lines);
            self.blocks.truncate(items_len);
            self.counts.truncate(items_len);
        } else {
            self.blocks.resize_with(items_len, || None);
            self.counts.resize_with(items_len, || None);
        }
    }

    /// Store a freshly rendered block for item `idx`.
    pub(crate) fn store(&mut self, idx: usize, block: CachedBlock) {
        let Some(slot) = self.blocks.get_mut(idx) else {
            return;
        };
        let n_lines = block.lines.len();
        if let Some(prev) = slot.replace(block) {
            self.cached_lines = self.cached_lines.saturating_sub(prev.lines.len());
        } else {
            self.cached_len += 1;
        }
        self.cached_lines = self.cached_lines.saturating_add(n_lines);
        if let Some(count_slot) = self.counts.get_mut(idx) {
            *count_slot = Some(n_lines);
        }
        // Enforce both block and total-line caps by evicting the cached block
        // farthest from `idx`, always retaining the newly stored block.
        while self.cached_len > MAX_CACHED_BLOCKS
            || (self.cached_len > 1 && self.cached_lines > MAX_CACHED_LINES)
        {
            let first = self
                .blocks
                .get(..idx)
                .and_then(|s| s.iter().position(Option::is_some));
            let last = self
                .blocks
                .get(idx + 1..)
                .and_then(|s| s.iter().rposition(Option::is_some))
                .map(|rel| idx + 1 + rel);
            let evict_pos = match (first, last) {
                (Some(f), Some(l)) => {
                    if idx - f >= l - idx {
                        f
                    } else {
                        l
                    }
                }
                (Some(f), None) => f,
                (None, Some(l)) => l,
                (None, None) => break,
            };
            if let Some(evict_slot) = self.blocks.get_mut(evict_pos)
                && let Some(evicted) = evict_slot.take()
            {
                self.cached_len = self.cached_len.saturating_sub(1);
                self.cached_lines = self.cached_lines.saturating_sub(evicted.lines.len());
            } else {
                break;
            }
        }
    }

    /// Borrow the cached block for item `idx`, if present.
    pub(crate) fn get(&self, idx: usize) -> Option<&CachedBlock> {
        self.blocks.get(idx)?.as_ref()
    }

    /// Known rendered line count for item `idx`, or `None` when unknown.
    pub(crate) fn count(&self, idx: usize) -> Option<usize> {
        self.counts.get(idx).copied().flatten()
    }

    /// Mark the block at `idx` as needing a re-render (in-place mutation of
    /// that item). The line count becomes unknown until it is re-stored.
    pub(crate) fn invalidate_item(&mut self, idx: usize) {
        if let Some(slot) = self.blocks.get_mut(idx)
            && let Some(prev) = slot.take()
        {
            self.cached_len = self.cached_len.saturating_sub(1);
            self.cached_lines = self.cached_lines.saturating_sub(prev.lines.len());
        }
        if let Some(count_slot) = self.counts.get_mut(idx) {
            *count_slot = None;
        }
        self.tool_group_slots = None;
    }

    /// Return cached tool group slot for `idx` when computed for `collapse_tools`.
    pub(crate) fn tool_group_slot(&self, collapse_tools: bool, idx: usize) -> ToolGroupSlot {
        let Some((cached_mode, slots)) = self.tool_group_slots.as_ref() else {
            return ToolGroupSlot::Normal;
        };
        if *cached_mode != collapse_tools {
            return ToolGroupSlot::Normal;
        }
        slots.get(idx).copied().unwrap_or(ToolGroupSlot::Normal)
    }

    /// Return whether tool group slots are currently cached for `collapse_tools`.
    pub(crate) fn has_tool_group_slots(&self, collapse_tools: bool) -> bool {
        self.tool_group_slots
            .as_ref()
            .is_some_and(|(mode, _)| *mode == collapse_tools)
    }

    /// Store computed tool group slots for `collapse_tools`.
    pub(crate) fn store_tool_group_slots(
        &mut self,
        collapse_tools: bool,
        slots: Vec<ToolGroupSlot>,
    ) {
        self.tool_group_slots = Some((collapse_tools, slots));
    }

    /// Remove the slot for item `idx`, shifting later slots down. Used after
    /// `items.remove(idx)`; the caller must then invalidate the item that
    /// shifted into position `idx` (its separator may change).
    pub(crate) fn remove_item(&mut self, idx: usize) {
        if idx < self.blocks.len() {
            if let Some(removed) = self.blocks.remove(idx) {
                self.cached_len = self.cached_len.saturating_sub(1);
                self.cached_lines = self.cached_lines.saturating_sub(removed.lines.len());
            }
            self.counts.remove(idx);
            self.tool_group_slots = None;
        }
    }
}

/// Fast non-cryptographic content fingerprint for local in-memory render caches.
pub(crate) fn render_cache_hash<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

pub(crate) struct CachedPermissionDiff {
    pub content_hash: u64,
    pub colors: [Color; 6],
    pub lines: Vec<Line<'static>>,
}

pub(crate) struct CachedMarkdownLines {
    pub key_id: String,
    pub version: u64,
    pub content_hash: u64,
    pub width: usize,
    pub theme: Theme,
    pub lines: Vec<Line<'static>>,
}

pub(crate) struct WrappedHelpRow {
    pub key_chars: Vec<char>,
    pub desc_chars: Vec<char>,
    pub key_lines: Vec<(String, usize, usize)>,
    pub desc_lines: Vec<(String, usize, usize)>,
    pub key_matches: Vec<(usize, usize)>,
    pub desc_matches: Vec<(usize, usize)>,
    pub match_index: Option<usize>,
}

pub(crate) struct WrappedHelpSection {
    pub title_chars: Vec<char>,
    pub title_matches: Vec<(usize, usize)>,
    pub title_match_index: Option<usize>,
    pub key_col_width: usize,
    pub rows: Vec<WrappedHelpRow>,
}

pub(crate) struct CachedHelpModal {
    pub ctx: BindContext,
    pub width: u16,
    pub query: String,
    pub sections_hash: u64,
    pub sections: Vec<WrappedHelpSection>,
    pub total_matches: usize,
}

/// Per-modal and banner render caches avoiding redundant LCS diffs, Markdown
/// parsing, and help-text wrapping across frames.
#[derive(Default)]
pub(crate) struct UiRenderCaches {
    pub permission_diff: Option<CachedPermissionDiff>,
    pub plan_banner_md: Option<CachedMarkdownLines>,
    pub memory_viewer_md: Option<CachedMarkdownLines>,
    pub plan_viewer_md: Option<CachedMarkdownLines>,
    pub help_modal: Option<CachedHelpModal>,
}

#[cfg(test)]
#[path = "../../tests/unit/tui_transcript_cache.rs"]
mod tests;
