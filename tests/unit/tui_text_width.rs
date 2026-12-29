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
fn wrap_editor_text_and_cursor_pos_align_on_vs16_emoji() {
    // 6 VS16 emoji = 12 display columns, exceeding width 10.
    let line = "⚠️⚠️⚠️⚠️⚠️⚠️";
    let layout = wrap_editor_text(line, 10);
    assert_eq!(layout.lines.len(), 2);
    assert_eq!(layout.lines[0].text, "⚠️⚠️⚠️⚠️⚠️");
    assert_eq!(layout.lines[1].text, "⚠️");
    for wline in &layout.lines {
        assert!(wline.width <= 10);
    }

    // 5 emoji = 10 display cols; when only 5 are present, cursor at 10 stays at (10, 0).
    assert_eq!(wrap_editor_text("⚠️⚠️⚠️⚠️⚠️", 10).cursor_pos(10), (10, 0));
    // With 6 emoji, index 10 starts the 6th emoji on row 1 at x=0, and index 12 is at x=2.
    assert_eq!(layout.cursor_pos(10), (0, 1));
    assert_eq!(layout.cursor_pos(12), (2, 1));

    // Embedded newlines reset x and advance y.
    let multi = "⚠️\nabc";
    let multi_layout = wrap_editor_text(multi, 10);
    assert_eq!(multi_layout.lines.len(), 2);
    assert_eq!(multi_layout.cursor_pos(4), (1, 1));
    assert_eq!(wrap_editor_text("abc\n", 10).cursor_pos(4), (0, 1));
}

#[test]
fn wrap_editor_text_word_wraps_prose_and_preserves_exact_cursor_and_vertical_motion() {
    let text = "Привет мир длинноеслово безпробелов\nвторая строка";
    let layout = wrap_editor_text(text, 12);
    let rendered_texts: Vec<&str> = layout.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        rendered_texts,
        vec![
            "Привет мир ",
            "длинноеслово",
            " безпробелов",
            "вторая ",
            "строка",
        ]
    );

    // Every character position maps onto the exact row and column where it is drawn.
    let total_chars = text.chars().count();
    for pos in 0..=total_chars {
        let (x, y) = layout.cursor_pos(pos);
        assert!(y < layout.lines.len(), "row out of bounds for {pos}");
        let line = &layout.lines[y];
        assert!(pos >= line.char_start && pos <= line.char_end);
        assert!(x <= 12);
    }

    // At the soft-wrap boundary right after "Привет мир ", cursor sits at start of row 1.
    assert_eq!(layout.cursor_pos(11), (0, 1));
    // End of "длинноеслово" (width 12) is at end of row 1 until trailing space starts row 2.
    assert_eq!(layout.cursor_pos(23), (0, 2));
    assert_eq!(layout.cursor_pos(24), (1, 2));

    // Vertical move up from end of row 2 (" безпробелов", width 12) onto row 1,
    // and from row 1 onto shorter soft-wrapped row 0 ("Привет мир ", width 11)
    // must clamp before the wrap boundary instead of bouncing back to row 1.
    let up_from_2 = layout.move_vertical(35, -1).unwrap();
    assert_eq!(layout.cursor_pos(up_from_2).1, 1);
    let up_from_1 = layout.move_vertical(up_from_2, -1).unwrap();
    assert_eq!(layout.cursor_pos(up_from_1).1, 0);
    assert_eq!(layout.move_vertical(up_from_1, -1), None);

    // Moving down across all rows ends with None on the last row.
    assert_eq!(layout.move_vertical(total_chars, 1), None);
}

#[test]
fn wrap_editor_text_handles_tabs_and_long_words_without_spaces() {
    let tabbed = "\tabc";
    let layout = wrap_editor_text(tabbed, 10);
    assert_eq!(layout.lines.len(), 1);
    assert_eq!(layout.lines[0].width, 7);
    assert_eq!(layout.cursor_pos(1), (4, 0));
    assert_eq!(layout.cursor_pos(4), (7, 0));
    assert_eq!(render_editor_line_text(&layout.lines[0].text), "    abc");

    // Word wider than width splits on grapheme boundaries.
    let long = "abcdefghij";
    let long_layout = wrap_editor_text(long, 4);
    let rows: Vec<&str> = long_layout.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(rows, vec!["abcd", "efgh", "ij"]);
    assert_eq!(long_layout.cursor_pos(8), (0, 2));
}

#[test]
fn wrap_plain_lines_indexed_preserves_char_ranges() {
    let cases = [
        ("short line", 20),
        ("abcdefghijklmno", 10),
        ("first line\n\nsecond longer line here", 10),
        ("⚠️⚠️⚠️⚠️⚠️⚠️\nabc⚠️def", 10),
    ];

    for (text, width) in cases {
        let orig_chars: Vec<char> = text.chars().collect();
        let indexed = wrap_plain_lines_indexed(text, width);
        let plain = wrap_plain_lines(text, width);
        let indexed_texts: Vec<String> = indexed.iter().map(|(s, _, _)| s.clone()).collect();
        assert_eq!(indexed_texts, plain, "text={text:?} width={width}");

        for (line_text, start, end) in indexed {
            let recovered: String = orig_chars[start..end].iter().collect();
            assert_eq!(
                recovered, line_text,
                "range {start}..{end} mismatch for text={text:?}"
            );
        }
    }
}

#[test]
fn wrap_editor_text_avoids_whitespace_only_blank_lines_and_maps_char_at_pos() {
    // No blank whitespace-only line before "efgh" when breaking at width 4.
    let a = wrap_editor_text("abcd efgh", 4);
    let a_texts: Vec<&str> = a.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        a_texts.iter().all(|l| !l.trim().is_empty()),
        "unexpected blank line in {a_texts:?}"
    );
    assert_eq!(a_texts, vec!["abcd", " efg", "h"]);

    // Leading spaces followed by long word at width 5 must not split off a blank line.
    let b = wrap_editor_text("   abcdef", 5);
    let b_texts: Vec<&str> = b.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        b_texts.iter().all(|l| !l.trim().is_empty()),
        "unexpected blank line in {b_texts:?}"
    );

    // char_at_pos handles tabs, wide CJK/VS16, and soft-wrapped rows.
    let tabbed = wrap_editor_text("\tabc", 10);
    assert_eq!(tabbed.char_at_pos(0, 0), 0);
    assert_eq!(tabbed.char_at_pos(0, 4), 1);
    assert_eq!(tabbed.char_at_pos(0, 6), 3);

    let wide = wrap_editor_text("ab⚠️cd", 10);
    assert_eq!(wide.char_at_pos(0, 0), 0);
    assert_eq!(wide.char_at_pos(0, 2), 2);
    assert_eq!(wide.char_at_pos(0, 4), 4);
}
