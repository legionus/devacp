// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz GFM Markdown rendering, code-block extraction, plain wrapping, and
//! editor wrapping/cursor movement invariants.

#![no_main]

use devacp::fuzz_hooks::exercise_markdown_and_wrapping;
use libfuzzer_sys::fuzz_target;

const MAX_TEXT_BYTES: usize = 8 * 1024;
const EDGE_WIDTHS: &[usize] = &[0, 1, 2, 9, 10, 20, 80, 200];

fuzz_target!(|data: &[u8]| {
    if data.len() < 4 || data.len() > MAX_TEXT_BYTES + 4 {
        return;
    }

    let width = if (data[0] & 1) == 0 {
        EDGE_WIDTHS[usize::from(data[0] >> 1) % EDGE_WIDTHS.len()]
    } else {
        usize::from(data[1])
    };
    let cursor_chars = usize::from(u16::from_le_bytes([data[2], data[3]]));
    let text = String::from_utf8_lossy(&data[4..]);

    let audit = exercise_markdown_and_wrapping(&text, width, cursor_chars);

    let expected_plain = text.replace('\n', "");
    assert_eq!(
        audit.plain_lines.concat(),
        expected_plain,
        "wrap_plain_lines dropped or duplicated text for width={width}"
    );

    assert!(
        !audit.editor_lines.is_empty(),
        "wrap_editor_text returned empty layout"
    );
    let total_chars = text.chars().count();
    let mut prev: Option<(usize, usize)> = None;
    for line in &audit.editor_lines {
        assert!(
            line.char_start <= line.char_end && line.char_end <= total_chars,
            "editor line span out of bounds: {line:?} (total_chars={total_chars})"
        );
        assert_eq!(
            line.text.chars().count(),
            line.char_end - line.char_start,
            "editor line char count diverges from span: {line:?}"
        );
        if let Some((prev_start, prev_end)) = prev {
            assert!(
                prev_start <= line.char_start && prev_end <= line.char_start,
                "editor line spans are not monotonic: prev=({prev_start},{prev_end}) cur={line:?}"
            );
        }
        prev = Some((line.char_start, line.char_end));
    }

    if let Some(pos) = audit.move_up {
        assert!(
            pos <= total_chars,
            "move_up out of bounds: {pos} > {total_chars}"
        );
    }
    if let Some(pos) = audit.move_down {
        assert!(
            pos <= total_chars,
            "move_down out of bounds: {pos} > {total_chars}"
        );
    }
});
