// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared soft-wrapping input box widget and floating command popup renderer
//! used by both the Chat prompt and inline/colon minibuffers.

use super::*;
use crate::tui::slash_complete::{SlashCommand, SlashCompleteState, SlashMatcher};

pub(super) const MAX_INPUT_HEIGHT: usize = 7;

pub(super) fn minibuffer_prefix(kind: MinibufferKind) -> &'static str {
    match kind {
        MinibufferKind::Command => ":",
        MinibufferKind::TranscriptSearch => "/",
        MinibufferKind::HistorySearch => "History: ",
        MinibufferKind::Pipe => "Pipe to: ",
        MinibufferKind::IndexLimit => "Limit: ",
        MinibufferKind::IndexTag => "Tags: ",
    }
}

pub(super) fn minibuffer_placeholder(kind: MinibufferKind) -> Option<&'static str> {
    match kind {
        MinibufferKind::Command => Some("command or %action (Tab: complete)"),
        MinibufferKind::TranscriptSearch => Some("search transcript"),
        MinibufferKind::HistorySearch => {
            Some("search prompt history (Ctrl+r: next, Enter/Tab: insert)")
        }
        MinibufferKind::Pipe | MinibufferKind::IndexLimit | MinibufferKind::IndexTag => None,
    }
}

pub(super) fn render_minibuffer_row(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    layout: &InputBoxLayout,
) -> Option<(u16, u16)> {
    let modal_none = app.modal.is_none();
    let theme = &app.theme;
    let mb = app.minibuffer.as_mut()?;
    let gutter = theme.ui_command_gutter.color();
    let spec = InputBoxSpec {
        text: &mb.buf.text,
        cursor_chars: mb.buf.cursor_chars,
        prefix: minibuffer_prefix(mb.kind),
        gutter_color: gutter,
        prefix_color: gutter,
        text_color: theme.ui_text.color(),
        placeholder: minibuffer_placeholder(mb.kind).map(|p| (p, theme.ui_muted.color())),
        show_cursor: modal_none,
    };
    render_input_box(frame, area, theme, &spec, layout, &mut mb.viewport)
}

pub(super) struct InputBoxSpec<'a> {
    pub text: &'a str,
    pub cursor_chars: usize,
    pub prefix: &'a str,
    pub gutter_color: Color,
    pub prefix_color: Color,
    pub text_color: Color,
    pub placeholder: Option<(&'a str, Color)>,
    pub show_cursor: bool,
}

pub(super) struct InputBoxLayout {
    pub wrapped: WrappedTextLayout,
    pub has_scrollbar: bool,
    pub height: u16,
    pub prefix_width: u16,
}

pub(super) fn measure_input_box(
    area_width: u16,
    area_height: u16,
    text: &str,
    prefix: &str,
) -> InputBoxLayout {
    let max_input_height = MAX_INPUT_HEIGHT.min(area_height.saturating_sub(5).max(1) as usize);
    let prefix_width = (display_width(prefix) as u16).min(area_width.saturating_sub(6));
    let chrome_w = 2u16.saturating_add(prefix_width);
    let full_text_width = area_width.saturating_sub(chrome_w).max(1) as usize;
    let initial_layout = wrap_editor_text(text, full_text_width);
    let has_scrollbar =
        initial_layout.lines.len() > max_input_height && area_width > chrome_w.saturating_add(1);
    let wrapped = if has_scrollbar {
        let sb_text_width = area_width.saturating_sub(chrome_w.saturating_add(1)).max(1) as usize;
        wrap_editor_text(text, sb_text_width)
    } else {
        initial_layout
    };
    let height = wrapped.lines.len().clamp(1, max_input_height) as u16;
    InputBoxLayout {
        wrapped,
        has_scrollbar,
        height,
        prefix_width,
    }
}

pub(super) fn render_input_box(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    spec: &InputBoxSpec<'_>,
    layout: &InputBoxLayout,
    viewport: &mut InputViewport,
) -> Option<(u16, u16)> {
    viewport.x = area.x;
    viewport.y = area.y;
    viewport.width = area.width;
    viewport.height = area.height;
    viewport.text_width = layout.wrapped.width;

    // The whole input zone sits on its own background color across every row,
    // separating it from the content above without a border.
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.chat_input_bg.color())),
        area,
    );

    let scrollbar_w = u16::from(layout.has_scrollbar);
    let [gutter_area, _, prefix_area, text_area, _] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(layout.prefix_width),
            Constraint::Min(1),
            Constraint::Length(scrollbar_w),
        ])
        .areas(area);

    let gutter_lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled(" ", Style::default().bg(spec.gutter_color))))
        .collect();
    frame.render_widget(Paragraph::new(gutter_lines), gutter_area);

    if layout.prefix_width > 0 {
        let label = truncate_chars(spec.prefix, layout.prefix_width as usize);
        let mut prefix_lines = Vec::with_capacity(area.height as usize);
        prefix_lines.push(Line::from(Span::styled(
            label,
            fg_style(spec.prefix_color).add_modifier(Modifier::BOLD),
        )));
        for _ in 1..area.height {
            prefix_lines.push(Line::default());
        }
        frame.render_widget(Paragraph::new(prefix_lines), prefix_area);
    }
    let (cx, cy) = layout.wrapped.cursor_pos(spec.cursor_chars);
    let visible_height = text_area.height.max(1) as usize;
    let max_scroll = layout.wrapped.lines.len().saturating_sub(visible_height);
    viewport.max_scroll = max_scroll;
    if viewport.follow_cursor {
        if cy < viewport.scroll {
            viewport.scroll = cy;
        } else if cy >= viewport.scroll + visible_height {
            viewport.scroll = cy - visible_height + 1;
        }
    }
    viewport.scroll = viewport.scroll.min(max_scroll);

    if spec.text.is_empty()
        && let Some((hint_text, hint_color)) = spec.placeholder
    {
        let hint = Paragraph::new(hint_text).style(fg_style(hint_color));
        frame.render_widget(hint, text_area);
    } else {
        let visible_lines: Vec<Line<'_>> = layout
            .wrapped
            .lines
            .iter()
            .skip(viewport.scroll)
            .take(visible_height)
            .map(|l| {
                Line::from(Span::styled(
                    render_editor_line_text(&l.text),
                    fg_style(spec.text_color),
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(visible_lines), text_area);
    }

    if layout.has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(viewport.scroll);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(Style::default().bg(theme.chat_input_bg.color()));
        frame.render_stateful_widget(scrollbar, area, &mut sb_state);
    }

    if spec.show_cursor
        && text_area.width > 0
        && text_area.height > 0
        && cy >= viewport.scroll
        && cy < viewport.scroll + visible_height
    {
        let cursor_x = text_area.x + (cx as u16).min(text_area.width.saturating_sub(1));
        let cursor_y = text_area.y + (cy - viewport.scroll) as u16;
        Some((cursor_x, cursor_y))
    } else {
        None
    }
}

pub(super) fn render_popup_anchor(
    frame: &mut Frame,
    area: Rect,
    anchor_y: u16,
    content_rows: usize,
    theme: &Theme,
) -> Option<Rect> {
    let max_popup_h = anchor_y.saturating_sub(area.y);
    let popup_height = (content_rows as u16).min(max_popup_h);
    if popup_height == 0 {
        return None;
    }
    let popup_width = area.width.saturating_sub(4).max(20);
    let popup_y = anchor_y.saturating_sub(popup_height);
    let popup = Rect {
        x: area.x.saturating_add(2),
        y: popup_y,
        width: popup_width.min(area.width.saturating_sub(3)),
        height: popup_height,
    };
    frame.render_widget(Clear, popup);
    let margin = Rect {
        x: popup.x.saturating_sub(1),
        y: popup.y,
        width: 1,
        height: popup.height,
    };
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.modal_bg.color())),
        margin,
    );
    Some(popup)
}

/// Render a command autocomplete popup (used for Chat agent `/` commands and
/// global `:` commands) anchored directly above the divider row.
pub(super) fn render_command_popup(
    frame: &mut Frame,
    area: Rect,
    anchor_y: u16,
    theme: &Theme,
    state: &SlashCompleteState,
    matcher: &SlashMatcher,
) {
    if state.matches.is_empty() {
        return;
    }

    let label_of = |cmd: &SlashCommand| -> String {
        if cmd.args_hint.is_empty() {
            cmd.name.clone()
        } else {
            format!("{} [{}]", cmd.name, cmd.args_hint)
        }
    };

    let content_rows = state.visible_count();
    let Some(popup) = render_popup_anchor(frame, area, anchor_y, content_rows, theme) else {
        return;
    };

    let scroll = state
        .selected
        .saturating_sub(popup.height.saturating_sub(1) as usize);

    let rows: Vec<Row> = state
        .matches
        .iter()
        .enumerate()
        .map(|(i, &idx)| {
            let Some(cmd) = matcher.command(idx) else {
                return Row::new(vec![Cell::from(""), Cell::from("")]);
            };
            let selected = i == state.selected;
            let name_style = if selected {
                fg_style(theme.modal_selected_fg.color())
                    .bg(theme.ui_accent.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD)
            };
            let desc_style = if selected {
                fg_style(theme.modal_selected_fg.color()).bg(theme.ui_accent.color())
            } else {
                fg_style(theme.ui_muted.color())
            };
            let desc_text = match cmd.source {
                crate::tui::slash_complete::SlashCommandSource::Skill => {
                    if cmd.description.is_empty() {
                        "[skill]".to_string()
                    } else {
                        format!("{} [skill]", cmd.description)
                    }
                }
                crate::tui::slash_complete::SlashCommandSource::Agent => {
                    if cmd.description.is_empty() {
                        "[agent]".to_string()
                    } else {
                        format!("{} [agent]", cmd.description)
                    }
                }
                crate::tui::slash_complete::SlashCommandSource::Local => cmd.description.clone(),
            };
            Row::new(vec![
                Cell::from(format!(" {}", label_of(cmd))).style(name_style),
                Cell::from(format!(" {desc_text}")).style(desc_style),
            ])
        })
        .collect();

    let visible: Vec<&SlashCommand> = state
        .matches
        .iter()
        .skip(scroll)
        .take(popup.height as usize)
        .filter_map(|&idx| matcher.command(idx))
        .collect();
    let inner_width = popup.width.saturating_sub(2) as usize;
    let label_col = visible
        .iter()
        .map(|cmd| label_of(cmd).chars().count())
        .max()
        .unwrap_or(0)
        .min(inner_width.saturating_sub(12));
    let table = Table::new(
        rows.into_iter()
            .skip(scroll)
            .take(popup.height as usize)
            .collect::<Vec<_>>(),
        [Constraint::Length(label_col as u16 + 1), Constraint::Min(0)],
    )
    .column_spacing(0)
    .style(Style::default().bg(theme.modal_bg.color()));
    frame.render_widget(table, popup);
}
