// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::MessageFormat;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::status_bar::{IndexStatusBarContext, StatusBarContext, fg_style};
#[cfg(test)]
pub use crate::status_bar::format_compact_tokens;
use crate::theme::Theme;
use crate::tui::app::{
    ActiveModal, AppState, ChatFocus, ChatItem, MemoryEditorField, MemoryEditorState, TextBuffer,
    compact_json_preview, display_tool_title, extract_elapsed_label, format_tool_arg_summary,
    is_compact_readonly_mcp_tool, is_sandbox_exec_title, is_sandbox_job_status_title,
};
use crate::tui::index::{AppView, IndexFocus, IndexMode};
use crate::tui::markdown::render_markdown_lines;
pub(super) use crate::tui::text_width::{
    count_wrapped_lines, cursor_xy, display_width, wrap_plain_lines,
};
use crate::tui::transcript_cache::CachedBlock;
use crate::util::{format_duration_compact, format_unix_datetime, truncate_chars};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Cell, Clear, List, ListItem, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState,
    Table, Wrap,
};
use std::path::Path;

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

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

fn render_chat(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let text_width = area.width.saturating_sub(2).max(1) as usize;
    // The input zone is always at least two rows: a divider line on top
    // (opencode-style) plus the text area itself.
    let input_height = count_wrapped_lines(&app.input, text_width)
        .clamp(1, 5) as u16;

    // Borderless layout: transcript fills the top, then a divider row, then
    // the input zone with its own background, then the status bar. Areas are
    // separated by background color instead of full-width rules.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(area);

    render_transcript(frame, chunks[0], app);
    render_divider(frame, chunks[1], app);
    if let Some(pos) = render_input(frame, chunks[2], app) {
        frame.set_cursor_position((pos.0, pos.1));
        app.cursor_pos = Some(pos);
    }
    let prompt_row = if app.chat_focus == ChatFocus::Transcript {
        app.transcript_search_prompt
            .as_ref()
            .map(|b| ("/", b, "search transcript"))
            .or_else(|| app.pipe_prompt.as_ref().map(|b| ("Pipe to: ", b, "")))
    } else {
        None
    };
    if let Some((prefix, buf, placeholder)) = prompt_row {
        if let Some((cx, cy)) = render_editor_field_row(
            frame,
            chunks[3],
            prefix,
            buf,
            app.modal.is_none(),
            placeholder,
            &app.theme,
        ) {
            frame.set_cursor_position((cx, cy));
            app.cursor_pos = Some((cx, cy));
        }
    } else {
        render_status_bar(frame, chunks[3], app);
    }

    // Slash-command and @path autocomplete popups float above the input zone.
    if app.slash_popup.is_some() && app.modal.is_none() {
        render_slash_popup(frame, area, app);
    } else if app.file_popup.is_some() && app.modal.is_none() {
        render_file_popup(frame, area, app);
    }
}

/// Render the divider row separating the transcript from the prompt input:
/// transcript mode hints, live turn spinner + elapsed timer while generating,
/// and a right-aligned new-output badge when scrolled up.
fn render_divider(frame: &mut Frame, area: Rect, app: &AppState) {
    let width = area.width as usize;
    let right_badge = if app.has_unseen_output && !app.auto_scroll && app.max_scroll > 0 {
        Some(match app.chat_focus {
            ChatFocus::Transcript => " ↓ New output (G) ".to_string(),
            ChatFocus::Input => {
                format!(" ↓ New output ({}) ", app.keybindings.scroll_down.display_joined())
            }
        })
    } else if app.chat_focus == ChatFocus::Transcript && !app.transcript_search_query.trim().is_empty() {
        let total = app.transcript_search_matches.len();
        let pos = app
            .selected_message_index()
            .and_then(|cur| {
                app.transcript_search_matches
                    .iter()
                    .position(|&idx| idx == cur)
            })
            .map_or(0, |p| p + 1);
        let q = truncate_chars(app.transcript_search_query.trim(), 24);
        Some(format!(" /{q} ({pos}/{total}) "))
    } else {
        None
    };

    let (left_label, left_color) = if app.chat_focus == ChatFocus::Transcript {
        (
            " Transcript (j/k:select  f:fork  x:exclude  d:delete  y:copy  |:pipe  Enter:view  /:find  n/N  Esc:input) "
                .to_string(),
            app.theme.selected_gutter.color(),
        )
    } else if app.is_generating {
        let spinner = SPINNER_FRAMES[app.tick % SPINNER_FRAMES.len()];
        let cancel = app.keybindings.cancel.display_joined();
        let text = match app.turn_started_at {
            Some(started) => format!(
                " {spinner} Working… {}  ({cancel}: cancel)",
                format_duration_compact(started.elapsed())
            ),
            None => format!(" {spinner} Working…  ({cancel}: cancel)"),
        };
        (text, app.theme.tool_running.color())
    } else {
        (String::new(), app.theme.system_text.color())
    };

    if left_label.is_empty() && right_badge.is_none() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::raw(" ".repeat(width))))
                .style(Style::default().bg(app.theme.divider.color())),
            area,
        );
        return;
    }

    let mut spans = Vec::new();
    if let Some(badge) = right_badge {
        let right_w = display_width(&badge);
        if !left_label.is_empty() {
            let avail_left = width.saturating_sub(right_w + 1);
            let left_trimmed = truncate_chars(&left_label, avail_left);
            let left_w = display_width(&left_trimmed);
            let gap = width.saturating_sub(left_w + right_w);
            spans.push(Span::styled(
                left_trimmed,
                fg_style(left_color).add_modifier(Modifier::BOLD),
            ));
            if gap > 0 {
                spans.push(Span::raw(" ".repeat(gap)));
            }
        } else {
            let gap = width.saturating_sub(right_w);
            if gap > 0 {
                spans.push(Span::raw(" ".repeat(gap)));
            }
        }
        spans.push(Span::styled(
            badge,
            fg_style(app.theme.tool_running.color()).add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled(
            truncate_chars(&left_label, width),
            fg_style(left_color).add_modifier(Modifier::BOLD),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(app.theme.divider.color())),
        area,
    );
}

fn render_popup_anchor(
    frame: &mut Frame,
    area: Rect,
    content_rows: usize,
    theme: &Theme,
) -> Rect {
    let popup_height = content_rows as u16;
    let popup_width = area.width.saturating_sub(4).max(20);
    let popup_y = area.height.saturating_sub(popup_height + 3);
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
        Paragraph::new(Line::from(Span::raw(" ".repeat(margin.height as usize))))
            .style(Style::default().bg(theme.bg_popup.color())),
        margin,
    );
    popup
}

/// Render the slash-command autocomplete popup as a floating box anchored
/// above the chat input (like opencode's command palette).
fn render_slash_popup(frame: &mut Frame, area: Rect, app: &AppState) {
    let Some(state) = &app.slash_popup else { return };
    if state.matches.is_empty() {
        return;
    }

    // Row content: name + argument in one left-aligned column, description in
    // a second column that starts right after the longest visible entry, so
    // descriptions line up vertically (like opencode's command palette).
    // The argument is rendered as `[hint]` for local commands and appended
    // verbatim for agent variants (`/mode build`, `/model <id>`).
    let label_of = |cmd: &crate::tui::slash_complete::SlashCommand| -> String {
        if cmd.args_hint.is_empty() {
            cmd.name.clone()
        } else {
            format!("{} [{}]", cmd.name, cmd.args_hint)
        }
    };

    let content_rows = state.matches.len().min(crate::tui::slash_complete::MAX_POPUP_ROWS);
    let popup = render_popup_anchor(frame, area, content_rows, &app.theme);

    // Scroll the list so the selected row stays visible, pinned to the bottom
    // edge of the window. `selected - height` would cover rows
    // `[sel-h, sel-1]`, hiding the selected row itself (the highlight vanished
    // at the frame edge before scrolling kicked in).
    let scroll = state.selected.saturating_sub(popup.height.saturating_sub(1) as usize);

    // Build rows for *all* matches: the scroll window above is computed from
    // `state.selected` over the full list, so truncating here would make
    // `skip(scroll)` drop every row once the selection passes the cap and
    // render an empty frame. Only the popup height is capped.
    let rows: Vec<Row> = state
        .matches
        .iter()
        .enumerate()
        .map(|(i, &idx)| {
            let Some(cmd) = app.slash_matcher.command(idx) else {
                return Row::new(vec![Cell::from(""), Cell::from("")]);
            };
            // Cell styles are applied over the row style during rendering, so
            // the selected row must use the selection foreground for its cells
            // to stay readable on the accent background.
            let selected = i == state.selected;
            let name_style = if selected {
                fg_style(app.theme.modal_selected_fg.color())
                    .bg(app.theme.status_mode.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(app.theme.user_text.color()).add_modifier(Modifier::BOLD)
            };
            let desc_style = if selected {
                fg_style(app.theme.modal_selected_fg.color()).bg(app.theme.status_mode.color())
            } else {
                fg_style(app.theme.agent_text.color())
            };
            Row::new(vec![
                Cell::from(label_of(cmd)).style(name_style),
                Cell::from(cmd.description.clone()).style(desc_style),
            ])
        })
        .collect();

    // Column width = longest label among the rows actually rendered (the rest
    // scroll out of view and must not push descriptions off-screen). Both
    // columns are left-aligned; the table clips each cell to its own column,
    // so a long command name no longer eats into the description.
    let visible: Vec<&crate::tui::slash_complete::SlashCommand> = state
        .matches
        .iter()
        .skip(scroll)
        .take(popup.height as usize)
        .filter_map(|&idx| app.slash_matcher.command(idx))
        .collect();
    let inner_width = popup.width.saturating_sub(2) as usize;
    let label_col = visible
        .iter()
        .map(|cmd| label_of(cmd).chars().count())
        .max()
        .unwrap_or(0)
        .min(inner_width.saturating_sub(12));
    let table = Table::new(
        rows.into_iter().skip(scroll).take(popup.height as usize).collect::<Vec<_>>(),
        [Constraint::Length(label_col as u16 + 2), Constraint::Min(0)],
    )
    .column_spacing(2)
    .style(Style::default().bg(app.theme.bg_popup.color()));
    frame.render_widget(table, popup);
}

/// Render the `@path` fuzzy file autocomplete popup above the chat input.
fn render_file_popup(frame: &mut Frame, area: Rect, app: &AppState) {
    let Some(state) = &app.file_popup else { return };
    if state.matches.is_empty() {
        return;
    }
    let content_rows = state.matches.len().min(crate::tui::file_complete::MAX_FILE_POPUP_ROWS);
    let popup = render_popup_anchor(frame, area, content_rows, &app.theme);
    let scroll = state.selected.saturating_sub(popup.height.saturating_sub(1) as usize);

    let items: Vec<ListItem> = state
        .matches
        .iter()
        .enumerate()
        .skip(scroll)
        .take(popup.height as usize)
        .map(|(i, &idx)| {
            let path = app.file_matcher.path(idx).unwrap_or("");
            let style = if i == state.selected {
                fg_style(app.theme.modal_selected_fg.color())
                    .bg(app.theme.status_mode.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(app.theme.user_text.color())
            };
            ListItem::new(format!("@ {path}")).style(style)
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(app.theme.bg_popup.color())),
        popup,
    );
}

pub(super) fn gutter_line(color: Option<Color>, mut rest: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = Vec::with_capacity(2 + rest.len());
    match color {
        Some(c) => spans.push(Span::styled(" ", Style::default().bg(c))),
        None => spans.push(Span::raw(" ")),
    }
    spans.push(Span::raw(" "));
    spans.append(&mut rest);
    Line::from(spans)
}

fn render_transcript(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let width = area.width.saturating_sub(3).max(10) as usize;
    let theme = &app.theme;

    // Reset the cache when render-affecting settings changed.
    app.transcript_cache
        .sync_key(width, app.show_thoughts, app.message_format, theme);
    app.transcript_cache.sync_len(app.items.len());

    // Pass A: ensure every item has a known line count (rendering missing
    // blocks), compute total_lines and the selected message's absolute line
    // range. Hidden ThoughtBlocks render to an empty block. Messages are no
    // longer separated by `─` rules; the background color does that job.
    let mut total_lines = 0usize;
    let mut item_offsets: Vec<usize> = Vec::with_capacity(app.items.len());
    for idx in 0..app.items.len() {
        let item = &app.items[idx];
        if app.transcript_cache.count(idx).is_none() {
            let block = render_item_block(
                item,
                width,
                theme,
                app.show_thoughts,
                app.message_format,
            );
            app.transcript_cache.store(idx, block);
        }
        let n = app.transcript_cache.count(idx).unwrap_or(0);
        item_offsets.push(total_lines);
        total_lines += n;
        // Blank spacer line between consecutive messages so they do not run
        // into each other (the transcript background shows through it).
        if idx + 1 < app.items.len() {
            total_lines += 1;
        }
    }

    // Compute selected message's absolute line range after all offsets known.
    let mut selected_line_range: Option<(usize, usize)> = None;
    if app.chat_focus == ChatFocus::Transcript
        && let Some(sel_idx) = app.selected_message_index()
        && sel_idx < app.items.len()
        && let Some(block) = app.transcript_cache.get(sel_idx)
    {
        let abs_start = item_offsets[sel_idx];
        selected_line_range = Some((abs_start + block.msg_start, abs_start + block.msg_end));
    }

    let visible_height = area.height as usize;
    app.max_scroll = total_lines.saturating_sub(visible_height);
    // Follow-selection only applies while the selection is pinned. Manual
    // scrolling (PageUp/PageDown) clears the pin so a message taller than the
    // viewport can be scrolled through; moving the selection re-pins it.
    if app.chat_focus == ChatFocus::Transcript
        && app.selection_pinned
        && let Some((sel_start, sel_end)) = selected_line_range
        && visible_height > 0
    {
        if sel_start < app.scroll_offset {
            app.scroll_offset = sel_start;
        } else if sel_end > app.scroll_offset + visible_height {
            app.scroll_offset = sel_end.saturating_sub(visible_height).min(sel_start);
        }
        app.scroll_offset = app.scroll_offset.min(app.max_scroll);
        app.auto_scroll = false;
    } else if app.auto_scroll {
        app.scroll_offset = app.max_scroll;
        app.has_unseen_output = false;
    } else {
        app.scroll_offset = app.scroll_offset.min(app.max_scroll);
        if app.scroll_offset >= app.max_scroll {
            app.has_unseen_output = false;
        }
    }

    // Pass B: clone only the visible window of lines into a buffer. Blocks are
    // separated by one blank spacer line each, so blocks advance by `n + 1`
    // in absolute coordinates while the last block has no trailing spacer.
    let mut visible: Vec<Line<'static>> = Vec::new();
    let mut line_cursor = 0usize;
    let window_end = app.scroll_offset + visible_height;
    for idx in 0..app.items.len() {
        let n = app.transcript_cache.count(idx).unwrap_or(0);
        if line_cursor >= window_end {
            break;
        }
        if line_cursor + n > app.scroll_offset
            && let Some(block) = app.transcript_cache.get(idx)
        {
            let start = app.scroll_offset.saturating_sub(line_cursor);
            // The window ends at `window_end` in absolute coordinates; clamp to
            // the block's own length. Using `n - start` here would invert the
            // range whenever the viewport cuts into the middle of a block.
            let end = block.lines.len().min(window_end.saturating_sub(line_cursor));
            // Clone lines to avoid borrow issues later.
            visible.extend(block.lines[start..end].iter().cloned());
        }
        line_cursor += n;
        if idx + 1 < app.items.len() {
            // The spacer line after this block only belongs to the visible
            // buffer when the block itself is (partially) on screen; blocks
            // scrolled off above must not contribute spacers, or the content
            // would drift down and get clipped at the bottom.
            if line_cursor.saturating_sub(1) >= app.scroll_offset {
                visible.push(Line::from(""));
            }
            line_cursor += 1;
        }
    }

    // Apply selection highlight to the cloned visible slice (cache stays clean).
    if app.chat_focus == ChatFocus::Transcript
        && let Some(sel_idx) = app.selected_message_index()
    {
        // Compute absolute range of the selected item within the visible buffer,
        // counting the spacer line after every block except the last one.
        let mut abs_start = 0usize;
        for i in 0..sel_idx {
            abs_start += app.transcript_cache.count(i).unwrap_or(0);
            if i + 1 < app.items.len() {
                abs_start += 1;
            }
        }
        if let Some(block) = app.transcript_cache.get(sel_idx) {
            // Absolute position of the message in the full transcript.
            let abs_msg_start = abs_start + block.msg_start;
            let abs_msg_end = abs_start + block.msg_end;
            // Relative position within the visible buffer.
            let rel_start = abs_msg_start.saturating_sub(app.scroll_offset);
            let rel_end = abs_msg_end.saturating_sub(app.scroll_offset);
            let visible_len = visible.len();
            if rel_start < visible_len {
                highlight_selected_message(
                    &mut visible,
                    rel_start,
                    rel_end.min(visible_len),
                    theme,
                    width,
                );
            }
        }
    }

    let has_scrollbar = total_lines > visible_height;
    let text_area = if has_scrollbar {
        Rect {
            width: area.width.saturating_sub(1),
            ..area
        }
    } else {
        area
    };

    // Base background for the transcript area (messages paint their own
    // gutter/text colors on top of it).
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(theme.bg_base.color())),
        area,
    );

    let para = Paragraph::new(visible).scroll((0, 0));
    frame.render_widget(para, text_area);

    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(app.max_scroll).position(app.scroll_offset);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, area, &mut sb_state);
    }
}

fn append_right_aligned_span(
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

/// Render a single `ChatItem` into a self-contained block of lines including
/// its leading separator (if needed). Returns the block with msg_start/msg_end
/// for selection highlighting.
fn render_item_block(
    item: &ChatItem,
    width: usize,
    theme: &Theme,
    show_thoughts: bool,
    message_format: MessageFormat,
) -> CachedBlock {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut msg_start = 0usize;
    let mut msg_end = 0usize;

    match item {
        ChatItem::UserMessage {
            excluded, ts, text, ..
        } => {
            msg_start = lines.len();
            let gutter = if *excluded {
                theme.system_gutter.color()
            } else {
                theme.prompt_gutter.color()
            };
            let text_color = if *excluded {
                theme.system_text.color()
            } else {
                theme.user_text.color()
            };
            let ts_label = ts.map(format_unix_datetime);
            let wrapped = wrap_plain_lines(text, width);
            if *excluded {
                let badge = "[excluded from context]";
                let mut header = vec![Span::styled(
                    badge,
                    fg_style(theme.system_text.color()).add_modifier(Modifier::ITALIC),
                )];
                if let Some(label) = ts_label {
                    if display_width(badge) + 1 + display_width(&label) <= width {
                        append_right_aligned_span(
                            &mut header,
                            display_width(badge),
                            width,
                            label,
                            theme.system_text.color(),
                        );
                    } else {
                        let mut ts_spans = Vec::new();
                        append_right_aligned_span(
                            &mut ts_spans,
                            0,
                            width,
                            label,
                            theme.system_text.color(),
                        );
                        lines.push(gutter_line(Some(gutter), ts_spans));
                    }
                }
                lines.push(gutter_line(Some(gutter), header));
                for l in wrapped {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(text_color))],
                    ));
                }
            } else if let Some(label) = ts_label {
                let fits_first_line = wrapped
                    .first()
                    .is_some_and(|first| display_width(first) + 2 + display_width(&label) <= width);
                if fits_first_line {
                    let mut iter = wrapped.into_iter();
                    let first = iter.next().unwrap_or_default();
                    let left_w = display_width(&first);
                    let mut spans = vec![Span::styled(first, fg_style(text_color))];
                    append_right_aligned_span(
                        &mut spans,
                        left_w,
                        width,
                        label,
                        theme.system_text.color(),
                    );
                    lines.push(gutter_line(Some(gutter), spans));
                    for l in iter {
                        lines.push(gutter_line(
                            Some(gutter),
                            vec![Span::styled(l, fg_style(text_color))],
                        ));
                    }
                } else {
                    let mut ts_spans = Vec::new();
                    append_right_aligned_span(
                        &mut ts_spans,
                        0,
                        width,
                        label,
                        theme.system_text.color(),
                    );
                    lines.push(gutter_line(Some(gutter), ts_spans));
                    for l in wrapped {
                        lines.push(gutter_line(
                            Some(gutter),
                            vec![Span::styled(l, fg_style(text_color))],
                        ));
                    }
                }
            } else {
                for l in wrapped {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(text_color))],
                    ));
                }
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(Some(gutter), Vec::new()));
            }
            msg_end = lines.len();
        }
        ChatItem::ThoughtBlock { text, .. } => {
            if !show_thoughts {
                // Hidden: render as empty block.
                return CachedBlock {
                    lines: Vec::new(),
                    msg_start: 0,
                    msg_end: 0,
                };
            }
            msg_start = lines.len();
            for l in wrap_plain_lines(text, width) {
                lines.push(gutter_line(
                    Some(theme.thinking_gutter.color()),
                    vec![Span::styled(l, fg_style(theme.thinking_text.color()))],
                ));
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(
                    Some(theme.thinking_gutter.color()),
                    Vec::new(),
                ));
            }
            msg_end = lines.len();
        }
        ChatItem::ToolCallBlock {
            title,
            kind,
            status,
            input_preview,
            output_preview,
            ..
        } => {
            msg_start = lines.len();
            let (icon, color) = match status.as_str() {
                "completed" => ("✓", theme.tool_completed.color()),
                "failed" | "error" => ("✗", theme.tool_failed.color()),
                "in_progress" => ("⚙", theme.tool_running.color()),
                _ => ("⏳", theme.tool_running.color()),
            };
            let short_title = display_tool_title(title);
            let kind_badge = kind
                .as_deref()
                .filter(|k| *k != "other")
                .map(|k| format!(" [{k}]"))
                .unwrap_or_default();
            let arg_summary = format_tool_arg_summary(title, input_preview.as_deref());
            let compact_readonly = status == "completed"
                && is_compact_readonly_mcp_tool(title)
                && (arg_summary.is_some() || input_preview.is_none());

            if compact_readonly {
                let icon_prefix = format!("{icon} ");
                let mut header_spans = vec![
                    Span::styled(
                        icon_prefix.clone(),
                        fg_style(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        short_title.to_string(),
                        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
                    ),
                ];
                if let Some(summary) = arg_summary {
                    let used = display_width(&icon_prefix) + display_width(short_title) + 1;
                    let avail = width.saturating_sub(used);
                    if avail > 0 {
                        header_spans.push(Span::styled(
                            format!(" {}", truncate_chars(&summary, avail)),
                            fg_style(theme.tool_input.color()),
                        ));
                    }
                }
                lines.push(gutter_line(Some(color), header_spans));
                msg_end = lines.len();
            } else {
                let icon_prefix = format!("{icon} ");
                let status_suffix = format!(" ({status})");
                let mut header_spans = vec![
                    Span::styled(
                        icon_prefix.clone(),
                        fg_style(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        short_title.to_string(),
                        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(kind_badge.clone(), fg_style(theme.tool_input.color())),
                    Span::styled(status_suffix.clone(), fg_style(color)),
                ];
                if (is_sandbox_exec_title(title) || is_sandbox_job_status_title(title))
                    && let Some(elapsed) = extract_elapsed_label(output_preview.as_deref())
                {
                    let left_width = display_width(&icon_prefix)
                        + display_width(short_title)
                        + display_width(&kind_badge)
                        + display_width(&status_suffix);
                    append_right_aligned_span(&mut header_spans, left_width, width, elapsed, color);
                }
                lines.push(gutter_line(Some(color), header_spans));
                if let Some(inp_line) = arg_summary.as_deref().or(input_preview.as_deref()) {
                    let single = truncate_chars(&sanitize_single_line(inp_line), 200);
                    for l in wrap_plain_lines(&single, width.saturating_sub(4)) {
                        lines.push(gutter_line(
                            Some(color),
                            vec![Span::styled(
                                format!("  in: {l}"),
                                fg_style(theme.tool_input.color()),
                            )],
                        ));
                    }
                }
                if let Some(out) = output_preview {
                    let single = truncate_chars(&sanitize_single_line(out), 200);
                    for l in wrap_plain_lines(&single, width.saturating_sub(4)) {
                        lines.push(gutter_line(
                            Some(color),
                            vec![Span::styled(
                                format!(" out: {l}"),
                                fg_style(theme.tool_output.color()),
                            )],
                        ));
                    }
                }
                msg_end = lines.len();
            }
        }
        ChatItem::PlanBlock(entries) => {
            let plan_gutter = theme.plan_gutter.color();
            lines.push(gutter_line(
                Some(plan_gutter),
                vec![Span::styled(
                    "Plan",
                    fg_style(plan_gutter).add_modifier(Modifier::BOLD),
                )],
            ));
            for entry in entries {
                for l in wrap_plain_lines(entry, width) {
                    lines.push(gutter_line(
                        Some(plan_gutter),
                        vec![Span::styled(l, fg_style(theme.plan_text.color()))],
                    ));
                }
            }
        }
        ChatItem::AssistantMessage { excluded, text, .. } => {
            msg_start = lines.len();
            if *excluded {
                let gutter = theme.system_gutter.color();
                lines.push(gutter_line(
                    Some(gutter),
                    vec![Span::styled(
                        "[excluded from context]",
                        fg_style(theme.system_text.color()).add_modifier(Modifier::ITALIC),
                    )],
                ));
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(theme.system_text.color()))],
                    ));
                }
            } else if message_format == MessageFormat::Raw {
                let gutter = theme.agent_gutter.color();
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(theme.agent_text.color()))],
                    ));
                }
            } else {
                render_markdown_lines(text, width, theme, &mut lines);
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(Some(theme.agent_gutter.color()), Vec::new()));
            }
            msg_end = lines.len();
        }
        ChatItem::SystemNotice(text) => {
            for l in wrap_plain_lines(text, width) {
                lines.push(gutter_line(
                    Some(theme.system_gutter.color()),
                    vec![Span::styled(l, fg_style(theme.system_text.color()))],
                ));
            }
        }
    }

    CachedBlock {
        lines,
        msg_start,
        msg_end,
    }
}

fn highlight_selected_message(
    lines: &mut [Line<'static>],
    msg_start: usize,
    msg_end: usize,
    theme: &Theme,
    width: usize,
) {
    // Paint the selected message band with `bg_selected`, but keep the first
    // (gutter) cell in its own per-message color so the type indicator stays
    // visible. Cells are painted left-to-right, so appending a filler span
    // alone would not cover cells already owned by gutter/text spans: patch
    // every span's background and append a full-width filler for the empty
    // tail (Paragraph clips it at the render area width).
    let bg = theme.bg_selected.color();
    for line in &mut lines[msg_start..msg_end] {
        let mut first_cell_kept = false;
        for span in &mut line.spans {
            if !first_cell_kept && unicode_width::UnicodeWidthStr::width(span.content.as_ref()) > 0 {
                // Leave the gutter cell's own background untouched.
                first_cell_kept = true;
                continue;
            }
            span.style = span.style.bg(bg);
        }
        line.spans
            .push(Span::styled(" ".repeat(width), Style::default().bg(bg)));
    }
}

fn render_input(frame: &mut Frame, area: Rect, app: &AppState) -> Option<(u16, u16)> {
    // The whole input zone sits on its own background color, separating it
    // from the transcript without a divider row.
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(app.theme.bg_input.color())),
        area,
    );

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    // The prompt gutter keeps its own color in both focus modes; the mode
    // hint lives on the divider row above instead.
    let input_gutter_color = app.theme.prompt_gutter.color();
    let gutter_lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled(" ", Style::default().bg(input_gutter_color))))
        .collect();
    frame.render_widget(Paragraph::new(gutter_lines), cols[0]);

    let text_area = cols[2];
    let text_width = text_area.width.max(1) as usize;
    let (cx, cy) = cursor_xy(&app.input, app.cursor_chars, text_width);
    let scroll_y = cy.saturating_sub(text_area.height.saturating_sub(1) as usize);

    if app.input.is_empty() && app.read_only {
        let hint = Paragraph::new("(read-only archive: repository directory missing on disk)")
            .style(fg_style(app.theme.system_text.color()));
        frame.render_widget(hint, text_area);
    } else if app.input.is_empty() && app.session_id.is_empty() {
        let hint = Paragraph::new(format!("(agent: {})", app.agent_status))
            .style(fg_style(app.theme.system_text.color()));
        frame.render_widget(hint, text_area);
    } else {
        let para = Paragraph::new(app.input.as_str())
            .wrap(Wrap { trim: false })
            .scroll((scroll_y as u16, 0));
        frame.render_widget(para, text_area);
    }

    if app.modal.is_none()
        && app.chat_focus == ChatFocus::Input
        && text_area.width > 0
        && text_area.height > 0
    {
        let cursor_x = text_area.x + (cx as u16).min(text_area.width.saturating_sub(1));
        let cursor_y =
            text_area.y + (cy.saturating_sub(scroll_y) as u16).min(text_area.height.saturating_sub(1));
        Some((cursor_x, cursor_y))
    } else {
        None
    }
}

fn spans_width(spans: &[Span<'_>]) -> u16 {
    let total: usize = spans
        .iter()
        .map(|s| display_width(s.content.as_ref()))
        .sum();
    u16::try_from(total).unwrap_or(u16::MAX)
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let spinner = SPINNER_FRAMES[app.tick % SPINNER_FRAMES.len()];
    let cancel_label = app
        .keybindings
        .cancel
        .primary_label()
        .unwrap_or_else(|| "Esc".to_string());
    let help_label = app.keybindings.help.primary_label();
    let repo_name = sanitize_single_line(&app.repo.repo_name());
    let git_branch = app.repo.branch.as_deref().map(sanitize_single_line);
    let session_title = app.session_title.as_deref().map(sanitize_single_line);

    let ctx = StatusBarContext {
        is_generating: app.is_generating,
        spinner,
        cancel_label: &cancel_label,
        help_label: help_label.as_deref(),
        agent_name: &app.agent_name,
        agent_version: &app.agent_version,
        model: &app.current_model,
        mode: &app.current_mode,
        repo_name: &repo_name,
        is_git: app.repo.is_git,
        git_branch: git_branch.as_deref(),
        git_status: app.git_status_summary.as_deref(),
        sandbox_name: app.sandbox_name.as_deref(),
        sandbox_state: app.current_sandbox_state(),
        refs_count: app.refs_count,
        mcp_mode: &app.mcp_mode,
        mcp_calls: app.mcp_calls(),
        mcp_access: app.mcp_access.as_short_str(),
        checkpoint_count: app.checkpoint_count,
        usage_used: app.usage_used,
        usage_size: app.usage_size,
        session_title: session_title.as_deref(),
        show_thoughts: app.show_thoughts,
    };

    let sections = app.status_bar.chat_format.render_sections(&ctx, &app.theme);
    render_status_sections(frame, area, &app.theme, sections);
}

fn render_status_sections(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    mut sections: Vec<Vec<Span<'static>>>,
) {
    // Paint the status-bar background first; section spans keep their own fg.
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(theme.bg_status_bar.color())),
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

struct TextViewerSpec<'a> {
    size_pct: (u16, u16),
    title: &'a str,
    accent: Color,
    header: &'a str,
    header_style: Style,
    body: &'a str,
    scroll: usize,
}

fn render_text_viewer_modal(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    spec: TextViewerSpec<'_>,
) {
    let popup = centered_rect(spec.size_pct.0, spec.size_pct.1, area);
    let panel_title = format!(
        " {} (j/k/PgUp/PgDn=scroll, Esc/Enter/q=close) ",
        sanitize_single_line(spec.title)
    );
    let inner = render_panel(frame, popup, theme, &panel_title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let wrap_w = inner.width as usize;
    let mut view_lines: Vec<Line<'static>> = Vec::new();
    if !spec.header.is_empty() {
        for line in wrap_plain_lines(spec.header, wrap_w) {
            view_lines.push(Line::from(Span::styled(line, spec.header_style)));
        }
        view_lines.push(Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            fg_style(theme.divider.color()),
        )));
    }
    let body_style = fg_style(theme.tool_output.color());
    for line in wrap_plain_lines(spec.body, wrap_w) {
        view_lines.push(Line::from(Span::styled(line, body_style)));
    }
    let max_scroll = view_lines.len().saturating_sub(inner.height as usize);
    let clamped = spec.scroll.min(max_scroll);
    frame.render_widget(
        Paragraph::new(view_lines).scroll((clamped as u16, 0)),
        inner,
    );
}

fn render_modal(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let theme = &app.theme;
    let Some(modal) = &app.modal else { return };
    let mut modal_cursor: Option<(u16, u16)> = None;
    match modal {
        ActiveModal::Permission {
            req,
            selected,
            reason_input,
            ..
        } => {
            let has_multiline_preview = matches!(
                req.tool_call.raw_input.as_ref(),
                Some(serde_json::Value::String(s)) if s.contains('\n')
            );
            let popup = centered_rect(76, if has_multiline_preview { 76 } else { 58 }, area);
            let perm_color = theme.modal_permission.color();
            let is_mcp = req
                .tool_call
                .kind
                .as_deref()
                .is_some_and(|k| k.starts_with("mcp:"));
            let modal_title = if is_mcp {
                " MCP Permission Request "
            } else {
                " ACP Permission Request "
            };
            let inner = render_panel(frame, popup, theme, modal_title, perm_color);

            let opts_height = if reason_input.is_some() {
                3
            } else {
                (req.options.len() as u16).clamp(2, 7)
            };
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(4), Constraint::Length(opts_height)])
                .split(inner);

            let title = req
                .tool_call
                .title
                .as_deref()
                .unwrap_or("Tool execution");
            let kind = req.tool_call.kind.as_deref().unwrap_or("unknown");

            let mut info_lines = vec![
                Line::from(Span::styled(
                    format!("Tool: {title} [{kind}]"),
                    fg_style(theme.user_text.color()).add_modifier(Modifier::BOLD),
                )),
                Line::default(),
            ];
            match req.tool_call.raw_input.as_ref() {
                Some(serde_json::Value::String(text)) => {
                    let clean = sanitize_terminal_text(text);
                    let bounded = truncate_chars(clean.trim_end(), 1200);
                    let mut raw_lines: Vec<&str> = bounded.lines().collect();
                    let line_truncated = raw_lines.len() > 16;
                    if line_truncated {
                        raw_lines.truncate(16);
                    }
                    if raw_lines.is_empty() {
                        info_lines.push(Line::from(Span::styled(
                            "Input: (no parameters)",
                            fg_style(theme.tool_output.color()),
                        )));
                    } else {
                        for line in raw_lines {
                            info_lines.push(Line::from(Span::styled(
                                line.to_string(),
                                fg_style(theme.tool_output.color()),
                            )));
                        }
                        if line_truncated {
                            info_lines.push(Line::from(Span::styled(
                                "...",
                                fg_style(theme.tool_output.color()),
                            )));
                        }
                    }
                }
                other => {
                    let input_str = other
                        .map(compact_json_preview)
                        .unwrap_or_else(|| "(no parameters)".to_string());
                    info_lines.push(Line::from(Span::styled(
                        format!("Input: {input_str}"),
                        fg_style(theme.tool_output.color()),
                    )));
                }
            }
            info_lines.push(Line::default());
            if reason_input.is_some() {
                info_lines.push(Line::from(Span::styled(
                    "Type rejection feedback for the agent (Enter=reject, Esc=back to choices):",
                    fg_style(theme.system_text.color()),
                )));
            } else {
                let hint = if req.options.iter().any(|o| o.option_id == "deny_reason") {
                    "Choose with Up/Down + Enter (or 1..9, r=reject with reason, Esc=cancel):"
                } else {
                    "Choose with Up/Down + Enter (or 1..9, Esc=cancel):"
                };
                info_lines.push(Line::from(Span::styled(
                    hint,
                    fg_style(theme.system_text.color()),
                )));
            }

            let info = Paragraph::new(info_lines).wrap(Wrap { trim: false });
            frame.render_widget(info, chunks[0]);

            if let Some(buf) = reason_input {
                let prompt_lines = vec![
                    Line::from(Span::styled(
                        "Reason:",
                        fg_style(perm_color).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(vec![
                        Span::styled("> ", fg_style(perm_color).add_modifier(Modifier::BOLD)),
                        Span::styled(buf.text.clone(), fg_style(theme.user_text.color())),
                    ]),
                ];
                frame.render_widget(Paragraph::new(prompt_lines), chunks[1]);
                let before_cursor: String = buf.text.chars().take(buf.cursor_chars).collect();
                let max_x = chunks[1].x + chunks[1].width.saturating_sub(1);
                let cx = (chunks[1].x + 2 + display_width(&before_cursor) as u16).min(max_x);
                let cy = (chunks[1].y + 1).min(chunks[1].y + chunks[1].height.saturating_sub(1));
                modal_cursor = Some((cx, cy));
            } else {
                let list_items: Vec<ListItem> = req
                    .options
                    .iter()
                    .enumerate()
                    .skip(selected.saturating_sub(chunks[1].height.saturating_sub(1) as usize))
                    .take(chunks[1].height as usize)
                    .map(|(i, opt)| {
                        let prefix = if i == *selected { "▶ " } else { "  " };
                        let style = if i == *selected {
                            fg_style(theme.modal_selected_fg.color())
                                .bg(perm_color)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            fg_style(theme.user_text.color())
                        };
                        ListItem::new(format!("{prefix}{}. {}", i + 1, opt.name)).style(style)
                    })
                    .collect();
                frame.render_widget(List::new(list_items), chunks[1]);
            }
        }
        ActiveModal::ModePicker { selected } => {
            let rows: Vec<String> = app
                .available_modes
                .iter()
                .map(|m| {
                    let mark = if m.id == app.current_mode { "*" } else { " " };
                    let desc = m.description.as_deref().unwrap_or("");
                    format!("{mark} {} — {}", m.name, desc)
                })
                .collect();
            render_picker_modal(
                frame,
                area,
                PickerSpec {
                    size_pct: (55, 45),
                    title: " Select Mode (Enter=apply, Esc=close) ",
                    accent: theme.modal_mode.color(),
                    selected: *selected,
                },
                rows,
                theme,
            );
        }
        ActiveModal::ModelPicker { selected } => {
            let rows: Vec<String> = app
                .available_models
                .iter()
                .map(|m| {
                    let mark = if m.model_id == app.current_model {
                        "*"
                    } else {
                        " "
                    };
                    format!("{mark} {} ({})", m.name, m.model_id)
                })
                .collect();
            render_picker_modal(
                frame,
                area,
                PickerSpec {
                    size_pct: (60, 60),
                    title: " Select Model (Enter=apply, Esc=close) ",
                    accent: theme.modal_model.color(),
                    selected: *selected,
                },
                rows,
                theme,
            );
        }
        ActiveModal::AgentPicker { selected } => {
            let popup = centered_rect(60, 50, area);
            // Content width inside the panel: two columns are consumed by the
            // accent bar and its spacer (see `render_panel`).
            let inner_width = popup.width.saturating_sub(2) as usize;
            let name_col = app
                .available_agents
                .iter()
                .map(|a| a.name.chars().count())
                .max()
                .unwrap_or(0)
                .min(inner_width.saturating_sub(12));
            let rows: Vec<Row> = app
                .available_agents
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    // Cell styles are applied over the row style during
                    // rendering, so the selected row must use the selection
                    // foreground for its cells to stay readable on the accent
                    // background.
                    let selected = i == *selected;
                    let name_style = if selected {
                        fg_style(theme.modal_selected_fg.color())
                            .bg(theme.modal_mode.color())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        fg_style(theme.user_text.color()).add_modifier(Modifier::BOLD)
                    };
                    let desc_style = if selected {
                        fg_style(theme.modal_selected_fg.color()).bg(theme.modal_mode.color())
                    } else {
                        fg_style(theme.agent_text.color())
                    };
                    let mark = if a.name == app.agent_label { "*" } else { " " };
                    Row::new(vec![
                        // Right-align the name column via cell-level alignment.
                        Cell::from(Line::from(format!("{mark} {}", a.name)).alignment(Alignment::Right))
                            .style(name_style),
                        Cell::from(a.description.as_deref().unwrap_or(&a.command_summary))
                            .style(desc_style),
                    ])
                })
                .collect();
            render_picker_table(
                frame,
                area,
                PickerSpec {
                    size_pct: (60, 50),
                    title: " Select Agent (Enter=switch, Esc=close) ",
                    accent: theme.modal_mode.color(),
                    selected: *selected,
                },
                rows,
                [Constraint::Length(name_col as u16 + 2), Constraint::Min(0)],
                theme,
            );
        }
        ActiveModal::SandboxPicker { selected } => {
            let popup = centered_rect(60, 50, area);
            // Content width inside the panel: two columns are consumed by the
            // accent bar and its spacer (see `render_panel`).
            let inner_width = popup.width.saturating_sub(2) as usize;
            let name_col = app
                .available_sandboxes
                .iter()
                .map(|s| s.name.as_deref().unwrap_or("(none)").chars().count())
                .max()
                .unwrap_or(0)
                .min(inner_width.saturating_sub(12));
            let rows: Vec<Row> = app
                .available_sandboxes
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    // Cell styles are applied over the row style during
                    // rendering, so the selected row must use the selection
                    // foreground for its cells to stay readable on the accent
                    // background.
                    let selected = i == *selected;
                    let name_style = if selected {
                        fg_style(theme.modal_selected_fg.color())
                            .bg(theme.modal_model.color())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        fg_style(theme.user_text.color()).add_modifier(Modifier::BOLD)
                    };
                    let desc_style = if selected {
                        fg_style(theme.modal_selected_fg.color()).bg(theme.modal_model.color())
                    } else {
                        fg_style(theme.agent_text.color())
                    };
                    let mark = if s.name.as_deref() == app.sandbox_name.as_deref() {
                        "*"
                    } else {
                        " "
                    };
                    let label = s.name.as_deref().unwrap_or("(none)");
                    Row::new(vec![
                        // Right-align the name column via cell-level alignment.
                        Cell::from(Line::from(format!("{mark} {label}")).alignment(Alignment::Right))
                            .style(name_style),
                        Cell::from(s.description.as_deref().unwrap_or("")).style(desc_style),
                    ])
                })
                .collect();
            render_picker_table(
                frame,
                area,
                PickerSpec {
                    size_pct: (60, 50),
                    title: " Select Sandbox (Enter=switch, Esc=close) ",
                    accent: theme.modal_model.color(),
                    selected: *selected,
                },
                rows,
                [Constraint::Length(name_col as u16 + 2), Constraint::Min(0)],
                theme,
            );
        }
        ActiveModal::FolderPicker { selected } => {
            let is_mem = app.index.mode == IndexMode::Memories;
            let total: usize = app
                .index
                .folders
                .iter()
                .map(|f| if is_mem { f.memory_count } else { f.session_count })
                .sum();
            let mut rows = vec![format!(
                "{} All repositories ({total})",
                if app.index.selected_folder == 0 { "*" } else { " " }
            )];
            for (i, folder) in app.index.folders.iter().enumerate() {
                let mark = if app.index.selected_folder == i + 1 {
                    "*"
                } else {
                    " "
                };
                let count = if is_mem {
                    folder.memory_count
                } else {
                    folder.session_count
                };
                rows.push(format!(
                    "{mark} {} ({count}) — {}",
                    folder.repo_name, folder.repo_root
                ));
            }
            render_picker_modal(
                frame,
                area,
                PickerSpec {
                    size_pct: (65, 60),
                    title: " Change Repository Folder (Enter=select, Esc=close) ",
                    accent: theme.modal_mode.color(),
                    selected: *selected,
                },
                rows,
                theme,
            );
        }
        ActiveModal::MemoryViewer { entry, scroll } => {
            let popup = centered_rect(78, 82, area);
            let s = &entry.summary;
            let inner = render_panel(
                frame,
                popup,
                theme,
                &format!(
                    " Memory: {} ({} | e=edit, j/k/PgUp/PgDn=scroll, Esc/q=close) ",
                    s.key, s.repo_name
                ),
                theme.modal_model.color(),
            );

            if inner.width == 0 || inner.height == 0 {
                return;
            }
            let tags_str = if s.tags.is_empty() {
                "-".to_string()
            } else {
                s.tags.join(", ")
            };
            let mut view_lines: Vec<Line<'static>> = vec![
                Line::from(Span::styled(
                    format!(
                        "Title: {} | Source: {} ({}) | Updated: {} | Tags: {}",
                        s.display_title(),
                        s.source.as_str(),
                        s.agent,
                        format_unix_datetime(s.updated_ts),
                        tags_str
                    ),
                    fg_style(theme.system_text.color()),
                )),
                Line::from(Span::styled(
                    "─".repeat(inner.width as usize),
                    fg_style(theme.divider.color()),
                )),
            ];
            let md_width = inner.width.saturating_sub(3).max(10) as usize;
            render_markdown_lines(&entry.content, md_width, theme, &mut view_lines);
            let max_scroll = view_lines.len().saturating_sub(inner.height as usize);
            let clamped_scroll = (*scroll).min(max_scroll);
            frame.render_widget(
                Paragraph::new(view_lines).scroll((clamped_scroll as u16, 0)),
                inner,
            );
        }
        ActiveModal::MemoryEditor(ed) => {
            if let Some(pos) = render_memory_editor(frame, area, app, ed) {
                frame.set_cursor_position((pos.0, pos.1));
                app.cursor_pos = Some(pos);
            }
        }
        ActiveModal::ErrorDialog {
            title,
            summary,
            details,
            scroll,
        } => {
            render_text_viewer_modal(
                frame,
                area,
                theme,
                TextViewerSpec {
                    size_pct: (82, 75),
                    title,
                    accent: theme.tool_failed.color(),
                    header: summary,
                    header_style: fg_style(theme.tool_failed.color()).add_modifier(Modifier::BOLD),
                    body: details,
                    scroll: *scroll,
                },
            );
        }
        ActiveModal::DetailViewer {
            title,
            subtitle,
            body,
            scroll,
        } => {
            render_text_viewer_modal(
                frame,
                area,
                theme,
                TextViewerSpec {
                    size_pct: (82, 78),
                    title,
                    accent: theme.modal_model.color(),
                    header: subtitle,
                    header_style: fg_style(theme.system_text.color()),
                    body,
                    scroll: *scroll,
                },
            );
        }
        ActiveModal::Help => {
            // Full-screen help: a floating panel would blend into the
            // bg_panel-colored index sidebar, so cover the whole screen.
            let popup = area;
            let help_color = theme.modal_help.color();
            let help_key = app
                .keybindings
                .help
                .primary_label()
                .unwrap_or_else(|| "Enter".to_string());
            let cancel_key = app
                .keybindings
                .cancel
                .primary_label()
                .unwrap_or_else(|| "Esc".to_string());
            let title = format!(" devacp Keybindings & Help ({help_key} / {cancel_key} / q to close) ");
            let inner = render_panel(frame, popup, theme, &title, help_color);

            let kb = &app.keybindings;
            let scroll_label = format!(
                "{} / {} / Wheel",
                kb.scroll_up.display_joined(),
                kb.scroll_down.display_joined()
            );
            let history_label = format!(
                "{} / {}",
                kb.history_prev.display_joined(),
                kb.history_next.display_joined()
            );

            // Build a list of sections, each with a title and rows. Each section
            // is rendered as a two-column table (key/command on the left, description
            // on the right). The whole content scrolls vertically if it exceeds the panel.
            let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();

            if app.view == AppView::Index {
                sections.push((
                    "Sessions & Memories Index Keybindings (mutt-style):".to_string(),
                    vec![
                        ("j/k, Up/Down, g/G".to_string(), "Move cursor (PgUp/PgDn to page)".to_string()),
                        ("1 / 2 / M".to_string(), "Switch view: Sessions / Memories / Toggle".to_string()),
                        ("Enter".to_string(), "Open session or memory / switch folder".to_string()),
                        ("m / n / e / f".to_string(), "New session or memory / Edit memory / Fork session".to_string()),
                        ("T".to_string(), "Edit tags on selected session or memory".to_string()),
                        ("d / u / $".to_string(), "Mark delete / unmark / expunge marked".to_string()),
                        ("l or /".to_string(), "Filter (~a ~r ~m ~t ~k ~s ~b, free text)".to_string()),
                        ("o".to_string(), "Cycle sort order".to_string()),
                        ("c / Tab / b".to_string(), "Change folder / focus sidebar / toggle sidebar".to_string()),
                        (format!("a / {}", kb.agent_picker.display_joined()), "Switch ACP agent preset".to_string()),
                        (kb.sessions_index.display_joined(), "Return to active chat session".to_string()),
                        (kb.quit_or_cancel.display_joined(), "Quit devacp".to_string()),
                    ],
                ));
            } else {
                sections.push((
                    "Keybindings:".to_string(),
                    vec![
                        (kb.help.display_joined(), "Toggle this help popup".to_string()),
                        (kb.submit.display_joined(), "Send prompt".to_string()),
                        (kb.newline.display_joined(), "Insert newline in prompt".to_string()),
                        (kb.external_editor.display_joined(), "Edit prompt in $VISUAL / $EDITOR".to_string()),
                        (kb.view_diff.display_joined(), "View working tree git diff in $PAGER".to_string()),
                        (kb.rollback_checkpoint.display_joined(), "Roll back last agent checkpoint".to_string()),
                        (kb.edit_brief.display_joined(), "Edit Task Brief note in $EDITOR".to_string()),
                        (kb.cancel.display_joined(), "Cancel generation / back to index when idle".to_string()),
                        (kb.quit_or_cancel.display_joined(), "Cancel generation, or quit when idle".to_string()),
                        (history_label, "Navigate prompt input history".to_string()),
                        (scroll_label, "Scroll transcript".to_string()),
                        (format!("{} / {}", kb.mode_picker.display_joined(), kb.model_picker.display_joined()), "Open mode / model selector".to_string()),
                        (kb.agent_picker.display_joined(), "Open ACP agent selector".to_string()),
                        (kb.toggle_thoughts.display_joined(), "Toggle thinking/reasoning blocks".to_string()),
                        (kb.sessions_index.display_joined(), "Switch to mutt-style Sessions Index".to_string()),
                        ("Tab".to_string(), "Focus transcript (j/k, Enter:view, /:find, n/N, y:copy, |:pipe, f:fork, x:exclude, d:delete)".to_string()),
                        ("@path".to_string(), "Fuzzy-complete repository file path in prompt".to_string()),
                        ("1..9 / Enter".to_string(), "Choose option in permission prompt".to_string()),
                    ],
                ));

                sections.push((
                    "Local Slash Commands:".to_string(),
                    vec![
                        ("/help".to_string(), "Show this help".to_string()),
                        ("/agent [name]".to_string(), "Switch ACP agent (or open picker)".to_string()),
                        ("/mode /model [id]".to_string(), "Switch mode or model (or open picker)".to_string()),
                        ("/thoughts".to_string(), "Toggle reasoning block visibility".to_string()),
                        ("/message_format [f]".to_string(), "Set message rendering ('markdown' or 'raw')".to_string()),
                        ("/repo".to_string(), "Show current git repo summary".to_string()),
                        ("/diff | /brief".to_string(), "View git diff in $PAGER or edit task-brief".to_string()),
                        ("/rollback [force]".to_string(), "Revert working tree to last checkpoint".to_string()),
                        ("/permissions [reset|remove <N>]".to_string(), "Inspect or revoke MCP permission rules".to_string()),
                        ("/title <text>".to_string(), "Set title for current session".to_string()),
                        ("/tag [+|-tag ...]".to_string(), "Show or update tags for current session".to_string()),
                        ("/fork".to_string(), "Branch current session into a child thread".to_string()),
                        ("/sessions /memory".to_string(), "Switch to Sessions or Memories Index".to_string()),
                        ("/copy [code]".to_string(), "Copy last reply (or its last code block)".to_string()),
                        ("/clear | /quit".to_string(), "Clear chat transcript or exit devacp".to_string()),
                    ],
                ));
            }

            if !app.available_commands.is_empty() {
                let agent_cmds: Vec<(String, String)> = app
                    .available_commands
                    .iter()
                    .take(10)
                    .map(|cmd| (format!("/{}", cmd.name), cmd.description.clone()))
                    .collect();
                sections.push((
                    "Agent Slash Commands (forwarded to ACP agent):".to_string(),
                    agent_cmds,
                ));
            }

            // Pre-wrap every entry into (key_lines, desc_lines) so long
            // descriptions wrap onto additional lines instead of being
            // truncated by the table cell. `Table` renders each content line
            // of a cell on its own row, so joining wrapped lines with '\n'
            // and setting `Row::height` gives real word wrapping.
            type WrappedEntry = (Vec<String>, Vec<String>);
            let mut sections_wrapped: Vec<(String, usize, Vec<WrappedEntry>)> =
                Vec::with_capacity(sections.len());
            for (title, rows) in &sections {
                // Column widths depend on the longest key in this section, so
                // compute them before wrapping: the description column gets
                // everything left after the key column, its 2-column gap, and
                // a small safety margin. Wrapping at a guessed width would
                // desync from the actual table columns and truncate text.
                let key_col_width = rows
                    .iter()
                    .map(|(key, _)| display_width(key))
                    .max()
                    .unwrap_or(0)
                    .min(inner.width.saturating_sub(12) as usize);
                let desc_col_width = inner
                    .width
                    .saturating_sub(key_col_width as u16 + 4)
                    .max(8) as usize;
                let wrapped_rows: Vec<WrappedEntry> = rows
                    .iter()
                    .map(|(key, desc)| {
                        (
                            wrap_plain_lines(key, key_col_width.max(8)),
                            wrap_plain_lines(desc, desc_col_width),
                        )
                    })
                    .collect();
                let rendered_key_col = wrapped_rows
                    .iter()
                    .flat_map(|(k, _)| k.iter())
                    .map(|l| display_width(l))
                    .max()
                    .unwrap_or(0)
                    .min(inner.width.saturating_sub(12) as usize);
                sections_wrapped.push((title.clone(), rendered_key_col, wrapped_rows));
            }

            if inner.height > 0 {
                // Total content height in terminal lines: title + one line per
                // wrapped row line (max of key/desc line counts) + blank separators.
                let total_lines: usize = sections_wrapped
                    .iter()
                    .map(|(_, _, rows)| {
                        1 + rows
                            .iter()
                            .map(|(k, d)| k.len().max(d.len()).max(1))
                            .sum::<usize>()
                    })
                    .sum::<usize>()
                    .saturating_add(sections_wrapped.len().saturating_sub(1));

                // Clamp the scroll offset to the rendered content height so the
                // End key (usize::MAX sentinel) lands on the last line.
                let max_scroll = total_lines.saturating_sub(inner.height as usize);
                let scroll_y = app.help_scroll.offset.min(max_scroll);
                let view_end = scroll_y.saturating_add(inner.height as usize);

                // Render each section sequentially in document coordinates (`doc_y`),
                // clipping against `[scroll_y, view_end)` so scrolling moves across
                // sections as one continuous document.
                let mut doc_y = 0usize;
                for (idx, (section_title, key_col_width, rows)) in
                    sections_wrapped.iter().enumerate()
                {
                    if idx > 0 {
                        doc_y += 1;
                    }

                    if doc_y >= scroll_y && doc_y < view_end {
                        let title_rect = Rect {
                            x: inner.x,
                            y: inner.y + (doc_y - scroll_y) as u16,
                            width: inner.width,
                            height: 1,
                        };
                        frame.render_widget(
                            Paragraph::new(Line::from(Span::styled(
                                section_title.clone(),
                                fg_style(help_color).add_modifier(Modifier::BOLD),
                            ))),
                            title_rect,
                        );
                    }
                    doc_y += 1;

                    let mut table_start_y: Option<u16> = None;
                    let mut table_height = 0u16;
                    let mut table_rows: Vec<Row> = Vec::new();
                    for (key_lines, desc_lines) in rows {
                        let full_h = key_lines.len().max(desc_lines.len()).max(1);
                        let row_start = doc_y;
                        let row_end = doc_y + full_h;
                        doc_y = row_end;

                        let vis_start = row_start.max(scroll_y);
                        let vis_end = row_end.min(view_end);
                        if vis_start >= vis_end {
                            continue;
                        }

                        if table_start_y.is_none() {
                            table_start_y = Some(inner.y + (vis_start - scroll_y) as u16);
                        }
                        let skip_top = vis_start - row_start;
                        let take_len = vis_end - vis_start;
                        let key_slice = key_lines
                            .get(skip_top..(skip_top + take_len).min(key_lines.len()))
                            .unwrap_or(&[])
                            .join("\n");
                        let desc_slice = desc_lines
                            .get(skip_top..(skip_top + take_len).min(desc_lines.len()))
                            .unwrap_or(&[])
                            .join("\n");
                        let vis_h = take_len as u16;
                        table_height += vis_h;
                        table_rows.push(
                            Row::new(vec![Cell::from(key_slice), Cell::from(desc_slice)])
                                .height(vis_h),
                        );
                    }

                    if let Some(start_y) = table_start_y {
                        let table_rect = Rect {
                            x: inner.x,
                            y: start_y,
                            width: inner.width,
                            height: table_height,
                        };
                        let table = Table::new(
                            table_rows,
                            [
                                Constraint::Length(*key_col_width as u16 + 2),
                                Constraint::Min(0),
                            ],
                        )
                        .column_spacing(2);
                        frame.render_widget(table, table_rect);
                    }
                }
            }
        }
    }
    if let Some(pos) = modal_cursor {
        frame.set_cursor_position(pos);
        app.cursor_pos = Some(pos);
    }
}

fn render_memory_editor(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ed: &MemoryEditorState,
) -> Option<(u16, u16)> {
    let theme = &app.theme;
    let popup = centered_rect(80, 82, area);

    let action = if ed.original_key.is_some() {
        "Edit"
    } else {
        "New"
    };
    let ext_key = app
        .keybindings
        .external_editor
        .primary_label()
        .unwrap_or_else(|| "Ctrl+E".to_string());
    let title = format!(
        " {action} Memory — {} (Tab=field, Ctrl+S=save, {ext_key}=editor, Esc=cancel) ",
        sanitize_single_line(&ed.repo_name)
    );
    let inner = render_panel(frame, popup, theme, &title, theme.modal_model.color());
    if inner.width < 12 || inner.height < 6 {
        return None;
    }

    let mut constraints = vec![
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(2),
    ];
    if ed.error.is_some() {
        constraints.push(Constraint::Length(1));
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    let mut cursor_pos: Option<(u16, u16)> = None;
    let fields = [
        (0usize, "Key:   ", &ed.key, MemoryEditorField::Key, "e.g. build-quirks"),
        (1usize, "Title: ", &ed.title, MemoryEditorField::Title, "short summary"),
        (2usize, "Tags:  ", &ed.tags, MemoryEditorField::Tags, "comma-separated"),
    ];
    for (row_idx, label, buf, field_id, placeholder) in fields {
        if let Some(pos) = render_editor_field_row(
            frame,
            rows[row_idx],
            label,
            buf,
            ed.focus == field_id,
            placeholder,
            theme,
        ) {
            cursor_pos = Some(pos);
        }
    }

    let hdr_prefix = if ed.focus == MemoryEditorField::Content {
        "▶ Content (Markdown) "
    } else {
        "── Content (Markdown) "
    };
    let sep_len = (inner.width as usize).saturating_sub(hdr_prefix.chars().count());
    let hdr_style = if ed.focus == MemoryEditorField::Content {
        fg_style(theme.modal_mode.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.divider.color())
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("{hdr_prefix}{}", "─".repeat(sep_len)),
            hdr_style,
        ))),
        rows[3],
    );

    let content_area = rows[4];
    let text_width = content_area.width.max(1) as usize;
    let (cx, cy) = cursor_xy(&ed.content.text, ed.content.cursor_chars, text_width);
    let scroll_y = cy.saturating_sub(content_area.height.saturating_sub(1) as usize);
    if ed.content.text.is_empty() && ed.focus != MemoryEditorField::Content {
        frame.render_widget(
            Paragraph::new("(Markdown note content)")
                .style(fg_style(theme.system_text.color())),
            content_area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(ed.content.text.as_str())
                .style(fg_style(theme.user_text.color()))
                .wrap(Wrap { trim: false })
                .scroll((scroll_y as u16, 0)),
            content_area,
        );
    }
    if ed.focus == MemoryEditorField::Content && content_area.width > 0 && content_area.height > 0
    {
        let cur_x = content_area.x + (cx as u16).min(content_area.width.saturating_sub(1));
        let cur_y = content_area.y
            + (cy.saturating_sub(scroll_y) as u16).min(content_area.height.saturating_sub(1));
        cursor_pos = Some((cur_x, cur_y));
    }

    if let Some(ref err) = ed.error {
        let clean = truncate_chars(&sanitize_single_line(err), inner.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                clean,
                fg_style(theme.tool_failed.color()).add_modifier(Modifier::BOLD),
            ))),
            rows[5],
        );
    }

    cursor_pos
}

fn render_editor_field_row(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    buf: &TextBuffer,
    focused: bool,
    placeholder: &str,
    theme: &Theme,
) -> Option<(u16, u16)> {
    let label_w = label.chars().count() as u16;
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(label_w), Constraint::Min(1)])
        .split(area);

    let label_style = if focused {
        fg_style(theme.modal_mode.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.system_text.color())
    };
    frame.render_widget(Paragraph::new(label).style(label_style), cols[0]);

    let val_w = cols[1].width.max(1) as usize;
    let before_cursor: String = buf.text.chars().take(buf.cursor_chars).collect();
    let cursor_w = unicode_width::UnicodeWidthStr::width(before_cursor.as_str());
    let scroll_x = cursor_w.saturating_sub(val_w.saturating_sub(1));

    if buf.text.is_empty() && !focused {
        frame.render_widget(
            Paragraph::new(placeholder).style(fg_style(theme.system_text.color())),
            cols[1],
        );
    } else {
        frame.render_widget(
            Paragraph::new(buf.text.as_str())
                .style(fg_style(theme.user_text.color()))
                .scroll((0, scroll_x as u16)),
            cols[1],
        );
    }

    if focused && cols[1].width > 0 {
        let cur_x = cols[1].x
            + (cursor_w.saturating_sub(scroll_x) as u16).min(cols[1].width.saturating_sub(1));
        Some((cur_x, cols[1].y))
    } else {
        None
    }
}

struct PickerSpec<'a> {
    size_pct: (u16, u16),
    title: &'a str,
    accent: Color,
    selected: usize,
}

fn render_picker_modal(
    frame: &mut Frame,
    area: Rect,
    spec: PickerSpec<'_>,
    rows: Vec<String>,
    theme: &Theme,
) {
    let list_items: Vec<ListItem> = rows
        .into_iter()
        .map(|row| ListItem::new(Line::from(row)))
        .collect();
    render_picker_list(frame, area, spec, list_items, theme);
}

/// Render a picker modal backed by a plain [`List`] of items. Shared by the
/// string-row picker and the table-based agent picker so both keep identical
/// panel chrome, selection highlighting, and scroll windowing.
fn render_picker_list(
    frame: &mut Frame,
    area: Rect,
    spec: PickerSpec<'_>,
    list_items: Vec<ListItem>,
    theme: &Theme,
) {
    let popup = centered_rect(spec.size_pct.0, spec.size_pct.1, area);
    let inner = render_panel(frame, popup, theme, spec.title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Scroll the list so the selected row stays visible (same windowing as
    // the slash popup): rows above the viewport are skipped, and once the
    // selection passes the bottom edge the window follows it down.
    let scroll = spec.selected.saturating_sub(inner.height.saturating_sub(1) as usize);
    let visible: Vec<ListItem> = list_items
        .into_iter()
        .enumerate()
        .skip(scroll)
        .take(inner.height as usize)
        .map(|(i, item)| {
            // `i` is relative to the scroll window; compare against the
            // absolute selection index.
            if i + scroll == spec.selected {
                item.style(
                    fg_style(theme.modal_selected_fg.color())
                        .bg(spec.accent)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                item
            }
        })
        .collect();
    frame.render_widget(List::new(visible), inner);
}

/// Render a picker modal backed by a real [`Table`] with the given column
/// constraints. The selected row is highlighted; per-cell styles set at build
/// time are overridden for the selection only via row-level styling.
fn render_picker_table(
    frame: &mut Frame,
    area: Rect,
    spec: PickerSpec<'_>,
    rows: Vec<Row>,
    widths: [Constraint; 2],
    theme: &Theme,
) {
    let popup = centered_rect(spec.size_pct.0, spec.size_pct.1, area);
    let inner = render_panel(frame, popup, theme, spec.title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Scroll the table so the selected row stays visible (same windowing as
    // the list picker): rows above the viewport are skipped, and once the
    // selection passes the bottom edge the window follows it down. Callers
    // bake the selection highlight into the cell styles of the selected row.
    let scroll = spec.selected.saturating_sub(inner.height.saturating_sub(1) as usize);
    let table_rows: Vec<Row> = rows
        .into_iter()
        .skip(scroll)
        .take(inner.height as usize)
        .collect();
    let table = Table::new(table_rows, widths).column_spacing(2);
    frame.render_widget(table, inner);
}

/// Render a borderless floating panel: clear the area, fill it with the
/// theme popup background, and draw an accent-colored title row at the top.
/// A one-column accent bar runs down the left edge (followed by one spacer
/// column) so the panel stays visually distinct from same-colored backgrounds
/// underneath (e.g. the bg_panel index sidebar). Returns the content rect
/// below the title row, inset past the accent bar (empty when the panel is
/// too small to show anything).
fn render_panel(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    title: &str,
    accent: Color,
) -> Rect {
    frame.render_widget(Clear, area);

    let bg = theme.bg_popup.color();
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

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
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

fn render_index(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let show_prompt_bar =
        app.index.tag_editing || app.index.limit_editing || !app.index.limit_query.is_empty();
    let v_chunks = if show_prompt_bar {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(area)
    };

    let body_area = v_chunks[0];
    let show_sidebar = app.index.sidebar_visible && body_area.width >= 80;
    let table_area = if show_sidebar {
        let h_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(26), Constraint::Min(40)])
            .split(body_area);
        render_folders_sidebar(frame, h_chunks[0], app);
        h_chunks[1]
    } else {
        body_area
    };

    match app.index.mode {
        IndexMode::Sessions => render_sessions_table(frame, table_area, app),
        IndexMode::Memories => render_memories_table(frame, table_area, app),
    }

    if show_prompt_bar {
        // Divider row above the prompt bar.
        frame.render_widget(
            Paragraph::new(Line::from(Span::raw(" ".repeat(v_chunks[1].width as usize))))
                .style(Style::default().bg(app.theme.divider.color())),
            v_chunks[1],
        );
        if app.index.tag_editing {
            if let Some(pos) = render_bottom_prompt(
                frame,
                v_chunks[2],
                &app.theme,
                app.modal.is_none(),
                "Tags: ",
                &app.index.tag_draft,
                true,
            ) {
                frame.set_cursor_position((pos.0, pos.1));
                app.cursor_pos = Some(pos);
            }
        } else {
            let body = if app.index.limit_editing {
                &app.index.limit_draft
            } else {
                &app.index.limit_query
            };
            if let Some(pos) = render_bottom_prompt(
                frame,
                v_chunks[2],
                &app.theme,
                app.modal.is_none(),
                "Limit: ",
                body,
                app.index.limit_editing,
            ) {
                frame.set_cursor_position((pos.0, pos.1));
                app.cursor_pos = Some(pos);
            }
        }
        // Divider row above the status bar.
        frame.render_widget(
            Paragraph::new(Line::from(Span::raw(" ".repeat(v_chunks[3].width as usize))))
                .style(Style::default().bg(app.theme.divider.color())),
            v_chunks[3],
        );
        render_index_status_bar(frame, v_chunks[4], app);
    } else {
        // Divider row above the status bar.
        frame.render_widget(
            Paragraph::new(Line::from(Span::raw(" ".repeat(v_chunks[1].width as usize))))
                .style(Style::default().bg(app.theme.divider.color())),
            v_chunks[1],
        );
        render_index_status_bar(frame, v_chunks[2], app);
    }
}

fn render_folders_sidebar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
    let focused = app.index.focus == IndexFocus::Folders;

    // Borderless sidebar: fill the whole area with the panel background color.
    frame.render_widget(
        Paragraph::new(Line::from(Span::raw(" ".repeat(area.width as usize))))
            .style(Style::default().bg(theme.bg_panel.color())),
        area,
    );

    if area.width == 0 || area.height == 0 {
        return;
    }

    let hdr_style = if focused {
        fg_style(theme.modal_selected_fg.color())
            .bg(theme.modal_mode.color())
            .add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.status_agent.color()).add_modifier(Modifier::BOLD)
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);
    let hdr = format!("{:<width$}", " Folders (Tab)", width = area.width as usize);
    lines.push(Line::from(Span::styled(hdr, hdr_style)));

    let is_mem = app.index.mode == IndexMode::Memories;
    let total_count: usize = app
        .index
        .folders
        .iter()
        .map(|f| if is_mem { f.memory_count } else { f.session_count })
        .sum();
    let max_rows = area.height.saturating_sub(1) as usize;
    let total_folders = app.index.folder_count();
    let start = app
        .index
        .selected_folder
        .saturating_sub(max_rows.saturating_sub(1));

    for idx in start..total_folders.min(start + max_rows) {
        let is_cursor = idx == app.index.selected_folder;
        let is_active = if idx == 0 {
            app.index.active_repo_filter.is_none()
        } else {
            app.index
                .active_repo_filter
                .as_deref()
                .map(|p| p.to_string_lossy() == app.index.folders[idx - 1].repo_root)
                .unwrap_or(false)
        };
        let mark = if is_active { "▶" } else { " " };
        let label = if idx == 0 {
            format!("{mark} All ({total_count})")
        } else {
            let f = &app.index.folders[idx - 1];
            let count = if is_mem {
                f.memory_count
            } else {
                f.session_count
            };
            format!("{mark} {} ({count})", f.repo_name)
        };
        let clipped = truncate_chars(&label, area.width as usize);
        let padded = format!("{:<width$}", clipped, width = area.width as usize);

        let style = if is_cursor && focused {
            fg_style(theme.modal_selected_fg.color())
                .bg(theme.bg_selected.color())
                .add_modifier(Modifier::BOLD)
        } else if is_active {
            fg_style(theme.status_agent.color()).add_modifier(Modifier::BOLD)
        } else {
            fg_style(theme.user_text.color())
        };
        lines.push(Line::from(Span::styled(padded, style)));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn adjust_scroll_window(selected: usize, scroll_offset: &mut usize, visible_rows: usize) {
    if selected < *scroll_offset {
        *scroll_offset = selected;
    } else if selected >= *scroll_offset + visible_rows {
        *scroll_offset = selected + 1 - visible_rows;
    }
}

fn index_header_line(hdr_text: &str, width: usize, theme: &Theme) -> Line<'static> {
    let hdr_padded = format!(
        "{:<width$}",
        truncate_chars(hdr_text, width),
        width = width
    );
    let hdr_style = fg_style(theme.status_agent.color())
        .bg(theme.bg_panel.color())
        .add_modifier(Modifier::BOLD);
    Line::from(Span::styled(hdr_padded, hdr_style))
}

fn index_row_style(
    is_selected: bool,
    focused_list: bool,
    is_marked_del: bool,
    is_highlighted: bool,
    theme: &Theme,
) -> Style {
    if is_selected && focused_list {
        fg_style(theme.modal_selected_fg.color())
            .bg(theme.bg_selected.color())
            .add_modifier(Modifier::BOLD)
    } else if is_marked_del {
        fg_style(theme.tool_failed.color()).add_modifier(Modifier::BOLD)
    } else if is_selected {
        fg_style(theme.user_text.color()).bg(theme.bg_selected.color())
    } else if is_highlighted {
        fg_style(theme.status_agent.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.user_text.color())
    }
}

fn render_sessions_table(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let theme = &app.theme;
    let width = area.width as usize;
    let show_repo = app.index.active_repo_filter.is_none();
    let narrow = width < 92;
    let date_w = if narrow { 11 } else { 16 };
    let repo_w = if show_repo { 14 } else { 0 };
    let agent_w = if narrow { 12 } else { 18 };

    let fixed_prefix =
        3 + 1 + 2 + 1 + date_w + 1 + if show_repo { repo_w + 1 } else { 0 } + agent_w + 1 + 4 + 2;
    let subj_w = width.saturating_sub(fixed_prefix).max(8);

    let mut hdr_text = format!("{:>3} {:<2} {:<date_w$} ", "#", "F", "Date", date_w = date_w);
    if show_repo {
        hdr_text.push_str(&format!("{:<repo_w$} ", "Repo", repo_w = repo_w));
    }
    hdr_text.push_str(&format!(
        "{:<agent_w$} {:>4}  Subject",
        "Agent",
        "Msgs",
        agent_w = agent_w
    ));

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);
    lines.push(index_header_line(&hdr_text, width, theme));

    let visible_rows = area.height.saturating_sub(1) as usize;
    if visible_rows == 0 {
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    if app.index.rows.is_empty() {
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    adjust_scroll_window(app.index.selected_row, &mut app.index.scroll_offset, visible_rows);

    let end = (app.index.scroll_offset + visible_rows).min(app.index.rows.len());
    let focused_list = app.index.focus == IndexFocus::Sessions;

    for row_idx in app.index.scroll_offset..end {
        let row = &app.index.rows[row_idx];
        let s = &row.summary;
        let is_selected = row_idx == app.index.selected_row;
        let is_marked_del = app.index.marked_delete.contains(&s.id);
        let is_current = app.devacp_session_id.as_deref() == Some(s.id.as_str());
        let repo_missing = !Path::new(&s.repo_root).exists();

        let f0 = if is_marked_del {
            'D'
        } else if is_current {
            '*'
        } else {
            ' '
        };
        let f1 = if repo_missing {
            '!'
        } else if !s.agent_session_deleted {
            'A'
        } else {
            ' '
        };
        let flags = format!("{f0}{f1}");

        let dt_full = format_unix_datetime(s.updated_ts);
        let dt_str = if narrow && dt_full.len() >= 16 {
            dt_full[5..16].to_string()
        } else {
            dt_full
        };

        let agent_model = if s.model.is_empty() {
            s.agent.clone()
        } else {
            format!("{}/{}", s.agent, s.model)
        };
        let agent_col = truncate_chars(&agent_model, agent_w);

        let tag_badge = if s.tags.is_empty() {
            String::new()
        } else {
            format!("[{}] ", s.tags.join(","))
        };
        let subject_full = format!("{}{}{}", row.tree_prefix, tag_badge, s.display_subject());
        let subject_col = truncate_chars(&subject_full, subj_w);

        let mut line_str = format!(
            "{:>3} {:<2} {:<date_w$} ",
            row_idx + 1,
            flags,
            dt_str,
            date_w = date_w
        );
        if show_repo {
            let repo_col = truncate_chars(&s.repo_name, repo_w);
            line_str.push_str(&format!("{repo_col:<repo_w$} ", repo_w = repo_w));
        }
        line_str.push_str(&format!(
            "{agent_col:<agent_w$} {:>4}  {subject_col}",
            s.message_count,
            agent_w = agent_w
        ));
        let clipped = truncate_chars(&line_str, width);
        let padded = format!("{clipped:<width$}");
        let style = index_row_style(is_selected, focused_list, is_marked_del, is_current, theme);
        lines.push(Line::from(Span::styled(padded, style)));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_memories_table(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let theme = &app.theme;
    let width = area.width as usize;
    let show_repo = app.index.active_repo_filter.is_none();
    let narrow = width < 92;
    let date_w = if narrow { 11 } else { 16 };
    let repo_w = if !show_repo {
        0
    } else if width < 105 {
        11
    } else {
        14
    };
    let key_w = if narrow {
        15
    } else if width < 105 {
        18
    } else {
        24
    };
    let tags_w = if narrow {
        10
    } else if width < 105 {
        13
    } else {
        16
    };

    let fixed_prefix =
        3 + 1 + 2 + 1 + date_w + 1 + if show_repo { repo_w + 1 } else { 0 } + key_w + 1 + tags_w + 2;
    let title_w = width.saturating_sub(fixed_prefix).max(8);

    let mut hdr_text = format!("{:>3} {:<2} {:<date_w$} ", "#", "F", "Date", date_w = date_w);
    if show_repo {
        hdr_text.push_str(&format!("{:<repo_w$} ", "Repo", repo_w = repo_w));
    }
    hdr_text.push_str(&format!(
        "{:<key_w$} {:<tags_w$}  Title",
        "Key",
        "Tags",
        key_w = key_w,
        tags_w = tags_w
    ));

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);
    lines.push(index_header_line(&hdr_text, width, theme));

    let visible_rows = area.height.saturating_sub(1) as usize;
    if visible_rows == 0 {
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    if app.index.memory_rows.is_empty() {
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    adjust_scroll_window(
        app.index.selected_memory_row,
        &mut app.index.memory_scroll_offset,
        visible_rows,
    );

    let end = (app.index.memory_scroll_offset + visible_rows).min(app.index.memory_rows.len());
    let focused_list = app.index.focus == IndexFocus::Sessions;

    for row_idx in app.index.memory_scroll_offset..end {
        let m = &app.index.memory_rows[row_idx];
        let is_selected = row_idx == app.index.selected_memory_row;
        let is_marked_del = app.index.marked_delete_memories.contains(&m.id);
        let repo_missing = !Path::new(&m.repo_root).exists();

        let f0 = if is_marked_del { 'D' } else { ' ' };
        let f1 = if repo_missing {
            '!'
        } else {
            match m.source {
                crate::sessions::MemorySource::User => 'U',
                crate::sessions::MemorySource::Agent => 'A',
            }
        };
        let flags = format!("{f0}{f1}");

        let dt_full = format_unix_datetime(m.updated_ts);
        let dt_str = if narrow && dt_full.len() >= 16 {
            dt_full[5..16].to_string()
        } else {
            dt_full
        };

        let key_col = truncate_chars(&m.key, key_w);
        let tags_joined = m.tags.join(",");
        let tags_col = truncate_chars(&tags_joined, tags_w);
        let title_col = truncate_chars(m.display_title(), title_w);

        let mut line_str = format!(
            "{:>3} {:<2} {:<date_w$} ",
            row_idx + 1,
            flags,
            dt_str,
            date_w = date_w
        );
        if show_repo {
            let repo_col = truncate_chars(&m.repo_name, repo_w);
            line_str.push_str(&format!("{repo_col:<repo_w$} ", repo_w = repo_w));
        }
        line_str.push_str(&format!(
            "{key_col:<key_w$} {tags_col:<tags_w$}  {title_col}",
            key_w = key_w,
            tags_w = tags_w
        ));
        let clipped = truncate_chars(&line_str, width);
        let padded = format!("{clipped:<width$}");
        let style = index_row_style(is_selected, focused_list, is_marked_del, false, theme);
        lines.push(Line::from(Span::styled(padded, style)));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_bottom_prompt(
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
            fg_style(theme.status_mode.color()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(body, fg_style(theme.user_text.color())),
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

fn render_index_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
    if let Some(ref flash) = app.index.status_flash {
        let clean = sanitize_single_line(flash);
        let clipped = truncate_chars(&clean, area.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                clipped,
                fg_style(theme.status_mode.color()).add_modifier(Modifier::BOLD),
            ))),
            area,
        );
        return;
    }

    let mode_label = match app.index.mode {
        IndexMode::Sessions => "Sessions",
        IndexMode::Memories => "Memories",
    };
    let folder_name = sanitize_single_line(match &app.index.active_repo_filter {
        Some(p) => p.file_name().and_then(|n| n.to_str()).unwrap_or("repo"),
        None => "All",
    });
    let limit_query = sanitize_single_line(&app.index.limit_query);
    let agent_name = sanitize_single_line(&app.agent_label);
    let agent_status = sanitize_single_line(&app.agent_status);
    let help_label = app.keybindings.help.primary_label();

    let ctx = IndexStatusBarContext {
        mode: mode_label,
        folder_name: &folder_name,
        messages: app.index.active_row_count(),
        sort: app.index.active_sort_label(),
        marked_delete: app.index.active_marked_count(),
        limit_query: &limit_query,
        agent_name: &agent_name,
        agent_status: &agent_status,
        help_label: help_label.as_deref(),
    };

    let sections = app.status_bar.index_format.render_sections(&ctx, theme);
    render_status_sections(frame, area, theme, sections);
}

#[cfg(test)]
#[path = "../../tests/unit/tui_ui.rs"]
mod tests;
