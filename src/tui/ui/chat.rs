// SPDX-License-Identifier: GPL-2.0-or-later

//! Chat view layout: virtualized transcript, divider, prompt input,
//! autocomplete popups, and chat status bar.

use super::*;

const MAX_INPUT_HEIGHT: usize = 7;

pub(super) fn render_chat(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let max_input_height = MAX_INPUT_HEIGHT.min(area.height.saturating_sub(5).max(1) as usize);
    let full_text_width = area.width.saturating_sub(2).max(1) as usize;
    let initial_layout = wrap_editor_text(&app.input, full_text_width);
    let has_scrollbar = initial_layout.lines.len() > max_input_height && area.width > 3;
    let layout = if has_scrollbar {
        let sb_text_width = area.width.saturating_sub(3).max(1) as usize;
        wrap_editor_text(&app.input, sb_text_width)
    } else {
        initial_layout
    };
    let input_height = layout.lines.len().clamp(1, max_input_height) as u16;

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
    if let Some(pos) = render_input(frame, chunks[2], app, &layout, has_scrollbar) {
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
        render_slash_popup(frame, area, chunks[1].y, app);
    } else if app.file_popup.is_some() && app.modal.is_none() {
        render_file_popup(frame, area, chunks[1].y, app);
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
        Block::default().style(Style::default().bg(theme.bg_popup.color())),
        margin,
    );
    Some(popup)
}

/// Render the slash-command autocomplete popup as a floating box anchored
/// above the chat input (like opencode's command palette).
fn render_slash_popup(frame: &mut Frame, area: Rect, anchor_y: u16, app: &AppState) {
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

    let content_rows = state.visible_count();
    let Some(popup) = render_popup_anchor(frame, area, anchor_y, content_rows, &app.theme) else {
        return;
    };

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
fn render_file_popup(frame: &mut Frame, area: Rect, anchor_y: u16, app: &AppState) {
    let Some(state) = &app.file_popup else { return };
    if state.matches.is_empty() {
        return;
    }
    let content_rows = state.matches.len().min(crate::tui::file_complete::MAX_FILE_POPUP_ROWS);
    let Some(popup) = render_popup_anchor(frame, area, anchor_y, content_rows, &app.theme) else {
        return;
    };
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

pub(crate) fn gutter_line(color: Option<Color>, mut rest: Vec<Span<'static>>) -> Line<'static> {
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

fn render_input(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    layout: &WrappedTextLayout,
    has_scrollbar: bool,
) -> Option<(u16, u16)> {
    app.input_viewport.x = area.x;
    app.input_viewport.y = area.y;
    app.input_viewport.width = area.width;
    app.input_viewport.height = area.height;
    app.input_viewport.text_width = layout.width;

    // The whole input zone sits on its own background color across every row,
    // separating it from the transcript without a border.
    frame.render_widget(
        Block::default().style(Style::default().bg(app.theme.bg_input.color())),
        area,
    );

    let cols = if has_scrollbar {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(area)
    };

    // The prompt gutter keeps its own color in both focus modes; the mode
    // hint lives on the divider row above instead.
    let input_gutter_color = app.theme.prompt_gutter.color();
    let gutter_lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled(" ", Style::default().bg(input_gutter_color))))
        .collect();
    frame.render_widget(Paragraph::new(gutter_lines), cols[0]);

    let text_area = cols[2];
    let (cx, cy) = layout.cursor_pos(app.cursor_chars);
    let visible_height = text_area.height.max(1) as usize;
    let max_scroll = layout.lines.len().saturating_sub(visible_height);
    app.input_viewport.max_scroll = max_scroll;
    if app.input_viewport.follow_cursor {
        if cy < app.input_viewport.scroll {
            app.input_viewport.scroll = cy;
        } else if cy >= app.input_viewport.scroll + visible_height {
            app.input_viewport.scroll = cy - visible_height + 1;
        }
    }
    app.input_viewport.scroll = app.input_viewport.scroll.min(max_scroll);

    if app.input.is_empty() && app.read_only {
        let hint = Paragraph::new("(read-only archive: repository directory missing on disk)")
            .style(fg_style(app.theme.system_text.color()));
        frame.render_widget(hint, text_area);
    } else if app.input.is_empty() && app.session_id.is_empty() {
        let hint = Paragraph::new(format!("(agent: {})", app.agent_status))
            .style(fg_style(app.theme.system_text.color()));
        frame.render_widget(hint, text_area);
    } else {
        let visible_lines: Vec<Line<'_>> = layout
            .lines
            .iter()
            .skip(app.input_viewport.scroll)
            .take(visible_height)
            .map(|l| Line::from(Span::raw(render_editor_line_text(&l.text))))
            .collect();
        frame.render_widget(Paragraph::new(visible_lines), text_area);
    }

    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(app.input_viewport.scroll);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(Style::default().bg(app.theme.bg_input.color()));
        frame.render_stateful_widget(scrollbar, area, &mut sb_state);
    }

    if app.modal.is_none()
        && app.chat_focus == ChatFocus::Input
        && text_area.width > 0
        && text_area.height > 0
        && cy >= app.input_viewport.scroll
        && cy < app.input_viewport.scroll + visible_height
    {
        let cursor_x = text_area.x + (cx as u16).min(text_area.width.saturating_sub(1));
        let cursor_y = text_area.y + (cy - app.input_viewport.scroll) as u16;
        Some((cursor_x, cursor_y))
    } else {
        None
    }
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

