// SPDX-License-Identifier: GPL-2.0-or-later

//! Per-item rendered-line cache for the virtualized transcript view.
//!
//! The transcript renderer walks `AppState::items` and produces one
//! `Vec<Line>` block per item (including its leading separator, so every
//! cached block is self-contained). Only the visible window of lines is
//! handed to ratatui; blocks outside the viewport are never re-rendered
//! until their item or a render-affecting setting changes.

use crate::config::MessageFormat;
use crate::theme::Theme;
use ratatui::text::Line;

/// Upper bound on cached per-item blocks, so the cache cannot double the
/// memory footprint of very long transcripts.
const MAX_CACHED_BLOCKS: usize = 4096;

/// Render-affecting settings that invalidate the whole cache when changed.
#[derive(PartialEq)]
struct CacheKey {
    width: usize,
    sep_width: usize,
    show_thoughts: bool,
    message_format: MessageFormat,
    theme: Theme,
}

/// One cached rendered block for a single `ChatItem`.
pub struct CachedBlock {
    /// Rendered lines including the leading separator line (if any).
    pub lines: Vec<Line<'static>>,
    /// Inclusive start of the selectable message body inside `lines`
    /// (used to apply the selection highlight without mutating the cache).
    pub msg_start: usize,
    /// Exclusive end of the selectable message body inside `lines`.
    pub msg_end: usize,
}

pub struct TranscriptRenderCache {
    key: Option<CacheKey>,
    /// Cached blocks aligned with `AppState::items` by index.
    blocks: Vec<Option<CachedBlock>>,
    /// Per-item rendered line counts. Survives LRU block eviction so the
    /// renderer can compute `total_lines` and selection ranges without
    /// re-rendering; `None` means the count is unknown (stale or evicted).
    counts: Vec<Option<usize>>,
}

impl TranscriptRenderCache {
    pub fn new() -> Self {
        Self {
            key: None,
            blocks: Vec::new(),
            counts: Vec::new(),
        }
    }

    /// Drop every cached block. Called when render-affecting settings
    /// change or when `items` is replaced wholesale.
    pub fn invalidate_all(&mut self) {
        self.key = None;
        self.blocks.clear();
        self.counts.clear();
    }

    /// Reset the cache if render-affecting settings changed since the last
    /// draw. Returns whether the cache was reset.
    pub fn sync_key(
        &mut self,
        width: usize,
        sep_width: usize,
        show_thoughts: bool,
        message_format: MessageFormat,
        theme: &Theme,
    ) -> bool {
        let key = CacheKey {
            width,
            sep_width,
            show_thoughts,
            message_format,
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
    pub fn sync_len(&mut self, items_len: usize) {
        if self.blocks.len() > items_len {
            self.blocks.truncate(items_len);
            self.counts.truncate(items_len);
        } else {
            self.blocks.resize_with(items_len, || None);
            self.counts.resize_with(items_len, || None);
        }
    }

    /// Store a freshly rendered block for item `idx`.
    pub fn store(&mut self, idx: usize, block: CachedBlock) {
        if idx < self.blocks.len() {
            let n_lines = block.lines.len();
            self.blocks[idx] = Some(block);
            if idx < self.counts.len() {
                self.counts[idx] = Some(n_lines);
            }
        }
        // Enforce the LRU-ish cap by dropping the oldest cached blocks.
        while self.cached_count() > MAX_CACHED_BLOCKS && !self.blocks.is_empty() {
            let Some(pos) = self.blocks.iter().position(Option::is_some) else {
                break;
            };
            self.blocks[pos] = None;
        }
    }

    /// Borrow the cached block for item `idx`, if present.
    pub fn get(&self, idx: usize) -> Option<&CachedBlock> {
        self.blocks.get(idx)?.as_ref()
    }

    /// Known rendered line count for item `idx`, or `None` when unknown.
    pub fn count(&self, idx: usize) -> Option<usize> {
        self.counts.get(idx).copied().flatten()
    }

    /// Mark the block at `idx` as needing a re-render (in-place mutation of
    /// that item). The line count becomes unknown until it is re-stored.
    // Not used until mutation hooks are wired in (next step).
    #[allow(dead_code)]
    pub fn invalidate_item(&mut self, idx: usize) {
        if idx < self.blocks.len() {
            self.blocks[idx] = None;
        }
        if idx < self.counts.len() {
            self.counts[idx] = None;
        }
    }

    /// Remove the slot for item `idx`, shifting later slots down. Used after
    /// `items.remove(idx)`; the caller must then invalidate the item that
    /// shifted into position `idx` (its separator may change).
    // Not used until mutation hooks are wired in (next step).
    #[allow(dead_code)]
    pub fn remove_item(&mut self, idx: usize) {
        if idx < self.blocks.len() {
            self.blocks.remove(idx);
            self.counts.remove(idx);
        }
    }

    fn cached_count(&self) -> usize {
        self.blocks.iter().filter(|b| b.is_some()).count()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_transcript_cache.rs"]
mod tests;