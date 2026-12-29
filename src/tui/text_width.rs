// SPDX-License-Identifier: GPL-2.0-or-later

//! Grapheme-aware Unicode display width and line-wrapping helpers.

use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Compute the terminal display width of a single Unicode grapheme cluster.
///
/// Uses `UnicodeWidthStr::width` rather than per-char summation so emoji
/// presentation sequences such as `⚠️` (`U+26A0 U+FE0F`) and `🏗️`
/// (`U+1F3D7 U+FE0F`) report width 2, matching ratatui's `Cell::cell_width`.
pub(crate) fn grapheme_width(g: &str) -> usize {
    UnicodeWidthStr::width(g)
}

/// Compute the terminal display width of a string at the grapheme level.
pub(crate) fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Return true when a grapheme cluster consists solely of whitespace characters.
pub(crate) fn is_whitespace_grapheme(g: &str) -> bool {
    !g.is_empty() && g.chars().all(char::is_whitespace)
}

/// Wrap plain multi-line text onto lines of at most `width` display columns
/// (enforcing a minimum column budget of 10), splitting only on grapheme
/// boundaries.
pub(crate) fn wrap_plain_lines(text: &str, width: usize) -> Vec<String> {
    wrap_plain_lines_indexed(text, width)
        .into_iter()
        .map(|(line, _, _)| line)
        .collect()
}

/// Wrap plain multi-line text onto lines of at most `width` display columns
/// (enforcing a minimum column budget of 10), splitting only on grapheme
/// boundaries, and returning `(line_text, char_start, char_end)` slices whose
/// char indices match `text.chars()` verbatim.
pub(crate) fn wrap_plain_lines_indexed(text: &str, width: usize) -> Vec<(String, usize, usize)> {
    let w = width.max(10);
    let mut result = Vec::new();
    let mut char_pos = 0usize;
    for (line_idx, raw_line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            char_pos += 1;
        }
        if raw_line.is_empty() {
            result.push((String::new(), char_pos, char_pos));
            continue;
        }
        let mut current = String::new();
        let mut cur_w = 0usize;
        let mut line_start = char_pos;
        for g in raw_line.graphemes(true) {
            let gw = grapheme_width(g);
            let gc = g.chars().count();
            if cur_w + gw > w && !current.is_empty() {
                result.push((std::mem::take(&mut current), line_start, char_pos));
                line_start = char_pos;
                cur_w = 0;
            }
            current.push_str(g);
            cur_w += gw;
            char_pos += gc;
        }
        if !current.is_empty() {
            result.push((current, line_start, char_pos));
        }
    }
    result
}

/// One visual line produced by wrapping editable text into a viewport of
/// fixed display-column width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WrappedLine {
    /// Verbatim substring of the source text on this visual row (no `\n`).
    pub text: String,
    /// Inclusive starting Unicode scalar index (`char_idx`) in source text.
    pub char_start: usize,
    /// Exclusive ending Unicode scalar index (`char_idx`) in source text.
    pub char_end: usize,
    /// Display column width of `text` (tabs counted as 4 columns).
    pub width: usize,
}

/// Complete visual layout of an editable text buffer at a fixed column width.
/// Rendering, height calculation, scrollbar bounds, cursor placement, and
/// vertical navigation all consume this same layout so they never diverge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WrappedTextLayout {
    pub lines: Vec<WrappedLine>,
    pub width: usize,
}

fn editor_grapheme_width(g: &str) -> usize {
    if g == "\t" { 4 } else { grapheme_width(g) }
}

/// Expand literal tabs to 4 spaces for display while preserving exact cell widths
/// computed by [`wrap_editor_text`].
pub(crate) fn render_editor_line_text(line: &str) -> Cow<'_, str> {
    if line.contains('\t') {
        Cow::Owned(line.replace('\t', "    "))
    } else {
        Cow::Borrowed(line)
    }
}

/// Wrap editable text into visual rows of at most `width` display columns,
/// preferring breaks after whitespace graphemes and falling back to grapheme
/// boundaries for words wider than `width`.
pub(crate) fn wrap_editor_text(text: &str, width: usize) -> WrappedTextLayout {
    let w = width.max(1);
    let mut lines = Vec::new();
    let mut global_char = 0usize;

    for (line_idx, raw_line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            // Account for the '\n' separating hard lines.
            global_char += 1;
        }
        if raw_line.is_empty() {
            lines.push(WrappedLine {
                text: String::new(),
                char_start: global_char,
                char_end: global_char,
                width: 0,
            });
            continue;
        }

        let mut cur_text = String::new();
        let mut cur_start = global_char;
        let mut cur_chars = 0usize;
        let mut cur_w = 0usize;
        // Byte length, char count, and display width of the prefix ending right
        // after the most recent whitespace grapheme in `cur_text` that followed
        // at least one non-whitespace grapheme on the current visual line.
        let mut last_break: Option<(usize, usize, usize)> = None;
        let mut has_non_ws = false;

        for g in raw_line.graphemes(true) {
            let g_chars = g.chars().count();
            let gw = editor_grapheme_width(g);

            if cur_w + gw > w && !cur_text.is_empty() {
                if let Some((b_len, c_len, b_w)) = last_break.take() {
                    let tail = cur_text.split_off(b_len);
                    lines.push(WrappedLine {
                        text: cur_text,
                        char_start: cur_start,
                        char_end: cur_start + c_len,
                        width: b_w,
                    });
                    cur_text = tail;
                    cur_start += c_len;
                    cur_chars -= c_len;
                    cur_w -= b_w;
                    has_non_ws = !cur_text.trim().is_empty();
                }
                if cur_w + gw > w && !cur_text.is_empty() {
                    lines.push(WrappedLine {
                        text: std::mem::take(&mut cur_text),
                        char_start: cur_start,
                        char_end: cur_start + cur_chars,
                        width: cur_w,
                    });
                    cur_start += cur_chars;
                    cur_chars = 0;
                    cur_w = 0;
                    last_break = None;
                    has_non_ws = false;
                }
            }

            cur_text.push_str(g);
            cur_chars += g_chars;
            cur_w += gw;
            if is_whitespace_grapheme(g) {
                if has_non_ws {
                    last_break = Some((cur_text.len(), cur_chars, cur_w));
                }
            } else {
                has_non_ws = true;
            }
        }

        if !cur_text.is_empty() {
            lines.push(WrappedLine {
                text: cur_text,
                char_start: cur_start,
                char_end: cur_start + cur_chars,
                width: cur_w,
            });
            cur_start += cur_chars;
        }
        global_char = cur_start;
    }

    if lines.is_empty() {
        lines.push(WrappedLine {
            text: String::new(),
            char_start: 0,
            char_end: 0,
            width: 0,
        });
    }

    WrappedTextLayout { lines, width: w }
}

impl WrappedTextLayout {
    /// Compute the `(x, y)` display coordinates of `cursor_chars` within this layout.
    pub(crate) fn cursor_pos(&self, cursor_chars: usize) -> (usize, usize) {
        let row = self
            .lines
            .iter()
            .rposition(|line| line.char_start <= cursor_chars)
            .unwrap_or(0);
        let Some(line) = self.lines.get(row) else {
            return (0, 0);
        };
        let rel_chars = cursor_chars
            .saturating_sub(line.char_start)
            .min(line.char_end.saturating_sub(line.char_start));

        let mut x = 0usize;
        let mut seen = 0usize;
        for g in line.text.graphemes(true) {
            let gc = g.chars().count();
            if seen + gc > rel_chars {
                break;
            }
            seen += gc;
            x += editor_grapheme_width(g);
        }
        (x, row)
    }

    fn col_to_char_in_row(&self, target_row: usize, target_col: usize) -> Option<usize> {
        let target = self.lines.get(target_row)?;
        let is_soft_wrapped = self
            .lines
            .get(target_row + 1)
            .is_some_and(|next| target.char_end == next.char_start);

        let mut col = 0usize;
        let mut chars = 0usize;
        let mut last_grapheme_start = 0usize;
        for g in target.text.graphemes(true) {
            let gw = editor_grapheme_width(g);
            let gc = g.chars().count();
            if col + gw > target_col {
                break;
            }
            last_grapheme_start = chars;
            col += gw;
            chars += gc;
        }

        let line_len = target.char_end.saturating_sub(target.char_start);
        if is_soft_wrapped && line_len > 0 && chars >= line_len {
            chars = last_grapheme_start;
        }
        Some(target.char_start + chars)
    }

    /// Map a `(row, col)` display position inside the wrapped layout to a
    /// global Unicode scalar index (`char_idx`), clamping `row` to the last line.
    pub(crate) fn char_at_pos(&self, row: usize, col: usize) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let target_row = row.min(self.lines.len().saturating_sub(1));
        self.col_to_char_in_row(target_row, col).unwrap_or(0)
    }

    /// Move `cursor_chars` vertically by `delta` visual rows while preserving
    /// the current display column as closely as possible. Returns `None` when
    /// moving past the first or last visual row.
    pub(crate) fn move_vertical(&self, cursor_chars: usize, delta: isize) -> Option<usize> {
        let (cx, cy) = self.cursor_pos(cursor_chars);
        let target_row = if delta < 0 {
            cy.checked_sub(delta.unsigned_abs())?
        } else {
            let r = cy.checked_add(delta as usize)?;
            if r >= self.lines.len() {
                return None;
            }
            r
        };
        self.col_to_char_in_row(target_row, cx)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tui_text_width.rs"]
mod tests;
