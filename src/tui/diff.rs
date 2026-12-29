// SPDX-License-Identifier: GPL-2.0-or-later

//! Local replica of ratatui-core 0.1.2's `BufferDiff` with the fixes from upstream
//! PR #2686 (ratatui/ratatui#2686) for VS16 emoji rendering artifacts.
//!
//! Upstream merged the fix into `main` after the 0.1.2 release, so upgrading the
//! dependency does not help; this module keeps a patched copy of the iterator that
//! devacp uses instead of [`ratatui::buffer::Buffer::diff_iter`].
//!
//! The two cooperating defects fixed here (see FACTS.md):
//!
//! 1. The stock VS16 path emits trailing cells only when their symbol changed and
//!    never repaints the leading emoji cell afterwards, so a terminal that draws a
//!    VS16 cluster in one column keeps a stale column ("hole") next to the glyph.
//!    The patched path clears the reserved trailing columns first (`force: true`),
//!    then re-emits the deferred leading cell via `return self.next()`.
//! 2. The stock backend skips `MoveTo` whenever the previous cell was exactly one
//!    column to the left, ignoring that a wide glyph already advanced the cursor by
//!    two columns. [`crate::tui::render_pipeline`] compensates by inserting an empty
//!    separator cell before every VS16 glyph, which forces the backend to emit an
//!    explicit `MoveTo` right before the glyph is printed.

use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

/// A zero-allocation iterator over the differences between two buffers of the same width.
///
/// Yields `(x, y, &Cell)` tuples for each cell in `next` that differs from the corresponding cell
/// in `prev`. Handles multi-width characters (including VS16 emoji trailing cells) and
/// [`CellDiffOption`] directives.
#[derive(Debug)]
pub(crate) struct BufferDiff<'prev, 'next> {
    /// The next (current) buffer's cells.
    next: &'next [Cell],
    /// The previous buffer's cells.
    prev: &'prev [Cell],
    /// Buffer width (for `pos_of` calculation).
    area: Rect,
    /// Current position in the flat cell array.
    pos: usize,
    /// Tracks trailing cells and a leading cell that may be deferred until after they are cleared.
    trailing: Option<TrailingState>,
}

/// Tracks pending trailing-cell yields when a wide character is followed by narrower content.
#[derive(Debug)]
struct TrailingState {
    next_index: usize,
    end: usize,
    /// When `true`, all cells in the trailing range are emitted unconditionally: the previous
    /// wide character's style was visible on blank cells, so the terminal may show stale style
    /// there and every trailing cell must be refreshed.
    ///
    /// When `false`, only cells whose symbol changed are emitted.
    force: bool,
    /// Leading cell to repaint after its trailing cells have been processed.
    deferred_leading_cell: Option<usize>,
}

/// Modifiers that are visually apparent on a blank (space) cell.
const VISIBLE_ON_BLANK: Modifier = Modifier::REVERSED
    .union(Modifier::UNDERLINED)
    .union(Modifier::SLOW_BLINK)
    .union(Modifier::RAPID_BLINK)
    .union(Modifier::CROSSED_OUT);

impl<'prev, 'next> BufferDiff<'prev, 'next> {
    /// Creates a new iterator over the differences between `prev` and `next` terminal cells.
    ///
    /// Heights may differ; the iterator uses the minimum of the two.
    ///
    /// # Panics
    ///
    /// Panics if the buffers have different `x`, `y`, or `width` values.
    pub(crate) fn new(prev: &'prev Buffer, next: &'next Buffer) -> Self {
        assert!(
            prev.area.x == next.area.x
                && prev.area.y == next.area.y
                && prev.area.width == next.area.width,
            "buffer areas must have the same x, y, and width: prev={:?}, next={:?}",
            prev.area,
            next.area,
        );

        let mut area = prev.area;
        area.height = area.height.min(next.area.height);

        Self {
            next: &next.content,
            prev: &prev.content,
            area,
            pos: 0,
            trailing: None,
        }
    }

    /// Converts a flat index to (x, y) coordinates.
    const fn pos_of(&self, index: usize) -> (u16, u16) {
        let w = self.area.width as usize;

        let x = index % w + self.area.x as usize;
        let y = index / w + self.area.y as usize;

        (x as u16, y as u16)
    }
}

impl<'next> Iterator for BufferDiff<'_, 'next> {
    type Item = (u16, u16, &'next Cell);

    fn next(&mut self) -> Option<Self::Item> {
        let len = self.next.len().min(self.prev.len());

        // First, yield any pending trailing cells.
        if let Some(TrailingState {
            next_index,
            end,
            force,
            deferred_leading_cell,
        }) = &mut self.trailing
        {
            while *next_index < *end {
                let j = *next_index;
                let Some(next_cell) = self.next.get(j) else {
                    break;
                };
                // Advance past this cell; if it is wide, also skip its own trailing column
                // so the main loop does not emit a spurious EMPTY write over it.
                let cell_width = next_cell.cell_width().max(1) as usize;
                *next_index += cell_width;
                *end = (*end).max(*next_index).min(len);

                if !is_skip(next_cell)
                    && (*force
                        || self
                            .prev
                            .get(j)
                            .is_none_or(|prev_cell| prev_cell.symbol() != next_cell.symbol()))
                {
                    let (tx, ty) = self.pos_of(j);
                    return Some((tx, ty, next_cell));
                }
            }

            // Resume after the wide glyph, repainting its deferred leading cell first.
            self.pos = *end;
            let deferred_leading_cell = deferred_leading_cell.take();
            self.trailing = None;
            if let Some(i) = deferred_leading_cell
                && let Some(cell) = self.next.get(i)
            {
                let (x, y) = self.pos_of(i);
                return Some((x, y, cell));
            }
        }

        let w = usize::from(self.area.width);
        if w == 0 {
            return None;
        }

        while self.pos < len {
            let i = self.pos;
            self.pos += 1;
            let row_end = ((i / w) + 1).saturating_mul(w).min(len);

            let (Some(current), Some(previous)) = (self.next.get(i), self.prev.get(i)) else {
                break;
            };

            match current.diff_option {
                CellDiffOption::Skip => {}
                _ if is_skip(current) => {}

                CellDiffOption::ForcedWidth(width) => {
                    self.pos = self
                        .pos
                        .saturating_add(width.get().saturating_sub(1) as usize);
                    if current != previous {
                        let (x, y) = self.pos_of(i);
                        return Some((x, y, current));
                    }
                }
                CellDiffOption::None | CellDiffOption::AlwaysUpdate => {
                    // If the current cell is multi-width, ensure the trailing cells are
                    // explicitly cleared when they previously contained non-blank content.
                    // Some terminals do not reliably clear the trailing cell(s) when printing
                    // a wide grapheme, which can result in visual artifacts (e.g., leftover
                    // characters). Emitting an explicit update for the trailing cells avoids
                    // this.
                    let cell_width = current.cell_width() as usize;
                    if matches!(current.diff_option, CellDiffOption::None) && current == previous {
                        // Equal cells still need to account for multi-width skip.
                        self.pos += cell_width.saturating_sub(1);
                        continue;
                    }

                    let previous_width = previous.cell_width() as usize;

                    // Work around terminals that fail to clear the trailing cell of certain
                    // emoji presentation sequences (those containing VS16 / U+FE0F).
                    // Only emit explicit clears for such sequences to avoid bloating diffs
                    // for standard wide characters (e.g., CJK), which terminals handle well.
                    let contains_vs16 =
                        cell_width > 1 && current.symbol().chars().any(|c| c == '\u{FE0F}');

                    if contains_vs16 {
                        // Clear reserved columns first so they cannot overwrite the uncertain-width
                        // glyph, then repaint the leading cell (PR #2686).
                        let trailing_end = (i + cell_width).min(row_end);
                        self.trailing = Some(TrailingState {
                            next_index: i + 1,
                            end: trailing_end,
                            force: true,
                            deferred_leading_cell: Some(i),
                        });
                        // Recurses once and returns the deferred leading cell.
                        return self.next();
                    } else if cell_width > 1 {
                        self.pos += cell_width.saturating_sub(1);
                    } else if previous_width > cell_width
                        && previous_style_is_visible_on_blank(previous)
                    {
                        // The previous wide character's style is visible on blank cells, so the
                        // terminal may still show it on the trailing columns even after the
                        // character is replaced. Force-emit every cell in the trailing range to
                        // refresh the terminal regardless of whether the buffer content changed.
                        self.trailing = Some(TrailingState {
                            next_index: i + 1,
                            end: (i + previous_width).min(row_end),
                            force: true,
                            deferred_leading_cell: None,
                        });
                    } else {
                        // single-width character, no position adjustment needed
                    }

                    let (x, y) = self.pos_of(i);
                    return Some((x, y, current));
                }
            }
        }

        None
    }
}

/// Returns `true` if this cell should be skipped during diffing.
pub(crate) const fn is_skip(cell: &Cell) -> bool {
    matches!(cell.diff_option, CellDiffOption::Skip)
}

/// Returns `true` if the previous cell's style would be visible on a blank cell.
fn previous_style_is_visible_on_blank(cell: &Cell) -> bool {
    cell.bg != Color::Reset || cell.modifier.intersects(VISIBLE_ON_BLANK)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_diff.rs"]
mod tests;
