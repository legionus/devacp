// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::MessageFormat;
use crate::theme::Theme;
use crate::tui::transcript_cache::{CachedBlock, TranscriptRenderCache};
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
    let over_cap = 4097;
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
    let over_cap = 4097;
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