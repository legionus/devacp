// SPDX-License-Identifier: GPL-2.0-or-later

//! Ratatui presentation layer dispatching chat, index, and modal rendering.

mod chat;
mod index;
mod input_box;
mod modals;

pub(crate) use chat::gutter_line;
use chat::render_chat;
use index::render_index;
use input_box::{
    InputBoxLayout, InputBoxSpec, measure_input_box, minibuffer_prefix, render_command_popup,
    render_input_box, render_minibuffer_row, render_popup_anchor,
};
use modals::render_modal;

pub(super) use crate::acp::types::{PlanContent, PlanPriority, PlanState};
pub(super) use crate::config::MessageFormat;
pub(super) use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
#[cfg(test)]
pub(crate) use crate::status_bar::format_compact_tokens;
pub(super) use crate::status_bar::{IndexStatusBarContext, StatusBarContext, fg_style};
pub(super) use crate::theme::Theme;
pub(super) use crate::tool_display::{
    DiffPreviewLine, DisplayTone, SearchCallDisplay, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
    format_generic_json_summary, parse_search_call_display_from_obj,
};
pub(super) use crate::tui::app::{
    ActiveModal, AppState, ChatFocus, ChatItem, InputViewport, MemoryEditorField,
    MemoryEditorState, MinibufferKind, PlanBannerMode, TextBuffer, compact_json_preview,
    display_tool_title,
};
pub(super) use crate::tui::index::{AppView, IndexMode};
pub(super) use crate::tui::markdown::render_markdown_lines;
pub(super) use crate::tui::text_width::{
    WrappedTextLayout, display_width, render_editor_line_text, wrap_editor_text, wrap_plain_lines,
    wrap_plain_lines_indexed,
};
pub(super) use crate::tui::transcript_cache::{CachedBlock, TranscriptRenderCache};
pub(super) use crate::util::{format_duration_compact, format_unix_datetime, truncate_chars};
pub(super) use ratatui::Frame;
pub(super) use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
pub(super) use ratatui::style::{Color, Modifier, Style};
pub(super) use ratatui::text::{Line, Span, Text};
pub(super) use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, Wrap,
};
pub(super) use std::path::Path;

pub(super) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(super) fn spinner_frame(tick: usize) -> &'static str {
    SPINNER_FRAMES
        .get(tick % SPINNER_FRAMES.len())
        .copied()
        .unwrap_or("⠋")
}

pub(crate) fn render(frame: &mut Frame, app: &mut AppState) {
    // The custom render pipeline reads the cursor position out-of-band after
    // rendering (Frame::cursor_position is not publicly readable), so reset
    // the field here and let the render pass fill it.
    app.cursor_pos = None;
    let area = frame.area();
    match app.view {
        AppView::Index => render_index(frame, area, app),
        AppView::Chat => render_chat(frame, area, app),
    }

    if app.modal.is_some() {
        render_modal(frame, area, app);
    }
}

pub(super) fn append_right_aligned_span(
    spans: &mut Vec<Span<'static>>,
    left_width: usize,
    width: usize,
    label: String,
    color: Color,
) {
    let right_width = display_width(&label);
    let gap = width.saturating_sub(left_width + right_width).max(1);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(label, fg_style(color)));
}

pub(super) fn spans_width(spans: &[Span<'_>]) -> u16 {
    let total: usize = spans
        .iter()
        .map(|s| display_width(s.content.as_ref()))
        .sum();
    u16::try_from(total).unwrap_or(u16::MAX)
}

pub(super) fn render_status_sections(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    mut sections: Vec<Vec<Span<'static>>>,
) {
    // Paint the status-bar background first; section spans keep their own fg.
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(theme.status_bar_bg.color())),
        area,
    );
    match sections.len() {
        0 => {}
        1 => {
            let left = sections.pop().unwrap_or_default();
            frame.render_widget(Paragraph::new(Line::from(left)), area);
        }
        2 => {
            let right = sections.pop().unwrap_or_default();
            let left = sections.pop().unwrap_or_default();
            let right_w = spans_width(&right).min(area.width);
            let [left_area, right_area] = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(right_w)])
                .areas(area);
            frame.render_widget(Paragraph::new(Line::from(left)), left_area);
            frame.render_widget(Paragraph::new(Line::from(right)), right_area);
        }
        _ => {
            let widths: Vec<usize> = sections.iter().map(|s| spans_width(s) as usize).collect();
            let total_w: usize = widths.iter().sum();
            let area_w = area.width as usize;
            if total_w <= area_w {
                let rem = area_w - total_w;
                let gaps = sections.len() - 1;
                let base_gap = rem / gaps;
                let extra = rem % gaps;
                let mut combined = Vec::new();
                for (i, sec) in sections.into_iter().enumerate() {
                    if i > 0 {
                        let pad = base_gap + usize::from(i - 1 < extra);
                        if pad > 0 {
                            combined.push(Span::raw(" ".repeat(pad)));
                        }
                    }
                    combined.extend(sec);
                }
                frame.render_widget(Paragraph::new(Line::from(combined)), area);
            } else {
                let right = sections.pop().unwrap_or_default();
                let left: Vec<Span<'static>> = sections.into_iter().flatten().collect();
                let right_w = spans_width(&right).min(area.width);
                let [left_area, right_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(0), Constraint::Length(right_w)])
                    .areas(area);
                frame.render_widget(Paragraph::new(Line::from(left)), left_area);
                frame.render_widget(Paragraph::new(Line::from(right)), right_area);
            }
        }
    }
}

/// Render a borderless floating panel: clear the area, fill it with the
/// theme popup background, and draw an accent-colored title row at the top.
/// A one-column accent bar runs down the left edge (followed by one spacer
/// column) so the panel stays visually distinct from same-colored backgrounds
/// underneath. Returns the content rect below the title row, inset past the
/// accent bar (empty when the panel is too small to show anything).
pub(super) fn render_panel(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    title: &str,
    accent: Color,
) -> Rect {
    frame.render_widget(Clear, area);

    let bg = theme.modal_bg.color();
    // Paint the whole panel background first so every column (including the
    // spacer next to the accent bar) uses the window background color.
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(bg)),
        area,
    );
    // Accent bar on the left edge; content starts two columns later, leaving
    // one background-colored spacer column between bar and text.
    let bar = Rect {
        x: area.x,
        y: area.y,
        width: 1.min(area.width),
        height: area.height,
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(bar.height as usize))))
            .style(Style::default().bg(accent)),
        bar,
    );

    let text_x = area.x.saturating_add(2);
    let text_width = area.width.saturating_sub(2);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(title, text_width as usize),
            fg_style(accent).add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(bg)),
        Rect {
            x: text_x,
            y: area.y,
            width: text_width,
            height: 1,
        },
    );
    if area.height < 2 || text_width == 0 {
        return Rect::default();
    }
    let content = Rect {
        x: text_x,
        y: area.y + 1,
        width: text_width,
        height: area.height - 1,
    };
    frame.render_widget(Paragraph::new(" ").style(Style::default().bg(bg)), content);
    content
}

pub(super) fn plan_status_mark(status: Option<&str>, theme: &Theme) -> (&'static str, Color) {
    match status {
        Some("completed") => ("[x]", theme.status_ok.color()),
        Some("in_progress") => ("[~]", theme.status_running.color()),
        _ => ("[ ]", theme.ui_muted.color()),
    }
}

pub(super) fn plan_priority_tag(
    priority: Option<PlanPriority>,
    theme: &Theme,
) -> Option<(String, Color)> {
    priority.map(|p| {
        let color = match p {
            PlanPriority::High => theme.status_error.color(),
            PlanPriority::Medium => theme.status_running.color(),
            PlanPriority::Low => theme.ui_muted.color(),
        };
        (format!("[{}] ", p.label()), color)
    })
}

pub(super) fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    // Keep a margin around the panel so it never touches the screen edges.
    let inner = Rect {
        x: r.x.saturating_add(2),
        y: r.y.saturating_add(1),
        width: r.width.saturating_sub(4),
        height: r.height.saturating_sub(2),
    };
    if inner.width == 0 || inner.height == 0 {
        return Rect::default();
    }
    let [_, center_v, _] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .areas(inner);
    let [_, center, _] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .areas(center_v);
    center
}

/// Lowercase-fold a search needle into Unicode scalar values for
/// case-insensitive substring matching.
pub(crate) fn fold_search_needle(needle: &str) -> Vec<char> {
    needle.chars().flat_map(char::to_lowercase).collect()
}

/// Find non-overlapping case-insensitive matches of `needle_folded` inside
/// `orig_chars`, returning `(start_char, end_char)` ranges indexed into
/// `orig_chars`.
pub(crate) fn find_case_insensitive_matches(
    orig_chars: &[char],
    needle_folded: &[char],
) -> Vec<(usize, usize)> {
    let nlen = needle_folded.len();
    if nlen == 0 {
        return Vec::new();
    }
    let mut folded: Vec<(usize, char)> = Vec::with_capacity(orig_chars.len());
    for (idx, &ch) in orig_chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            folded.push((idx, lc));
        }
    }
    if folded.len() < nlen {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    let mut min_orig = 0usize;
    while pos + nlen <= folded.len() {
        let Some(start_orig) = folded.get(pos).map(|(i, _)| *i) else {
            break;
        };
        if start_orig < min_orig {
            pos += 1;
            continue;
        }
        let matched = folded.get(pos..pos + nlen).is_some_and(|slice| {
            slice
                .iter()
                .zip(needle_folded.iter())
                .all(|((_, a), b)| a == b)
        });
        if matched {
            let end_orig = folded
                .get(pos + nlen - 1)
                .map(|(i, _)| i.saturating_add(1))
                .unwrap_or(orig_chars.len());
            ranges.push((start_orig, end_orig));
            min_orig = end_orig;
            pos += nlen;
        } else {
            pos += 1;
        }
    }
    ranges
}

/// Return whether `text` contains at least one case-insensitive match for
/// `needle_folded`, using the same Unicode folding rules as highlighting.
pub(crate) fn contains_case_insensitive(text: &str, needle_folded: &[char]) -> bool {
    if needle_folded.is_empty() {
        return false;
    }
    let orig_chars: Vec<char> = text.chars().collect();
    !find_case_insensitive_matches(&orig_chars, needle_folded).is_empty()
}

/// Append `orig_chars[slice_range]` as styled spans, highlighting any
/// overlapping `(start, end)` ranges from `matches` with `match_style`.
pub(super) fn append_highlighted_char_slice(
    spans: &mut Vec<Span<'static>>,
    orig_chars: &[char],
    slice_range: std::ops::Range<usize>,
    matches: &[(usize, usize)],
    base_style: Style,
    match_style: Style,
) {
    let slice_start = slice_range.start.min(orig_chars.len());
    let slice_end = slice_range.end.min(orig_chars.len());
    if slice_start >= slice_end {
        return;
    }
    let mut cursor = slice_start;
    for &(m_start, m_end) in matches {
        if m_end <= cursor {
            continue;
        }
        if m_start >= slice_end {
            break;
        }
        let start = m_start.max(cursor);
        let end = m_end.min(slice_end);
        if start > cursor
            && let Some(slice) = orig_chars.get(cursor..start)
        {
            let seg: String = slice.iter().collect();
            spans.push(Span::styled(seg, base_style));
        }
        if end > start
            && let Some(slice) = orig_chars.get(start..end)
        {
            let seg: String = slice.iter().collect();
            spans.push(Span::styled(seg, match_style));
        }
        cursor = end;
    }
    if cursor < slice_end
        && let Some(slice) = orig_chars.get(cursor..slice_end)
    {
        let seg: String = slice.iter().collect();
        spans.push(Span::styled(seg, base_style));
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_ui.rs"]
mod tests;
