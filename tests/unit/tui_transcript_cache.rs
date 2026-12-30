// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::MessageFormat;
use crate::theme::Theme;
use crate::tui::transcript_cache::{
    CachedBlock, MAX_CACHED_BLOCKS, MAX_CACHED_LINES, TranscriptRenderCache,
};
use ratatui::text::Line;

fn block(n_lines: usize) -> CachedBlock {
    CachedBlock {
        lines: (0..n_lines).map(|_| Line::from("x")).collect(),
        msg_start: 1,
        msg_end: n_lines.max(1),
    }
}

#[test]
fn sync_key_resets_cache_on_setting_change() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();

    assert!(cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme));
    cache.sync_len(2);
    cache.store(0, block(3));
    cache.store(1, block(2));
    assert!(cache.get(0).is_some());

    // Same settings: no reset.
    assert!(!cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme));
    assert!(cache.get(0).is_some());

    // Width change resets everything.
    assert!(cache.sync_key(79, true, MessageFormat::Markdown, 8, 6, &theme));
    assert!(cache.get(0).is_none());

    // Same width again: no reset (idempotent sync).
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(!cache.sync_key(79, true, MessageFormat::Markdown, 8, 6, &theme));

    // show_thoughts change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Markdown, 8, 6, &theme));
    assert!(cache.get(0).is_none());

    // message_format change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Raw, 8, 6, &theme));
    assert!(cache.get(0).is_none());

    // edit_preview_lines change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Raw, 0, 6, &theme));
    assert!(cache.get(0).is_none());

    // search_preview_lines change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Raw, 0, 0, &theme));
    assert!(cache.get(0).is_none());

    // Theme change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    let mut other = theme.clone();
    other.ui_divider = crate::theme::ThemeColor(ratatui::style::Color::Red);
    assert!(cache.sync_key(79, false, MessageFormat::Raw, 0, 0, &other));
    assert!(cache.get(0).is_none());
}

#[test]
fn counts_track_stored_blocks_and_survive_eviction() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);

    // Unknown counts before rendering.
    cache.sync_len(3);
    assert_eq!(cache.count(0), None);
    assert_eq!(cache.count(2), None);

    cache.store(0, block(1));
    cache.store(1, block(4));
    cache.store(2, block(2));
    assert_eq!(cache.count(0), Some(1));
    assert_eq!(cache.count(1), Some(4));
    assert_eq!(cache.count(2), Some(2));

    // Eviction drops blocks but keeps counts.
    let over_cap = MAX_CACHED_BLOCKS + 1;
    cache.sync_len(over_cap);
    for i in 0..over_cap {
        cache.store(i, block(1));
    }
    assert!(cache.get(0).is_none());
    assert_eq!(cache.count(0), Some(1));
    assert!(cache.get(over_cap - 1).is_some());
}

#[test]
fn invalidate_item_clears_block_and_count() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);
    cache.sync_len(3);
    for i in 0..3 {
        cache.store(i, block(1));
    }

    cache.invalidate_item(1);
    assert!(cache.get(1).is_none());
    assert_eq!(cache.count(1), None);
    // Neighbours untouched.
    assert!(cache.get(0).is_some());
    assert!(cache.get(2).is_some());
}

#[test]
fn remove_item_shifts_slots_down() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);
    cache.sync_len(4);
    for i in 0..4 {
        cache.store(i, block(i + 1));
    }

    // Simulate items.remove(2): old item 3 becomes the new item 2.
    cache.remove_item(2);
    assert_eq!(cache.count(2), Some(4));
    assert!(cache.get(2).is_some());
    // Slot count shrank with the item list.
    cache.sync_len(3);
    assert_eq!(cache.count(2), Some(4));
}

#[test]
fn store_enforces_block_cap() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);

    // Store more blocks than the cap allows; oldest slots must be evicted.
    let over_cap = MAX_CACHED_BLOCKS + 1;
    cache.sync_len(over_cap);
    for i in 0..over_cap {
        cache.store(i, block(1));
    }
    // The very first block should have been evicted by the cap.
    assert!(cache.get(0).is_none());
    // Recent blocks remain cached.
    assert!(cache.get(over_cap - 1).is_some());
}

#[test]
fn invalidate_all_clears_everything() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);
    cache.sync_len(2);
    cache.store(0, block(1));
    cache.invalidate_all();
    assert!(cache.get(0).is_none());
    assert_eq!(cache.count(0), None);
    // Key reset means the next sync_key reports a change.
    assert!(cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme));
}

#[test]
fn store_evicts_farthest_block_and_keeps_cap_accurate_after_shrink_and_remove() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);

    let cap = MAX_CACHED_BLOCKS;
    let total = cap + 1;
    cache.sync_len(total);
    for i in 1..total {
        cache.store(i, block(1));
    }
    assert!(cache.get(0).is_none());
    assert!(cache.get(total - 1).is_some());

    // Storing index 0 must keep index 0 warm and evict the farthest block (`cap`).
    cache.store(0, block(2));
    assert!(cache.get(0).is_some());
    assert!(cache.get(total - 1).is_none());
    assert_eq!(cache.count(total - 1), Some(1));

    // Removing a cached item and shrinking must decrement the cached count so
    // subsequent stores do not evict prematurely.
    cache.remove_item(10); // `cap - 1` cached in 0..=cap-2; slot `cap - 1` is None.
    cache.sync_len(cap - 2); // Drops cached slot `cap - 2` -> `cap - 2` cached.
    cache.sync_len(cap); // Adds two empty slots at `cap - 2` and `cap - 1`.
    cache.store(cap - 2, block(1)); // `cap - 1` cached (no eviction).
    cache.store(cap - 1, block(1)); // `cap` cached (still at cap, no eviction).
    assert!(cache.get(0).is_some());
    assert!(cache.get(cap - 2).is_some());
    assert!(cache.get(cap - 1).is_some());
}

#[test]
fn store_enforces_total_cached_line_cap_and_keeps_new_block() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);

    let big_lines = (MAX_CACHED_LINES / 2) + 100;
    cache.sync_len(3);
    cache.store(0, block(big_lines));
    cache.store(1, block(big_lines));
    // Storing block 1 exceeds MAX_CACHED_LINES so farthest block 0 must be evicted.
    assert!(cache.get(0).is_none());
    assert!(cache.get(1).is_some());

    // A single block larger than MAX_CACHED_LINES must still be retained.
    cache.store(2, block(MAX_CACHED_LINES + 50));
    assert!(cache.get(1).is_none());
    assert!(cache.get(2).is_some());
}

#[test]
fn tool_group_slots_cache_tracks_mode_and_invalidates_on_mutations() {
    use super::ToolGroupSlot;
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, 8, 6, &theme);
    cache.sync_len(3);

    assert!(!cache.has_tool_group_slots(true));
    cache.store_tool_group_slots(
        true,
        vec![
            ToolGroupSlot::GroupHeader {
                count: 2,
                reads: 2,
                searches: 0,
                other: 0,
            },
            ToolGroupSlot::FoldedMember,
            ToolGroupSlot::Normal,
        ],
    );
    assert!(cache.has_tool_group_slots(true));
    assert!(!cache.has_tool_group_slots(false));
    assert_eq!(cache.tool_group_slot(true, 1), ToolGroupSlot::FoldedMember);
    assert_eq!(cache.tool_group_slot(false, 1), ToolGroupSlot::Normal);

    // invalidate_item clears cached slots.
    cache.invalidate_item(0);
    assert!(!cache.has_tool_group_slots(true));

    // sync_len with unchanged length preserves slots; changed length clears them.
    cache.store_tool_group_slots(true, vec![ToolGroupSlot::FoldedMember; 3]);
    cache.sync_len(3);
    assert!(cache.has_tool_group_slots(true));
    cache.sync_len(4);
    assert!(!cache.has_tool_group_slots(true));
}
