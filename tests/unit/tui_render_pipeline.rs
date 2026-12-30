// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::theme::Theme;
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedUpdate {
    x: u16,
    y: u16,
    symbol: String,
    bg: Color,
}

#[derive(Debug)]
struct RecordingBackend {
    size: Size,
    cursor: Position,
    updates: Vec<Vec<RecordedUpdate>>,
    clear_calls: usize,
}

impl RecordingBackend {
    fn new(width: u16, height: u16) -> Self {
        Self {
            size: Size::new(width, height),
            cursor: Position::ORIGIN,
            updates: Vec::new(),
            clear_calls: 0,
        }
    }

    fn last_updates(&self) -> &[RecordedUpdate] {
        self.updates.last().map(Vec::as_slice).unwrap_or(&[])
    }
}

impl Backend for RecordingBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let batch = content
            .map(|(x, y, cell)| RecordedUpdate {
                x,
                y,
                symbol: cell.symbol().to_string(),
                bg: cell.bg,
            })
            .collect();
        self.updates.push(batch);
        Ok(())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.cursor)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.cursor = position.into();
        Ok(())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_calls += 1;
        Ok(())
    }

    fn clear_region(&mut self, _clear_type: ClearType) -> io::Result<()> {
        self.clear_calls += 1;
        Ok(())
    }

    fn size(&self) -> io::Result<Size> {
        Ok(self.size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize {
            columns_rows: self.size,
            pixels: Size::ZERO,
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn paint_sample_screen(frame: &mut Frame, theme: &Theme) -> Option<Position> {
    let area = frame.area();
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(theme.chat_bg.color())),
        area,
    );
    let mut lines = Vec::with_capacity(area.height as usize);
    for y in 0..area.height {
        let mut spans = vec![
            Span::styled(" ", Style::default().bg(theme.chat_user_gutter.color())),
            Span::raw(" "),
            Span::raw(format!("msg line {y}")),
        ];
        if area.width > 0 {
            let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            let gap = (area.width as usize).saturating_sub(used + 1);
            if gap > 0 {
                spans.push(Span::raw(" ".repeat(gap)));
            }
            spans.push(Span::styled(
                "█",
                Style::default().fg(theme.ui_muted.color()),
            ));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
    None
}

#[test]
fn height_resize_forces_full_redraw_of_gutter_background_and_scrollbar() {
    let theme = Theme::default();
    let backend = RecordingBackend::new(24, 6);
    let mut term = FixedDiffTerminal::new(Terminal::new(backend).unwrap());

    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert_eq!(term.terminal.backend().last_updates().len(), 24 * 6);

    // Same width, changed height: Terminal::autoresize clears the screen, so
    // the diff baseline must be dropped and every cell in the new frame repainted
    // (including gutter col 0, background spaces, and right scrollbar col width - 1).
    let clears_before = term.terminal.backend().clear_calls;
    term.terminal.backend_mut().size = Size::new(24, 8);
    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();

    let b = term.terminal.backend();
    assert!(
        b.clear_calls > clears_before,
        "autoresize must have cleared screen"
    );
    let updates = b.last_updates();
    assert_eq!(updates.len(), 24 * 8);
    assert!(
        updates
            .iter()
            .any(|u| u.x == 0 && u.y == 0 && u.bg == theme.chat_user_gutter.color()),
        "gutter column 0 on row 0 was not repainted"
    );
    assert!(
        updates
            .iter()
            .any(|u| u.x == 20 && u.y == 0 && u.bg == theme.chat_bg.color()),
        "background padding space on row 0 was not repainted"
    );
    assert!(
        updates
            .iter()
            .any(|u| u.x == 23 && u.y == 0 && u.symbol == "█"),
        "scrollbar column on row 0 was not repainted"
    );
}

#[test]
fn width_resize_does_not_panic_and_forces_full_redraw() {
    let theme = Theme::default();
    let backend = RecordingBackend::new(24, 6);
    let mut term = FixedDiffTerminal::new(Terminal::new(backend).unwrap());

    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();

    term.terminal.backend_mut().size = Size::new(30, 6);
    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert_eq!(term.terminal.backend().last_updates().len(), 30 * 6);
}

#[test]
fn invalidate_forces_full_in_place_redraw_without_clear() {
    let theme = Theme::default();
    let backend = RecordingBackend::new(20, 5);
    let mut term = FixedDiffTerminal::new(Terminal::new(backend).unwrap());

    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert_eq!(term.terminal.backend().last_updates().len(), 20 * 5);

    // Identical second frame emits 0 diff updates.
    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert_eq!(term.terminal.backend().last_updates().len(), 0);

    // Invalidating baseline repaints every cell in place without clearing first.
    let clears_before = term.terminal.backend().clear_calls;
    term.invalidate();
    term.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    let b = term.terminal.backend();
    assert_eq!(b.clear_calls, clears_before);
    assert_eq!(b.last_updates().len(), 20 * 5);
}

#[test]
fn full_redraw_respects_wide_and_vs16_cells() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 8, 1));
    buf.set_string(0, 0, "界", Style::default());
    buf.set_string(3, 0, "⚙️", Style::default());

    let updates = full_redraw_updates(&buf);
    let coords: Vec<(u16, u16, &str)> = updates
        .iter()
        .map(|&(x, y, c)| (x, y, c.symbol()))
        .collect();

    // Standard wide glyph at x=0 occupies x=0..=1: trailing column 1 is skipped.
    assert!(
        !coords.iter().any(|&(x, _, _)| x == 1),
        "coords: {coords:?}"
    );
    assert!(coords.contains(&(0, 0, "界")), "coords: {coords:?}");

    // VS16 glyph at x=3 emits its trailing column (x=4) BEFORE the leading cell (x=3).
    let pos_trail = coords.iter().position(|&(x, _, _)| x == 4).unwrap();
    let pos_lead = coords
        .iter()
        .position(|&(x, _, sym)| x == 3 && sym == "⚙️")
        .unwrap();
    assert!(pos_trail < pos_lead, "coords: {coords:?}");
}

#[test]
fn fixed_diff_terminal_reuses_buffer_allocations_across_frames() {
    let backend = RecordingBackend::new(20, 6);
    let term = Terminal::new(backend).unwrap();
    let mut fixed = FixedDiffTerminal::new(term);
    let theme = Theme::default();

    fixed.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    fixed.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    let ptr_a = fixed.prev_buffer.content.as_ptr();
    let ptr_b = fixed.curr_buffer.content.as_ptr();
    let cap_a = fixed.prev_buffer.content.capacity();
    let cap_b = fixed.curr_buffer.content.capacity();
    assert!(cap_a > 0 && cap_b > 0);

    // Third steady-state frame swaps the two existing allocations with no reallocation.
    fixed.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert_eq!(fixed.prev_buffer.content.as_ptr(), ptr_b);
    assert_eq!(fixed.curr_buffer.content.as_ptr(), ptr_a);
    assert_eq!(fixed.prev_buffer.content.capacity(), cap_b);
    assert_eq!(fixed.curr_buffer.content.capacity(), cap_a);

    // invalidate() forces a full redraw without discarding buffer capacity.
    fixed.invalidate();
    assert!(!fixed.prev_valid);
    assert_eq!(fixed.prev_buffer.content.capacity(), cap_b);
    fixed.draw(|f| paint_sample_screen(f, &theme)).unwrap();
    assert!(fixed.prev_valid);
    assert_eq!(fixed.terminal.backend().last_updates().len(), 20 * 6);
}
