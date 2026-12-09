// SPDX-License-Identifier: GPL-2.0-or-later

//! Per-item rendered-line cache for the virtualized transcript view.
//!
//! The transcript renderer walks `AppState::items` and produces one
//! `Vec<Line>` block per item (including its leading separator, so every
//! cached block is self-contained). Only the visible window of lines is
//! handed to ratatui; blocks outside the viewport are never re-rendered
//! until their item or a render-affecting setting changes.

// The cache is not wired into the transcript renderer yet (next step);
// allow dead code until then so clippy stays clean. Remove once used.
#![allow(dead_code)]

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
    /// Whether any trailing-item invalidation is currently pending.
    tail_dirty: bool,
    /// Index from which trailing items must be re-rendered (streaming
    /// appends, in-place field updates). Only meaningful when
    /// `tail_dirty` is set.
    tail_dirty_from: usize,
}

impl TranscriptRenderCache {
    pub fn new() -> Self {
        Self {
            key: None,
            blocks: Vec::new(),
            tail_dirty: false,
            tail_dirty_from: 0,
        }
    }

    /// Drop every cached block. Called when render-affecting settings
    /// change or when `items` is replaced wholesale.
    pub fn invalidate_all(&mut self) {
        self.key = None;
        self.blocks.clear();
        self.tail_dirty = false;
        self.tail_dirty_from = 0;
    }

    /// Mark all items from `from` (inclusive) to the end as needing a
    /// re-render. Used after in-place mutations of trailing items.
    pub fn invalidate_tail(&mut self, from: usize) {
        if !self.tail_dirty {
            self.tail_dirty = true;
            self.tail_dirty_from = from;
        } else {
            self.tail_dirty_from = self.tail_dirty_from.min(from);
        }
    }

    /// Drop cached blocks from `from` onward and mark those items dirty.
    /// Used after in-place mutations or removals that shift item indices.
    pub fn invalidate_from(&mut self, from: usize) {
        self.blocks.truncate(from);
        self.invalidate_tail(from);
    }

    /// Reset the cache if render-affecting settings changed since the last
    /// draw. Returns whether the cache was reset.
    pub fn sync_key(
        &mut self,
        width: usize,
        show_thoughts: bool,
        message_format: MessageFormat,
        theme: &Theme,
    ) -> bool {
        let key = CacheKey {
            width,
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

    /// Ensure the block list has a slot for every current item, preserving
    /// already-cached blocks. Shrinks (after removals) drop trailing slots.
    pub fn sync_len(&mut self, items_len: usize) {
        if self.blocks.len() > items_len {
            self.blocks.truncate(items_len);
            if self.tail_dirty && self.tail_dirty_from >= items_len {
                self.tail_dirty = false;
            } else {
                self.tail_dirty_from = self.tail_dirty_from.min(items_len);
            }
        } else {
            self.blocks.resize_with(items_len, || None);
        }
    }

    /// Whether the block at `idx` must be (re-)rendered.
    pub fn needs_render(&self, idx: usize) -> bool {
        self.blocks.get(idx).is_none_or(Option::is_none)
            || (self.tail_dirty && idx >= self.tail_dirty_from)
    }

    /// Advance the tail watermark past every currently cached item once the
    /// renderer has re-rendered all dirty trailing blocks.
    pub fn mark_tail_clean(&mut self, items_len: usize) {
        if self.tail_dirty && self.tail_dirty_from >= items_len {
            self.tail_dirty = false;
        }
        self.tail_dirty_from = self.tail_dirty_from.max(items_len);
    }

    /// Store a freshly rendered block for item `idx`.
    pub fn store(&mut self, idx: usize, block: CachedBlock) {
        if idx < self.blocks.len() {
            self.blocks[idx] = Some(block);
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

    fn cached_count(&self) -> usize {
        self.blocks.iter().filter(|b| b.is_some()).count()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_transcript_cache.rs"]
mod tests;