// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn grapheme_width_counts_vs16_emoji_as_double_width() {
    assert_eq!(grapheme_width("⚠️"), 2);
    assert_eq!(grapheme_width("🏗️"), 2);
    assert_eq!(grapheme_width("📋"), 2);
    assert_eq!(display_width("## 🏗️ Архитектура"), 17);
    assert_eq!(display_width("- ⚠️ Предупреждение"), 19);
}

#[test]
fn wrap_plain_lines_count_and_cursor_xy_align_on_vs16_emoji() {
    // 6 VS16 emoji = 12 display columns, exceeding min width 10.
    let line = "⚠️⚠️⚠️⚠️⚠️⚠️";
    let wrapped = wrap_plain_lines(line, 10);
    assert_eq!(wrapped.len(), 2);
    assert_eq!(wrapped[0], "⚠️⚠️⚠️⚠️⚠️");
    assert_eq!(wrapped[1], "⚠️");
    for wline in &wrapped {
        assert!(display_width(wline) <= 10);
    }

    assert_eq!(count_wrapped_lines(line, 10), 2);
    // 5 emoji = 10 chars (each emoji + VS16 = 2 chars), still on row 0 at x=10
    assert_eq!(cursor_xy(line, 10, 10), (10, 0));
    // After the 6th emoji (12 chars), wraps to row 1 at x=2
    assert_eq!(cursor_xy(line, 12, 10), (2, 1));

    // Embedded newlines reset x and advance y
    let multi = "⚠️\nabc";
    assert_eq!(count_wrapped_lines(multi, 10), 2);
    assert_eq!(cursor_xy(multi, 4, 10), (1, 1));
    assert_eq!(cursor_xy("abc\n", 4, 10), (0, 1));
}
