// SPDX-License-Identifier: GPL-2.0-or-later

//! Editable UTF-8 text buffer state and cursor manipulation helpers.

use super::InputViewport;
use crate::tui::text_width::wrap_editor_text;

/// Move `cursor_chars` up or down by one wrapped visual row within `viewport`.
/// Returns `false` when already on the boundary row so callers can fall back to history.
pub(crate) fn move_wrapped_vertical(
    text: &str,
    cursor_chars: &mut usize,
    viewport: &mut InputViewport,
    delta: isize,
) -> bool {
    let width = viewport.text_width.max(1);
    let Some(next) = wrap_editor_text(text, width).move_vertical(*cursor_chars, delta) else {
        return false;
    };
    *cursor_chars = next;
    viewport.follow_cursor = true;
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextBuffer {
    pub text: String,
    /// Cursor position measured in Unicode scalar values (chars), NOT bytes.
    pub cursor_chars: usize,
}

impl TextBuffer {
    pub(crate) fn new(text: String) -> Self {
        let cursor_chars = text.chars().count();
        Self { text, cursor_chars }
    }

    pub(crate) fn set_text(&mut self, text: String) {
        self.cursor_chars = text.chars().count();
        self.text = text;
    }

    pub(crate) fn insert_char(&mut self, c: char) {
        buf_insert_char(&mut self.text, &mut self.cursor_chars, c);
    }

    pub(crate) fn insert_str(&mut self, s: &str) {
        buf_insert_str(&mut self.text, &mut self.cursor_chars, s);
    }

    pub(crate) fn backspace(&mut self) {
        buf_backspace(&mut self.text, &mut self.cursor_chars);
    }

    pub(crate) fn delete_char(&mut self) {
        buf_delete_char(&mut self.text, self.cursor_chars);
    }

    pub(crate) fn move_left(&mut self) {
        self.cursor_chars = self.cursor_chars.saturating_sub(1);
    }

    pub(crate) fn move_right(&mut self) {
        let max = self.text.chars().count();
        if self.cursor_chars < max {
            self.cursor_chars += 1;
        }
    }

    pub(crate) fn move_home(&mut self) {
        self.cursor_chars = 0;
    }

    pub(crate) fn move_end(&mut self) {
        self.cursor_chars = self.text.chars().count();
    }

    fn line_bounds(&self) -> Vec<(usize, usize)> {
        let mut lines = Vec::new();
        let mut line_start = 0usize;
        let mut count = 0usize;
        for (idx, ch) in self.text.chars().enumerate() {
            count = idx + 1;
            if ch == '\n' {
                lines.push((line_start, idx));
                line_start = idx + 1;
            }
        }
        lines.push((line_start, count));
        lines
    }

    fn current_line_index(&self, lines: &[(usize, usize)]) -> usize {
        for (i, &(start, end)) in lines.iter().enumerate() {
            if self.cursor_chars >= start && self.cursor_chars <= end {
                return i;
            }
        }
        lines.len().saturating_sub(1)
    }

    pub(crate) fn move_line_home(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        if let Some(&(start, _)) = lines.get(i) {
            self.cursor_chars = start;
        }
    }

    pub(crate) fn move_line_end(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        if let Some(&(_, end)) = lines.get(i) {
            self.cursor_chars = end;
        }
    }

    pub(crate) fn move_up_line(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        let Some(prev_idx) = i.checked_sub(1) else {
            return;
        };
        let (Some(&(cur_start, _)), Some(&(prev_start, prev_end))) =
            (lines.get(i), lines.get(prev_idx))
        else {
            return;
        };
        let col = self.cursor_chars.saturating_sub(cur_start);
        self.cursor_chars = (prev_start + col).min(prev_end);
    }

    pub(crate) fn move_down_line(&mut self) {
        let lines = self.line_bounds();
        let i = self.current_line_index(&lines);
        let (Some(&(cur_start, _)), Some(&(next_start, next_end))) =
            (lines.get(i), lines.get(i + 1))
        else {
            return;
        };
        let col = self.cursor_chars.saturating_sub(cur_start);
        self.cursor_chars = (next_start + col).min(next_end);
    }
}

pub(super) fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

pub(super) fn buf_insert_char(text: &mut String, cursor_chars: &mut usize, c: char) {
    let byte_idx = char_to_byte(text, *cursor_chars);
    text.insert(byte_idx, c);
    *cursor_chars += 1;
}

pub(super) fn buf_insert_str(text: &mut String, cursor_chars: &mut usize, s: &str) {
    if s.is_empty() {
        return;
    }
    let byte_idx = char_to_byte(text, *cursor_chars);
    text.insert_str(byte_idx, s);
    *cursor_chars += s.chars().count();
}

pub(super) fn buf_backspace(text: &mut String, cursor_chars: &mut usize) {
    if *cursor_chars == 0 {
        return;
    }
    let end_byte = char_to_byte(text, *cursor_chars);
    let start_byte = char_to_byte(text, *cursor_chars - 1);
    text.drain(start_byte..end_byte);
    *cursor_chars -= 1;
}

pub(super) fn buf_delete_char(text: &mut String, cursor_chars: usize) {
    let len_chars = text.chars().count();
    if cursor_chars >= len_chars {
        return;
    }
    let start_byte = char_to_byte(text, cursor_chars);
    let end_byte = char_to_byte(text, cursor_chars + 1);
    text.drain(start_byte..end_byte);
}
