// SPDX-License-Identifier: GPL-2.0-or-later

//! Ratatui presentation layer dispatching chat, index, and modal rendering.

mod chat;
mod index;
mod modals;

pub(crate) use chat::gutter_line;
use chat::render_chat;
use index::render_index;
use modals::{render_editor_field_row, render_modal};

pub(super) use crate::config::MessageFormat;
pub(super) use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
pub(super) use crate::status_bar::{IndexStatusBarContext, StatusBarContext, fg_style};
#[cfg(test)]
pub use crate::status_bar::format_compact_tokens;
pub(super) use crate::theme::Theme;
pub(super) use crate::tui::app::{
    ActiveModal, AppState, ChatFocus, ChatItem, DiffPreviewLine, GitStatFileLine,
    MemoryEditorField, MemoryEditorState, ParsedAgentFileRead, ParsedEditPreview,
    ParsedGitCommitOutput, ParsedGitDiffOutput, ParsedGitLogOutput, ParsedGitStatusOutput,
    ParsedRepoSearchOutput, TextBuffer, compact_edit_output_footer, compact_json_preview,
    display_tool_title, extract_elapsed_label, format_tool_arg_summary,
    is_compact_readonly_mcp_tool, is_sandbox_exec_title, is_sandbox_job_status_title,
    parse_agent_file_read, parse_edit_preview, parse_read_context_badge,
    parse_repo_git_commit_output, parse_repo_git_diff_output, parse_repo_git_log_output,
    parse_repo_git_status_output, parse_repo_search_output, parse_sandbox_output,
};
pub(super) use crate::tui::index::{AppView, IndexFocus, IndexMode};
pub(super) use crate::tui::markdown::render_markdown_lines;
pub(super) use crate::tui::text_width::{
    WrappedTextLayout, display_width, render_editor_line_text, wrap_editor_text, wrap_plain_lines,
};
pub(super) use crate::tui::transcript_cache::CachedBlock;
pub(super) use crate::util::{format_duration_compact, format_unix_datetime, truncate_chars};
pub(super) use ratatui::Frame;
pub(super) use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
pub(super) use ratatui::style::{Color, Modifier, Style};
pub(super) use ratatui::text::{Line, Span};
pub(super) use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, Wrap,
};
pub(super) use std::path::Path;

pub(super) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn render(frame: &mut Frame, app: &mut AppState) {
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
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(right_w)])
                .split(area);
            frame.render_widget(Paragraph::new(Line::from(left)), cols[0]);
            frame.render_widget(Paragraph::new(Line::from(right)), cols[1]);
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
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(0), Constraint::Length(right_w)])
                    .split(area);
                frame.render_widget(Paragraph::new(Line::from(left)), cols[0]);
                frame.render_widget(Paragraph::new(Line::from(right)), cols[1]);
            }
        }
    }
}


/// Render a borderless floating panel: clear the area, fill it with the
/// theme popup background, and draw an accent-colored title row at the top.
/// A one-column accent bar runs down the left edge (followed by one spacer
/// column) so the panel stays visually distinct from same-colored backgrounds
/// underneath (e.g. the ui_panel_bg index sidebar). Returns the content rect
/// below the title row, inset past the accent bar (empty when the panel is
/// too small to show anything).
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
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(inner);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}

pub(super) fn render_bottom_prompt(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    modal_none: bool,
    prompt: &str,
    body: &str,
    editing: bool,
) -> Option<(u16, u16)> {
    let line = Line::from(vec![
        Span::styled(
            prompt,
            fg_style(theme.ui_accent.color()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(body, fg_style(theme.ui_text.color())),
    ]);
    frame.render_widget(Paragraph::new(line), area);

    if editing && modal_none && area.width > 0 {
        let offset = prompt.chars().count() + body.chars().count();
        let cx = area.x + (offset as u16).min(area.width.saturating_sub(1));
        Some((cx, area.y))
    } else {
        None
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/tui_ui.rs"]
mod tests;
