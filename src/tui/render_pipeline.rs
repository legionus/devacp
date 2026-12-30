// SPDX-License-Identifier: GPL-2.0-or-later

//! Custom render pipeline that replaces ratatui's stock buffer diff with the
//! local [`BufferDiff`](crate::tui::diff::BufferDiff) carrying the upstream
//! PR #2686 fixes for VS16 emoji rendering artifacts (see FACTS.md).
//!
//! `Terminal::draw` cannot be used because it hardcodes the stock
//! `Buffer::diff_iter` internally. This wrapper reproduces the stock render
//! pass (`Terminal::try_draw`) step by step, but computes the diff with the
//! patched iterator:
//!
//! 1. `Terminal::autoresize` (resizes buffers and clears the screen on change)
//! 2. render the frame into the current buffer
//! 3. copy the rendered buffer into a reused scratch buffer and diff it
//!    against the previous frame's buffer
//! 4. send the diff to the backend
//! 5. apply the cursor position requested by the render pass
//! 6. swap buffers and flush the backend
//!
//! The cursor position cannot be read back from `Frame` (its field is
//! `pub(crate)`), so the render callback reports it out-of-band through
//! [`AppState::cursor_pos`](crate::tui::app::AppState::cursor_pos) and the
//! caller passes it to [`FixedDiffTerminal::draw`].

use crate::tui::diff::{BufferDiff, is_skip};
use ratatui::backend::{Backend, ClearType};
use ratatui::buffer::{Buffer, Cell, CellWidth};
use ratatui::layout::Position;
use ratatui::{Frame, Terminal};

/// Copy `src` into `dst` while reusing `dst.content`'s existing allocation.
fn copy_buffer_reusing_alloc(dst: &mut Buffer, src: &Buffer) {
    dst.area = src.area;
    dst.content.clone_from(&src.content);
}

/// A wrapper around [`Terminal`] that renders through the patched
/// [`BufferDiff`](crate::tui::diff::BufferDiff) instead of the stock diff.
pub(crate) struct FixedDiffTerminal<B: Backend> {
    terminal: Terminal<B>,
    /// Previous frame's buffer, reused as the diff baseline across frames.
    prev_buffer: Buffer,
    /// Scratch buffer receiving the current frame before swapping with `prev_buffer`.
    curr_buffer: Buffer,
    /// Whether `prev_buffer` holds a valid baseline; `false` forces a full redraw.
    prev_valid: bool,
}

impl<B: Backend> FixedDiffTerminal<B> {
    /// Creates a new wrapper around a terminal.
    pub(crate) fn new(terminal: Terminal<B>) -> Self {
        Self {
            terminal,
            prev_buffer: Buffer::default(),
            curr_buffer: Buffer::default(),
            prev_valid: false,
        }
    }

    /// Renders one frame using the patched buffer diff.
    ///
    /// The render callback returns the cursor position to apply after the diff
    /// is sent to the backend; `None` hides the cursor. Mirrors the cursor
    /// handling of `Terminal::try_draw`.
    pub(crate) fn draw<F>(&mut self, render_callback: F) -> Result<(), B::Error>
    where
        F: FnOnce(&mut Frame) -> Option<Position>,
    {
        // Step 1: autoresize. `Terminal::size()` queries the OS backend (which
        // already reports the new dimensions), whereas `current_buffer_mut().area`
        // holds ratatui's cached buffer dimensions before resize. When `autoresize()`
        // resizes buffers it clears the terminal screen, so `prev_buffer` is stale
        // and must be invalidated to force a full redraw.
        let area_before = self.terminal.current_buffer_mut().area;
        self.terminal.autoresize()?;
        let area_after = self.terminal.current_buffer_mut().area;
        if area_after != area_before || (self.prev_valid && self.prev_buffer.area != area_after) {
            self.prev_valid = false;
        }

        // Step 2: render into the current buffer and get the cursor position.
        let cursor_position = {
            let mut frame = self.terminal.get_frame();
            render_callback(&mut frame)
        };

        // Step 3: copy the rendered buffer into our reused scratch buffer.
        copy_buffer_reusing_alloc(&mut self.curr_buffer, self.terminal.current_buffer_mut());

        // Step 4: send the diff (or every cell on the first frame / after a
        // resize / after invalidate) to the backend.
        if self.prev_valid {
            let updates = BufferDiff::new(&self.prev_buffer, &self.curr_buffer);
            self.terminal.backend_mut().draw(updates)?;
        } else {
            let updates = full_redraw_updates(&self.curr_buffer);
            self.terminal.backend_mut().draw(updates.into_iter())?;
        }

        // Step 5: apply the cursor position requested by the render pass.
        match cursor_position {
            None => self.terminal.hide_cursor()?,
            Some(pos) => {
                self.terminal.show_cursor()?;
                self.terminal.set_cursor_position(pos)?;
            }
        }

        // Step 6: swap buffers and flush the backend's output buffer.
        self.terminal.swap_buffers();
        std::mem::swap(&mut self.prev_buffer, &mut self.curr_buffer);
        self.prev_valid = true;
        self.terminal.backend_mut().flush()
    }

    /// Marks the previous-frame diff baseline as stale so the next `draw()`
    /// repaints every cell in place without clearing the screen first.
    pub(crate) fn invalidate(&mut self) {
        self.prev_valid = false;
    }

    /// Clears the terminal screen and forces a full redraw on the next frame.
    ///
    /// Deliberately avoids [`Terminal::clear`], which snapshots the backend
    /// cursor position via a DSR (`ESC[6n`) round-trip. Terminals that do not
    /// answer the query in time make that call fail (and, with it, any action
    /// that clears after resuming from an external program such as the git
    /// diff pager). Clearing the region directly is enough here: invalidating
    /// `prev_buffer` forces every cell to be redrawn on the next frame anyway.
    pub(crate) fn clear(&mut self) -> Result<(), B::Error> {
        self.terminal.backend_mut().clear_region(ClearType::All)?;
        self.prev_valid = false;
        Ok(())
    }
}

fn full_redraw_updates(buf: &Buffer) -> Vec<(u16, u16, &Cell)> {
    let area = buf.area;
    let w = area.width as usize;
    let h = area.height as usize;
    let mut updates = Vec::with_capacity(area.area() as usize);
    for y in 0..h {
        let row_start = y * w;
        let row_end = row_start + w;
        let mut x = 0usize;
        while x < w {
            let idx = row_start + x;
            let Some(cell) = buf.content.get(idx) else {
                break;
            };
            if is_skip(cell) {
                x += 1;
                continue;
            }
            let cell_width = (cell.cell_width() as usize).max(1);
            let contains_vs16 = cell_width > 1 && cell.symbol().chars().any(|c| c == '\u{FE0F}');
            if contains_vs16 {
                // Clear reserved trailing columns first, then repaint the leading
                // cell so wide VS16 clusters render cleanly, matching BufferDiff.
                let trailing_end = (idx + cell_width).min(row_end);
                let mut tx = x + 1;
                while row_start + tx < trailing_end {
                    let Some(tcell) = buf.content.get(row_start + tx) else {
                        break;
                    };
                    if !is_skip(tcell) {
                        updates.push((area.x + tx as u16, area.y + y as u16, tcell));
                    }
                    tx += (tcell.cell_width() as usize).max(1);
                }
                updates.push((area.x + x as u16, area.y + y as u16, cell));
                x = trailing_end - row_start;
            } else {
                updates.push((area.x + x as u16, area.y + y as u16, cell));
                x += cell_width;
            }
        }
    }
    updates
}

#[cfg(test)]
#[path = "../../tests/unit/tui_render_pipeline.rs"]
mod tests;
