// SPDX-License-Identifier: GPL-2.0-or-later

//! Grapheme-aware Unicode display width and line-wrapping helpers.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Compute the terminal display width of a single Unicode grapheme cluster.
///
/// Uses `UnicodeWidthStr::width` rather than per-char summation so emoji
/// presentation sequences such as `⚠️` (`U+26A0 U+FE0F`) and `🏗️`
/// (`U+1F3D7 U+FE0F`) report width 2, matching ratatui's `Cell::cell_width`.
pub fn grapheme_width(g: &str) -> usize {
    UnicodeWidthStr::width(g)
}

/// Compute the terminal display width of a string at the grapheme level.
pub fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Return true when a grapheme cluster consists solely of whitespace characters.
pub fn is_whitespace_grapheme(g: &str) -> bool {
    !g.is_empty() && g.chars().all(char::is_whitespace)
}

/// Wrap plain multi-line text onto lines of at most `width` display columns
/// (enforcing a minimum column budget of 10), splitting only on grapheme
/// boundaries.
pub fn wrap_plain_lines(text: &str, width: usize) -> Vec<String> {
    let w = width.max(10);
    let mut result = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            result.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut cur_w = 0usize;
        for g in raw_line.graphemes(true) {
            let gw = grapheme_width(g);
            if cur_w + gw > w && !current.is_empty() {
                result.push(std::mem::take(&mut current));
                cur_w = 0;
            }
            current.push_str(g);
            cur_w += gw;
        }
        if !current.is_empty() {
            result.push(current);
        }
    }
    result
}

/// Count how many visual rows `text` occupies when wrapped to `width` columns.
pub fn count_wrapped_lines(text: &str, width: usize) -> usize {
    let w = width.max(1);
    let mut lines = 1usize;
    let mut x = 0usize;
    for raw_line in text.split('\n') {
        for g in raw_line.graphemes(true) {
            let gw = grapheme_width(g);
            if x + gw > w && x > 0 {
                lines += 1;
                x = 0;
            }
            x += gw;
        }
        lines += 1;
        x = 0;
    }
    lines.saturating_sub(1).max(1)
}

/// Compute the `(x, y)` wrapped cell coordinates for a cursor indexed by
/// Unicode scalar value (`cursor_chars`).
pub fn cursor_xy(text: &str, cursor_chars: usize, width: usize) -> (usize, usize) {
    let w = width.max(1);
    let prefix_end = text
        .char_indices()
        .nth(cursor_chars)
        .map_or(text.len(), |(idx, _)| idx);
    let prefix = &text[..prefix_end];

    let mut x = 0usize;
    let mut y = 0usize;
    let mut first = true;
    for raw_line in prefix.split('\n') {
        if !first {
            x = 0;
            y += 1;
        }
        first = false;
        for g in raw_line.graphemes(true) {
            let gw = grapheme_width(g);
            if x + gw > w && x > 0 {
                x = 0;
                y += 1;
            }
            x += gw;
        }
    }
    (x, y)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_text_width.rs"]
mod tests;
