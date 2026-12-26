// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

#[test]
fn buffer_diff_handles_vs16_wide_chars_and_clearing_styled_wide_cells() {
    let area = Rect::new(0, 0, 10, 2);

    // 1. Writing a VS16 emoji clears trailing cell first, then repaints leading cell.
    let prev = Buffer::empty(area);
    let mut next = Buffer::empty(area);
    next.set_string(0, 0, "⚠️", Style::default());
    let diffs: Vec<(u16, u16, String)> = BufferDiff::new(&prev, &next)
        .map(|(x, y, c)| (x, y, c.symbol().to_string()))
        .collect();
    assert!(!diffs.is_empty());
    // Deferred leading cell is emitted after clearing trailing column.
    assert!(
        diffs
            .iter()
            .any(|(x, y, s)| *x == 0 && *y == 0 && s == "⚠️")
    );

    // 2. Identical wide CJK character is skipped cleanly without extra diffs.
    let mut p_cjk = Buffer::empty(area);
    let mut n_cjk = Buffer::empty(area);
    p_cjk.set_string(0, 0, "中", Style::default());
    n_cjk.set_string(0, 0, "中", Style::default());
    assert!(BufferDiff::new(&p_cjk, &n_cjk).next().is_none());

    // 3. Replacing a styled wide char (bg/modifier visible on blank) forces trailing refresh.
    let mut p_styled = Buffer::empty(area);
    p_styled.set_string(
        0,
        0,
        "中",
        Style::default()
            .bg(Color::Blue)
            .add_modifier(Modifier::UNDERLINED),
    );
    let mut n_narrow = Buffer::empty(area);
    n_narrow.set_string(0, 0, "ab", Style::default());
    let styled_diffs: Vec<(u16, u16)> = BufferDiff::new(&p_styled, &n_narrow)
        .map(|(x, y, _)| (x, y))
        .collect();
    assert!(styled_diffs.contains(&(0, 0)));
    assert!(styled_diffs.contains(&(1, 0)));

    // 4. ForcedWidth and Skip cell diff options.
    let prev_opt = Buffer::empty(area);
    let mut next_opt = Buffer::empty(area);
    if let Some(cell) = next_opt.cell_mut((0, 0)) {
        cell.set_symbol("x");
        cell.diff_option = CellDiffOption::Skip;
    }
    if let Some(cell) = next_opt.cell_mut((2, 0)) {
        cell.set_symbol("W");
        cell.diff_option = CellDiffOption::ForcedWidth(std::num::NonZeroU16::new(2).unwrap());
    }
    if let Some(cell) = next_opt.cell_mut((5, 0)) {
        cell.diff_option = CellDiffOption::AlwaysUpdate;
    }
    let opt_diffs: Vec<(u16, u16)> = BufferDiff::new(&prev_opt, &next_opt)
        .map(|(x, y, _)| (x, y))
        .collect();
    assert!(!opt_diffs.contains(&(0, 0)));
    assert!(opt_diffs.contains(&(2, 0)));
    assert!(opt_diffs.contains(&(5, 0)));
}

#[test]
#[should_panic(expected = "buffer areas must have the same x, y, and width")]
fn buffer_diff_panics_on_mismatched_width() {
    let a = Buffer::empty(Rect::new(0, 0, 5, 1));
    let b = Buffer::empty(Rect::new(0, 0, 6, 1));
    let _ = BufferDiff::new(&a, &b);
}
