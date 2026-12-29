// SPDX-License-Identifier: GPL-2.0-or-later

//! Editable UTF-8 text buffer state and cursor manipulation helpers.

use super::InputViewport;
use crate::rc::commands::CommandId;
use crate::sanitize::sanitize_single_line;
use crate::tui::editor::MAX_CHAT_EDITOR_BYTES;
use crate::tui::text_width::wrap_editor_text;
use crate::util::truncate_utf8_bytes;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillDirection {
    Backward,
    Forward,
}

/// Shared readline-style kill buffer across chat prompt, minibuffer, and modal inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KillBuffer {
    text: String,
    last_was_kill: bool,
}

impl KillBuffer {
    fn record(&mut self, killed: &str, dir: KillDirection) {
        if killed.is_empty() {
            return;
        }
        let next = if self.last_was_kill {
            match dir {
                KillDirection::Forward => format!("{}{killed}", self.text),
                KillDirection::Backward => format!("{killed}{}", self.text),
            }
        } else {
            killed.to_string()
        };
        self.text = if next.len() > MAX_CHAT_EDITOR_BYTES {
            truncate_utf8_bytes(&next, MAX_CHAT_EDITOR_BYTES).to_string()
        } else {
            next
        };
        self.last_was_kill = true;
    }

    pub(crate) fn break_chain(&mut self) {
        self.last_was_kill = false;
    }
}

/// Options controlling how text-editing commands apply to a target buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextEditOptions {
    pub multiline: bool,
    pub max_bytes: Option<usize>,
}

/// Result of dispatching a [`CommandId`] against a text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextEditOutcome {
    pub handled: bool,
    pub changed: bool,
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
        self.cursor_chars = prev_grapheme_char_pos(&self.text, self.cursor_chars);
    }

    pub(crate) fn move_right(&mut self) {
        self.cursor_chars = next_grapheme_char_pos(&self.text, self.cursor_chars);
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
        buf_move_line_start(&self.text, &mut self.cursor_chars);
    }

    pub(crate) fn move_line_end(&mut self) {
        buf_move_line_end(&self.text, &mut self.cursor_chars);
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

    pub(crate) fn apply_edit(
        &mut self,
        kill_buf: &mut KillBuffer,
        id: CommandId,
        opts: TextEditOptions,
    ) -> TextEditOutcome {
        apply_text_edit_command(&mut self.text, &mut self.cursor_chars, kill_buf, id, opts)
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn buf_line_bounds(text: &str, cursor_chars: usize) -> (usize, usize) {
    let mut line_start = 0usize;
    let mut count = 0usize;
    for (idx, ch) in text.chars().enumerate() {
        count = idx + 1;
        if ch == '\n' {
            if cursor_chars <= idx {
                return (line_start, idx);
            }
            line_start = idx + 1;
        }
    }
    (line_start, count)
}

pub(super) fn buf_move_line_start(text: &str, cursor_chars: &mut usize) {
    let (start, _) = buf_line_bounds(text, *cursor_chars);
    *cursor_chars = start;
}

pub(super) fn buf_move_line_end(text: &str, cursor_chars: &mut usize) {
    let (_, end) = buf_line_bounds(text, *cursor_chars);
    *cursor_chars = end;
}

fn word_left_pos(chars: &[char], cursor_chars: usize) -> usize {
    let mut pos = cursor_chars.min(chars.len());
    while pos > 0 && chars.get(pos - 1).is_some_and(|c| !is_word_char(*c)) {
        pos -= 1;
    }
    while pos > 0 && chars.get(pos - 1).is_some_and(|c| is_word_char(*c)) {
        pos -= 1;
    }
    pos
}

fn word_right_pos(chars: &[char], cursor_chars: usize) -> usize {
    let len = chars.len();
    let mut pos = cursor_chars.min(len);
    while pos < len && chars.get(pos).is_some_and(|c| !is_word_char(*c)) {
        pos += 1;
    }
    while pos < len && chars.get(pos).is_some_and(|c| is_word_char(*c)) {
        pos += 1;
    }
    pos
}

fn ws_word_left_pos(chars: &[char], cursor_chars: usize) -> usize {
    let mut pos = cursor_chars.min(chars.len());
    while pos > 0 && chars.get(pos - 1).is_some_and(|c| c.is_whitespace()) {
        pos -= 1;
    }
    while pos > 0 && chars.get(pos - 1).is_some_and(|c| !c.is_whitespace()) {
        pos -= 1;
    }
    pos
}

fn drain_char_range(text: &mut String, start_chars: usize, end_chars: usize) -> Option<String> {
    if start_chars >= end_chars {
        return None;
    }
    let start_byte = char_to_byte(text, start_chars);
    let end_byte = char_to_byte(text, end_chars);
    if start_byte >= end_byte {
        return None;
    }
    Some(text.drain(start_byte..end_byte).collect())
}

fn buf_move_word_left(text: &str, cursor_chars: &mut usize) {
    let chars: Vec<char> = text.chars().collect();
    *cursor_chars = word_left_pos(&chars, *cursor_chars);
}

fn buf_move_word_right(text: &str, cursor_chars: &mut usize) {
    let chars: Vec<char> = text.chars().collect();
    *cursor_chars = word_right_pos(&chars, *cursor_chars);
}

fn buf_delete_word_backward(text: &mut String, cursor_chars: &mut usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let end = (*cursor_chars).min(chars.len());
    let start = ws_word_left_pos(&chars, end);
    let killed = drain_char_range(text, start, end)?;
    *cursor_chars = start;
    Some(killed)
}

fn buf_delete_subword_backward(text: &mut String, cursor_chars: &mut usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let end = (*cursor_chars).min(chars.len());
    let start = word_left_pos(&chars, end);
    let killed = drain_char_range(text, start, end)?;
    *cursor_chars = start;
    Some(killed)
}

fn buf_delete_word_forward(text: &mut String, cursor_chars: usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let start = cursor_chars.min(chars.len());
    let end = word_right_pos(&chars, start);
    drain_char_range(text, start, end)
}

fn buf_kill_line_end(text: &mut String, cursor_chars: usize) -> Option<String> {
    let total = text.chars().count();
    let cur = cursor_chars.min(total);
    let (_, line_end) = buf_line_bounds(text, cur);
    if cur < line_end {
        drain_char_range(text, cur, line_end)
    } else if cur < total {
        drain_char_range(text, cur, cur + 1)
    } else {
        None
    }
}

fn buf_kill_line_start(text: &mut String, cursor_chars: &mut usize) -> Option<String> {
    let total = text.chars().count();
    let cur = (*cursor_chars).min(total);
    let (line_start, _) = buf_line_bounds(text, cur);
    if cur <= line_start {
        return None;
    }
    let killed = drain_char_range(text, line_start, cur)?;
    *cursor_chars = line_start;
    Some(killed)
}

fn buf_clear(text: &mut String, cursor_chars: &mut usize) -> Option<String> {
    if text.is_empty() {
        *cursor_chars = 0;
        return None;
    }
    *cursor_chars = 0;
    Some(std::mem::take(text))
}

fn buf_transpose_chars(text: &mut String, cursor_chars: &mut usize) -> bool {
    let edit = {
        let mut bounds: Vec<(usize, usize, &str)> = Vec::new();
        let mut byte_pos = 0usize;
        let mut char_pos = 0usize;
        for g in text.graphemes(true) {
            let g_chars = g.chars().count();
            bounds.push((byte_pos, char_pos, g));
            byte_pos += g.len();
            char_pos += g_chars;
        }
        let total_chars = char_pos;
        if bounds.len() < 2 {
            return false;
        }
        let cur = (*cursor_chars).min(total_chars);
        if cur == 0 {
            return false;
        }
        let cur_g_idx = bounds
            .iter()
            .position(|&(_, cp, _)| cp >= cur)
            .unwrap_or(bounds.len());
        let at_line_end = bounds
            .get(cur_g_idx)
            .is_none_or(|&(_, _, g)| g == "\n" || g == "\r\n");
        let left_idx_opt = if at_line_end {
            cur_g_idx.checked_sub(2)
        } else {
            cur_g_idx.checked_sub(1)
        };
        let Some(left_idx) = left_idx_opt else {
            return false;
        };
        let (Some(&(b1, _, g1)), Some(&(b2, _, g2))) =
            (bounds.get(left_idx), bounds.get(left_idx + 1))
        else {
            return false;
        };
        if g1 == "\n" || g1 == "\r\n" || g2 == "\n" || g2 == "\r\n" {
            return false;
        }
        let end_byte = b2 + g2.len();
        let mut swapped = String::with_capacity(g1.len() + g2.len());
        swapped.push_str(g2);
        swapped.push_str(g1);
        let end_chars = bounds
            .get(left_idx + 2)
            .map_or(total_chars, |&(_, cp, _)| cp);
        (b1, end_byte, end_chars, swapped)
    };
    text.replace_range(edit.0..edit.1, &edit.3);
    *cursor_chars = edit.2;
    true
}

fn buf_yank(
    text: &mut String,
    cursor_chars: &mut usize,
    kill_text: &str,
    opts: TextEditOptions,
) -> bool {
    if kill_text.is_empty() {
        return false;
    }
    let sanitized = if opts.multiline {
        kill_text.to_string()
    } else {
        sanitize_single_line(kill_text)
    };
    let bounded = match opts.max_bytes {
        Some(max) => {
            let remaining = max.saturating_sub(text.len());
            truncate_utf8_bytes(&sanitized, remaining)
        }
        None => sanitized.as_str(),
    };
    if bounded.is_empty() {
        return false;
    }
    buf_insert_str(text, cursor_chars, bounded);
    true
}

/// Apply a text-editing [`CommandId`] to `(text, cursor_chars)` using `kill_buf`.
pub(crate) fn apply_text_edit_command(
    text: &mut String,
    cursor_chars: &mut usize,
    kill_buf: &mut KillBuffer,
    id: CommandId,
    opts: TextEditOptions,
) -> TextEditOutcome {
    let mut changed = false;
    match id {
        CommandId::MoveLeft => {
            kill_buf.break_chain();
            *cursor_chars = prev_grapheme_char_pos(text, *cursor_chars);
        }
        CommandId::MoveRight => {
            kill_buf.break_chain();
            *cursor_chars = next_grapheme_char_pos(text, *cursor_chars);
        }
        CommandId::MoveWordLeft => {
            kill_buf.break_chain();
            buf_move_word_left(text, cursor_chars);
        }
        CommandId::MoveWordRight => {
            kill_buf.break_chain();
            buf_move_word_right(text, cursor_chars);
        }
        CommandId::MoveLineStart => {
            kill_buf.break_chain();
            buf_move_line_start(text, cursor_chars);
        }
        CommandId::MoveLineEnd => {
            kill_buf.break_chain();
            buf_move_line_end(text, cursor_chars);
        }
        CommandId::MoveInputStart => {
            kill_buf.break_chain();
            *cursor_chars = 0;
        }
        CommandId::MoveInputEnd => {
            kill_buf.break_chain();
            *cursor_chars = text.chars().count();
        }
        CommandId::Backspace => {
            kill_buf.break_chain();
            if *cursor_chars > 0 {
                buf_backspace(text, cursor_chars);
                changed = true;
            }
        }
        CommandId::DeleteChar => {
            kill_buf.break_chain();
            if *cursor_chars < text.chars().count() {
                buf_delete_char(text, *cursor_chars);
                changed = true;
            }
        }
        CommandId::DeleteWordBackward => {
            if let Some(killed) = buf_delete_word_backward(text, cursor_chars) {
                kill_buf.record(&killed, KillDirection::Backward);
                changed = true;
            }
        }
        CommandId::DeleteSubwordBackward => {
            if let Some(killed) = buf_delete_subword_backward(text, cursor_chars) {
                kill_buf.record(&killed, KillDirection::Backward);
                changed = true;
            }
        }
        CommandId::DeleteWordForward => {
            if let Some(killed) = buf_delete_word_forward(text, *cursor_chars) {
                kill_buf.record(&killed, KillDirection::Forward);
                changed = true;
            }
        }
        CommandId::KillLineEnd => {
            if let Some(killed) = buf_kill_line_end(text, *cursor_chars) {
                kill_buf.record(&killed, KillDirection::Forward);
                changed = true;
            }
        }
        CommandId::KillLineStart => {
            if let Some(killed) = buf_kill_line_start(text, cursor_chars) {
                kill_buf.record(&killed, KillDirection::Backward);
                changed = true;
            }
        }
        CommandId::ClearInput => {
            kill_buf.break_chain();
            if let Some(killed) = buf_clear(text, cursor_chars) {
                kill_buf.record(&killed, KillDirection::Backward);
                changed = true;
            }
        }
        CommandId::TransposeChars => {
            kill_buf.break_chain();
            changed = buf_transpose_chars(text, cursor_chars);
        }
        CommandId::Yank => {
            kill_buf.break_chain();
            changed = buf_yank(text, cursor_chars, &kill_buf.text, opts);
        }
        _ => {
            return TextEditOutcome {
                handled: false,
                changed: false,
            };
        }
    }
    TextEditOutcome {
        handled: true,
        changed,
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

pub(super) fn prev_grapheme_char_pos(text: &str, cursor_chars: usize) -> usize {
    let mut pos = 0usize;
    let mut prev = 0usize;
    for g in text.graphemes(true) {
        let next = pos + g.chars().count();
        if next >= cursor_chars {
            return if cursor_chars > pos { pos } else { prev };
        }
        prev = pos;
        pos = next;
    }
    prev
}

pub(super) fn next_grapheme_char_pos(text: &str, cursor_chars: usize) -> usize {
    let mut pos = 0usize;
    for g in text.graphemes(true) {
        let next = pos + g.chars().count();
        if next > cursor_chars {
            return next;
        }
        pos = next;
    }
    pos
}

pub(super) fn buf_backspace(text: &mut String, cursor_chars: &mut usize) {
    if *cursor_chars == 0 {
        return;
    }
    let prev_chars = prev_grapheme_char_pos(text, *cursor_chars);
    let end_byte = char_to_byte(text, *cursor_chars);
    let start_byte = char_to_byte(text, prev_chars);
    text.drain(start_byte..end_byte);
    *cursor_chars = prev_chars;
}

pub(super) fn buf_delete_char(text: &mut String, cursor_chars: usize) {
    let next_chars = next_grapheme_char_pos(text, cursor_chars);
    if next_chars <= cursor_chars {
        return;
    }
    let start_byte = char_to_byte(text, cursor_chars);
    let end_byte = char_to_byte(text, next_chars);
    text.drain(start_byte..end_byte);
}
