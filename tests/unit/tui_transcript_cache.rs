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

    assert!(cache.sync_key(80, true, MessageFormat::Markdown, &theme));
    cache.sync_len(2);
    cache.store(0, block(3));
    cache.store(1, block(2));
    assert!(cache.get(0).is_some());

    // Same settings: no reset.
    assert!(!cache.sync_key(80, true, MessageFormat::Markdown, &theme));
    assert!(cache.get(0).is_some());

    // Width change resets everything.
    assert!(cache.sync_key(79, true, MessageFormat::Markdown, &theme));
    assert!(cache.get(0).is_none());

    // show_thoughts change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Markdown, &theme));
    assert!(cache.get(0).is_none());

    // message_format change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    assert!(cache.sync_key(79, false, MessageFormat::Raw, &theme));
    assert!(cache.get(0).is_none());

    // Theme change resets.
    cache.sync_len(1);
    cache.store(0, block(1));
    let mut other = theme.clone();
    other.divider = crate::theme::ThemeColor(ratatui::style::Color::Red);
    assert!(cache.sync_key(79, false, MessageFormat::Raw, &other));
    assert!(cache.get(0).is_none());
}

#[test]
fn needs_render_tracks_slots_and_tail_watermark() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, &theme);

    // Empty slots need rendering.
    cache.sync_len(3);
    assert!(cache.needs_render(0));
    assert!(cache.needs_render(2));

    cache.store(0, block(1));
    cache.store(1, block(1));
    cache.store(2, block(1));
    assert!(!cache.needs_render(0));
    assert!(!cache.needs_render(2));

    // Tail invalidation from index 1 marks 1..end dirty.
    cache.invalidate_tail(1);
    assert!(!cache.needs_render(0));
    assert!(cache.needs_render(1));
    assert!(cache.needs_render(2));

    // After re-rendering the whole tail, the watermark can be advanced.
    cache.mark_tail_clean(3);
    assert!(!cache.needs_render(0));
    assert!(!cache.needs_render(2));
}

#[test]
fn invalidate_from_drops_blocks_and_resets_watermark() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, &theme);
    cache.sync_len(5);
    for i in 0..5 {
        cache.store(i, block(1));
    }
    cache.invalidate_tail(2);

    // Simulate items.remove(3): drop slots from index 3 onward and mark
    // them dirty (the old item 4 becomes the new item 3).
    cache.invalidate_from(3);
    assert!(cache.get(3).is_none());
    assert!(cache.get(2).is_some());

    // Watermark clamped to the invalidation point.
    cache.invalidate_tail(1);
    assert!(cache.needs_render(1));
}

#[test]
fn store_enforces_block_cap() {
    let mut cache = TranscriptRenderCache::new();
    let theme = Theme::default();
    cache.sync_key(80, true, MessageFormat::Markdown, &theme);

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
    cache.sync_key(80, true, MessageFormat::Markdown, &theme);
    cache.sync_len(2);
    cache.store(0, block(1));
    cache.invalidate_all();
    assert!(cache.get(0).is_none());
    // Key reset means the next sync_key reports a change.
    assert!(cache.sync_key(80, true, MessageFormat::Markdown, &theme));
}