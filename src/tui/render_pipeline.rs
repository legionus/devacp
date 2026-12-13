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
//! 3. clone the rendered buffer and diff it against the previous frame's clone
//! 4. send the diff to the backend
//! 5. apply the cursor position requested by the render pass
//! 6. swap buffers and flush the backend
//!
//! The cursor position cannot be read back from `Frame` (its field is
//! `pub(crate)`), so the render callback reports it out-of-band through
//! [`AppState::cursor_pos`](crate::tui::app::AppState::cursor_pos) and the
//! caller passes it to [`FixedDiffTerminal::draw`].

use crate::tui::diff::BufferDiff;
use ratatui::backend::{Backend, ClearType};
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::{Frame, Terminal};

/// A wrapper around [`Terminal`] that renders through the patched
/// [`BufferDiff`](crate::tui::diff::BufferDiff) instead of the stock diff.
pub struct FixedDiffTerminal<B: Backend> {
    terminal: Terminal<B>,
    /// Clone of the previous frame's buffer, used as the diff baseline.
    /// `None` forces a full redraw of every cell on the next frame.
    prev_buffer: Option<Buffer>,
}

impl<B: Backend> FixedDiffTerminal<B> {
    /// Creates a new wrapper around a terminal.
    pub fn new(terminal: Terminal<B>) -> Self {
        Self {
            terminal,
            prev_buffer: None,
        }
    }

    /// Renders one frame using the patched buffer diff.
    ///
    /// The render callback returns the cursor position to apply after the diff
    /// is sent to the backend; `None` hides the cursor. Mirrors the cursor
    /// handling of `Terminal::try_draw`.
    pub fn draw<F>(&mut self, render_callback: F) -> Result<(), B::Error>
    where
        F: FnOnce(&mut Frame) -> Option<Position>,
    {
        // Step 1: autoresize. On a size change ratatui clears the screen and
        // resets its back buffer, so the previous frame's clone is stale and
        // must be dropped to force a full redraw.
        let area_before = self.terminal.size()?;
        self.terminal.autoresize()?;
        if self.terminal.size()? != area_before {
            self.prev_buffer = None;
        }

        // Step 2: render into the current buffer and get the cursor position.
        let cursor_position = {
            let mut frame = self.terminal.get_frame();
            render_callback(&mut frame)
        };

        // Step 3: clone the rendered buffer as the new diff baseline.
        let current_buffer = self.terminal.current_buffer_mut().clone();

        // Step 4: send the diff (or every cell on the first frame / after a
        // resize) to the backend.
        match &self.prev_buffer {
            Some(prev) => {
                let updates = BufferDiff::new(prev, &current_buffer);
                self.terminal.backend_mut().draw(updates)?;
            }
            None => {
                let area = current_buffer.area;
                let mut updates = Vec::with_capacity(area.area() as usize);
                for y in 0..area.height {
                    for x in 0..area.width {
                        let idx = (y * area.width + x) as usize;
                        updates.push((x, y, &current_buffer.content[idx]));
                    }
                }
                self.terminal.backend_mut().draw(updates.into_iter())?;
            }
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
        self.prev_buffer = Some(current_buffer);
        self.terminal.backend_mut().flush()
    }

    /// Clears the terminal screen and forces a full redraw on the next frame.
    ///
    /// Deliberately avoids [`Terminal::clear`], which snapshots the backend
    /// cursor position via a DSR (`ESC[6n`) round-trip. Terminals that do not
    /// answer the query in time make that call fail (and, with it, any action
    /// that clears after resuming from an external program such as the git
    /// diff pager). Clearing the region directly is enough here: dropping
    /// `prev_buffer` forces every cell to be redrawn on the next frame anyway.
    pub fn clear(&mut self) -> Result<(), B::Error> {
        self.terminal.backend_mut().clear_region(ClearType::All)?;
        self.prev_buffer = None;
        Ok(())
    }
}