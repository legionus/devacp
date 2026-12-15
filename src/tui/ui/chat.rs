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
    let unseen_or_search = if app.has_unseen_output && !app.auto_scroll && app.max_scroll > 0 {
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
    let right_badge = match (app.loop_warning.as_deref(), unseen_or_search) {
        (Some(warn), Some(extra)) => Some(format!("{warn}{extra}")),
        (Some(warn), None) => Some(warn.to_string()),
        (None, extra) => extra,
    };

    let (left_label, left_color) = if app.chat_focus == ChatFocus::Transcript {
        (
            " Transcript (j/k:select  f:fork  x:exclude  d:delete  y:copy  |:pipe  Enter:view  /:find  n/N  Esc:input) "
                .to_string(),
            app.theme.ui_selected_gutter.color(),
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
        (text, app.theme.status_running.color())
    } else {
        (String::new(), app.theme.ui_muted.color())
    };

    if left_label.is_empty() && right_badge.is_none() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::raw(" ".repeat(width))))
                .style(Style::default().bg(app.theme.ui_divider.color())),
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
            fg_style(app.theme.status_warning.color()).add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled(
            truncate_chars(&left_label, width),
            fg_style(left_color).add_modifier(Modifier::BOLD),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(app.theme.ui_divider.color())),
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
        Block::default().style(Style::default().bg(theme.modal_bg.color())),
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
                fg_style(app.theme.ui_selected_fg.color())
                    .bg(app.theme.ui_accent.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(app.theme.ui_text.color()).add_modifier(Modifier::BOLD)
            };
            let desc_style = if selected {
                fg_style(app.theme.ui_selected_fg.color()).bg(app.theme.ui_accent.color())
            } else {
                fg_style(app.theme.ui_muted.color())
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
    .style(Style::default().bg(app.theme.modal_bg.color()));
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
                fg_style(app.theme.ui_selected_fg.color())
                    .bg(app.theme.ui_accent.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(app.theme.ui_text.color())
            };
            ListItem::new(format!("@ {path}")).style(style)
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(app.theme.modal_bg.color())),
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
    app.transcript_cache.sync_key(
        width,
        app.show_thoughts,
        app.message_format,
        app.edit_preview_lines,
        app.search_preview_lines,
        theme,
    );
    app.transcript_cache.sync_len(app.items.len());

    let block_opts = BlockRenderOpts {
        width,
        theme,
        show_thoughts: app.show_thoughts,
        message_format: app.message_format,
        edit_preview_lines: app.edit_preview_lines,
        search_preview_lines: app.search_preview_lines,
    };

    // Pass A: ensure every item has a known line count (rendering missing
    // blocks), compute total_lines and the selected message's absolute line
    // range. Hidden ThoughtBlocks render to an empty block. Messages are no
    // longer separated by `─` rules; the background color does that job.
    let mut total_lines = 0usize;
    let mut item_offsets: Vec<usize> = Vec::with_capacity(app.items.len());
    for idx in 0..app.items.len() {
        let item = &app.items[idx];
        if app.transcript_cache.count(idx).is_none() {
            let block = render_item_block(item, &block_opts);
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
            .style(Style::default().bg(theme.chat_bg.color())),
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


struct BlockRenderOpts<'a> {
    width: usize,
    theme: &'a Theme,
    show_thoughts: bool,
    message_format: MessageFormat,
    edit_preview_lines: usize,
    search_preview_lines: usize,
}

struct ToolCallRenderArgs<'a> {
    title: &'a str,
    kind: Option<&'a str>,
    status: &'a str,
    input_preview: Option<&'a str>,
    output_preview: Option<&'a str>,
}

/// Render a single `ChatItem` into a self-contained block of lines including
/// its leading separator (if needed). Returns the block with msg_start/msg_end
/// for selection highlighting.
fn render_item_block(item: &ChatItem, opts: &BlockRenderOpts<'_>) -> CachedBlock {
    let width = opts.width;
    let theme = opts.theme;
    let show_thoughts = opts.show_thoughts;
    let message_format = opts.message_format;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut msg_start = 0usize;
    let mut msg_end = 0usize;

    match item {
        ChatItem::UserMessage {
            excluded, ts, text, ..
        } => {
            msg_start = lines.len();
            let gutter = if *excluded {
                theme.chat_system_gutter.color()
            } else {
                theme.chat_user_gutter.color()
            };
            let text_color = if *excluded {
                theme.chat_system_text.color()
            } else {
                theme.chat_user_text.color()
            };
            let ts_label = ts.map(format_unix_datetime);
            let wrapped = wrap_plain_lines(text, width);
            if *excluded {
                let badge = "[excluded from context]";
                let mut header = vec![Span::styled(
                    badge,
                    fg_style(theme.chat_system_text.color()).add_modifier(Modifier::ITALIC),
                )];
                if let Some(label) = ts_label {
                    if display_width(badge) + 1 + display_width(&label) <= width {
                        append_right_aligned_span(
                            &mut header,
                            display_width(badge),
                            width,
                            label,
                            theme.ui_muted.color(),
                        );
                    } else {
                        let mut ts_spans = Vec::new();
                        append_right_aligned_span(
                            &mut ts_spans,
                            0,
                            width,
                            label,
                            theme.ui_muted.color(),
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
                        theme.ui_muted.color(),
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
                        theme.ui_muted.color(),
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
                    Some(theme.chat_thinking_gutter.color()),
                    vec![Span::styled(l, fg_style(theme.chat_thinking_text.color()))],
                ));
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(
                    Some(theme.chat_thinking_gutter.color()),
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
            render_tool_call_block(
                &mut lines,
                ToolCallRenderArgs {
                    title,
                    kind: kind.as_deref(),
                    status,
                    input_preview: input_preview.as_deref(),
                    output_preview: output_preview.as_deref(),
                },
                opts,
            );
            msg_end = lines.len();
        }
        ChatItem::PlanBlock(entries) => {
            let plan_gutter = theme.chat_plan_gutter.color();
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
                        vec![Span::styled(l, fg_style(theme.chat_plan_text.color()))],
                    ));
                }
            }
        }
        ChatItem::AssistantMessage { excluded, text, .. } => {
            msg_start = lines.len();
            if *excluded {
                let gutter = theme.chat_system_gutter.color();
                lines.push(gutter_line(
                    Some(gutter),
                    vec![Span::styled(
                        "[excluded from context]",
                        fg_style(theme.chat_system_text.color()).add_modifier(Modifier::ITALIC),
                    )],
                ));
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(theme.chat_system_text.color()))],
                    ));
                }
            } else if message_format == MessageFormat::Raw {
                let gutter = theme.chat_agent_gutter.color();
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(gutter),
                        vec![Span::styled(l, fg_style(theme.chat_agent_text.color()))],
                    ));
                }
            } else {
                render_markdown_lines(text, width, theme, &mut lines);
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(Some(theme.chat_agent_gutter.color()), Vec::new()));
            }
            msg_end = lines.len();
        }
        ChatItem::SystemNotice(text) => {
            for l in wrap_plain_lines(text, width) {
                lines.push(gutter_line(
                    Some(theme.chat_system_gutter.color()),
                    vec![Span::styled(l, fg_style(theme.chat_system_text.color()))],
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

const MAX_SANDBOX_PREVIEW_LINES: usize = 6;
const MAX_GENERIC_OUTPUT_LINES: usize = 4;
const MAX_GIT_PREVIEW_LINES: usize = 6;

fn tool_status_color(status: &str, theme: &Theme) -> Color {
    match status {
        "completed" => theme.status_ok.color(),
        "failed" | "error" => theme.status_error.color(),
        "in_progress" => theme.status_running.color(),
        _ => theme.status_pending.color(),
    }
}

fn push_wrapped_prefixed(
    lines: &mut Vec<Line<'static>>,
    gutter: Color,
    first_prefix: &str,
    cont_prefix: &str,
    text: &str,
    style: Style,
    wrap_w: usize,
) {
    let clean = sanitize_terminal_text(text);
    let wrapped = wrap_plain_lines(&clean, wrap_w);
    if wrapped.is_empty() {
        lines.push(gutter_line(
            Some(gutter),
            vec![Span::styled(first_prefix.to_string(), style)],
        ));
        return;
    }
    for (idx, chunk) in wrapped.into_iter().enumerate() {
        let prefix = if idx == 0 { first_prefix } else { cont_prefix };
        lines.push(gutter_line(
            Some(gutter),
            vec![Span::styled(format!("{prefix}{chunk}"), style)],
        ));
    }
}

fn push_edit_stats_spans(spans: &mut Vec<Span<'static>>, stats: &str, theme: &Theme) {
    let muted = fg_style(theme.ui_muted.color());
    spans.push(Span::styled(" ".to_string(), muted));
    if let Some(inner) = stats.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        let (counts, rest) = inner.split_once(", ").map_or((inner, None), |(c, r)| (c, Some(r)));
        if let Some((plus, minus)) = counts.split_once('/')
            && plus.starts_with('+')
            && minus.starts_with('-')
        {
            spans.push(Span::styled("(", muted));
            spans.push(Span::styled(
                plus.to_string(),
                fg_style(theme.diff_added.color()),
            ));
            spans.push(Span::styled("/", muted));
            spans.push(Span::styled(
                minus.to_string(),
                fg_style(theme.diff_removed.color()),
            ));
            if let Some(extra) = rest {
                spans.push(Span::styled(format!(", {extra})"), muted));
            } else {
                spans.push(Span::styled(")", muted));
            }
            return;
        }
    }
    spans.push(Span::styled(stats.to_string(), muted));
}

fn render_edit_tool_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    preview: &ParsedEditPreview,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let short_title = display_tool_title(tool.title);

    let mut header_spans = vec![Span::styled(
        short_title.to_string(),
        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
    )];
    let target_avail = opts
        .width
        .saturating_sub(display_width(short_title) + 4)
        .max(12);
    header_spans.push(Span::styled(
        format!(" {}", truncate_chars(&preview.target, target_avail)),
        fg_style(theme.tool_input.color()),
    ));
    if let Some(stats) = preview.stats.as_deref() {
        push_edit_stats_spans(&mut header_spans, stats, theme);
    }
    if tool.status != "completed" {
        header_spans.push(Span::styled(format!(" ({})", tool.status), fg_style(color)));
    }
    lines.push(gutter_line(Some(color), header_spans));

    render_diff_preview_lines(lines, color, &preview.lines, opts);

    if let Some(out) = tool.output_preview {
        if tool.status == "completed" {
            if let Some(footer) = compact_edit_output_footer(&preview.target, tool.status, out) {
                push_wrapped_prefixed(
                    lines,
                    color,
                    "  ",
                    "  ",
                    &footer,
                    fg_style(theme.ui_muted.color()),
                    opts.width.saturating_sub(2),
                );
            }
        } else {
            render_bounded_multiline_output(
                lines,
                out,
                MultilineOutputOpts {
                    gutter: color,
                    first_prefix: "  ",
                    max_lines: MAX_GENERIC_OUTPUT_LINES,
                    text_style: fg_style(theme.status_error.color()),
                    muted_color: opts.theme.ui_muted.color(),
                    wrap_w: opts.width.saturating_sub(2),
                },
            );
        }
    }
}

fn push_sandbox_stream_tail(
    lines: &mut Vec<Line<'static>>,
    gutter: Color,
    stream_lines: &[String],
    max_lines: usize,
    text_style: Style,
    opts: &BlockRenderOpts<'_>,
) {
    let wrap_w = opts.width.saturating_sub(4);
    let slice = if stream_lines.len() > max_lines {
        let keep = max_lines.saturating_sub(1).max(1);
        let hidden = stream_lines.len() - keep;
        lines.push(gutter_line(
            Some(gutter),
            vec![Span::styled(
                format!("  … ({hidden} earlier lines hidden)"),
                fg_style(opts.theme.ui_muted.color()),
            )],
        ));
        &stream_lines[stream_lines.len() - keep..]
    } else {
        stream_lines
    };
    for line in slice {
        push_wrapped_prefixed(lines, gutter, "    ", "    ", line, text_style, wrap_w);
    }
}

fn render_sandbox_tool_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    kind_badge: &str,
    arg_summary: Option<&str>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let short_title = display_tool_title(tool.title);
    let status_suffix = format!(" ({})", tool.status);

    let mut header_spans = vec![
        Span::styled(
            short_title.to_string(),
            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(kind_badge.to_string(), fg_style(theme.tool_input.color())),
        Span::styled(status_suffix.clone(), fg_style(color)),
    ];
    if let Some(elapsed) = extract_elapsed_label(tool.output_preview) {
        let left_width =
            display_width(short_title) + display_width(kind_badge) + display_width(&status_suffix);
        append_right_aligned_span(&mut header_spans, left_width, opts.width, elapsed, color);
    }
    lines.push(gutter_line(Some(color), header_spans));

    if let Some(cmd) = arg_summary.or(tool.input_preview) {
        let single = sanitize_single_line(cmd);
        push_wrapped_prefixed(
            lines,
            color,
            "  $ ",
            "    ",
            &single,
            fg_style(theme.tool_input.color()),
            opts.width.saturating_sub(4),
        );
    }

    let Some(out) = tool.output_preview else {
        return;
    };
    let Some(parsed) = parse_sandbox_output(out) else {
        render_bounded_multiline_output(
            lines,
            out,
            MultilineOutputOpts {
                gutter: color,
                first_prefix: "  ",
                max_lines: MAX_SANDBOX_PREVIEW_LINES,
                text_style: fg_style(theme.tool_output.color()),
                muted_color: theme.ui_muted.color(),
                wrap_w: opts.width.saturating_sub(2),
            },
        );
        return;
    };

    if let Some(err) = parsed.error.as_deref() {
        push_wrapped_prefixed(
            lines,
            color,
            "  error: ",
            "         ",
            err,
            fg_style(theme.status_error.color()),
            opts.width.saturating_sub(9),
        );
    }

    let stderr_color =
        if tool.status == "failed" || parsed.exit_code.as_deref().is_some_and(|c| c != "0") {
            theme.status_error.color()
        } else {
            theme.status_warning.color()
        };
    match (
        !parsed.stdout_lines.is_empty(),
        !parsed.stderr_lines.is_empty(),
    ) {
        (true, false) => push_sandbox_stream_tail(
            lines,
            color,
            &parsed.stdout_lines,
            MAX_SANDBOX_PREVIEW_LINES,
            fg_style(theme.tool_output.color()),
            opts,
        ),
        (false, true) => push_sandbox_stream_tail(
            lines,
            color,
            &parsed.stderr_lines,
            MAX_SANDBOX_PREVIEW_LINES,
            fg_style(stderr_color),
            opts,
        ),
        (true, true) => {
            push_sandbox_stream_tail(
                lines,
                color,
                &parsed.stdout_lines,
                MAX_SANDBOX_PREVIEW_LINES / 2,
                fg_style(theme.tool_output.color()),
                opts,
            );
            lines.push(gutter_line(
                Some(color),
                vec![Span::styled("  [stderr]", fg_style(stderr_color))],
            ));
            push_sandbox_stream_tail(
                lines,
                color,
                &parsed.stderr_lines,
                MAX_SANDBOX_PREVIEW_LINES / 2,
                fg_style(stderr_color),
                opts,
            );
        }
        (false, false) => {}
    }

    // Muted metadata footer line below output.
    let muted = fg_style(theme.ui_muted.color());
    let mut meta_items: Vec<Span<'static>> = Vec::new();
    if let Some(code) = parsed.exit_code.as_deref() {
        let style = if code == "0" {
            muted
        } else {
            fg_style(theme.status_error.color())
        };
        meta_items.push(Span::styled(format!("exit={code}"), style));
    } else if let Some(st) = parsed.status.as_deref()
        && st != "finished"
    {
        meta_items.push(Span::styled(format!("status={st}"), muted));
    }
    if parsed.timed_out {
        meta_items.push(Span::styled(
            "timed_out".to_string(),
            fg_style(theme.status_error.color()),
        ));
    }
    if parsed.truncated {
        meta_items.push(Span::styled(
            "truncated".to_string(),
            fg_style(theme.status_warning.color()),
        ));
    }
    if let Some(sb) = parsed.sandbox.as_deref() {
        meta_items.push(Span::styled(format!("sandbox={sb}"), muted));
    }
    if let Some(el) = parsed.elapsed.as_deref() {
        meta_items.push(Span::styled(el.to_string(), muted));
    } else if let Some(to) = parsed.timeout.as_deref() {
        meta_items.push(Span::styled(format!("timeout={to}"), muted));
    }
    if let Some(jid) = parsed.job_id.as_deref() {
        meta_items.push(Span::styled(jid.to_string(), muted));
    }

    if !meta_items.is_empty() {
        let mut footer_spans = vec![Span::styled("  ".to_string(), muted)];
        for (i, sp) in meta_items.into_iter().enumerate() {
            if i > 0 {
                footer_spans.push(Span::styled(" · ".to_string(), muted));
            }
            footer_spans.push(sp);
        }
        lines.push(gutter_line(Some(color), footer_spans));
    }
}

struct MultilineOutputOpts<'a> {
    gutter: Color,
    first_prefix: &'a str,
    max_lines: usize,
    text_style: Style,
    muted_color: Color,
    wrap_w: usize,
}

fn render_bounded_multiline_output(
    lines: &mut Vec<Line<'static>>,
    raw_output: &str,
    opts: MultilineOutputOpts<'_>,
) {
    let mut raw_lines: Vec<&str> = raw_output.lines().collect();
    while raw_lines.last().is_some_and(|l| l.trim().is_empty()) {
        raw_lines.pop();
    }
    if raw_lines.is_empty() {
        return;
    }
    let cont_prefix = " ".repeat(opts.first_prefix.chars().count());
    let shown = raw_lines.len().min(opts.max_lines);
    for (idx, line) in raw_lines.iter().take(shown).enumerate() {
        let pfx = if idx == 0 {
            opts.first_prefix
        } else {
            &cont_prefix
        };
        push_wrapped_prefixed(
            lines,
            opts.gutter,
            pfx,
            &cont_prefix,
            line,
            opts.text_style,
            opts.wrap_w,
        );
    }
    if raw_lines.len() > opts.max_lines {
        let hidden = raw_lines.len() - opts.max_lines;
        lines.push(gutter_line(
            Some(opts.gutter),
            vec![Span::styled(
                format!("  … (+{hidden} more lines)"),
                fg_style(opts.muted_color),
            )],
        ));
    }
}

struct CompactToolHeader<'a> {
    title_override: Option<&'a str>,
    summary: Option<&'a str>,
    stats: Option<&'a str>,
    right_badge: Option<(String, Color)>,
}

fn render_tool_error_output(
    lines: &mut Vec<Line<'static>>,
    color: Color,
    out: &str,
    opts: &BlockRenderOpts<'_>,
) {
    render_bounded_multiline_output(
        lines,
        out,
        MultilineOutputOpts {
            gutter: color,
            first_prefix: "  ",
            max_lines: MAX_GENERIC_OUTPUT_LINES,
            text_style: fg_style(opts.theme.status_error.color()),
            muted_color: opts.theme.ui_muted.color(),
            wrap_w: opts.width.saturating_sub(2),
        },
    );
}

fn render_diff_preview_lines(
    lines: &mut Vec<Line<'static>>,
    color: Color,
    diff_lines: &[DiffPreviewLine],
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let limit = if opts.edit_preview_lines == 0 {
        usize::MAX
    } else {
        opts.edit_preview_lines
    };
    let wrap_w = opts.width.saturating_sub(4);
    for dline in diff_lines.iter().take(limit) {
        match dline {
            DiffPreviewLine::Removed(s) => push_wrapped_prefixed(
                lines,
                color,
                "  - ",
                "    ",
                s,
                fg_style(theme.diff_removed.color()),
                wrap_w,
            ),
            DiffPreviewLine::Added(s) => push_wrapped_prefixed(
                lines,
                color,
                "  + ",
                "    ",
                s,
                fg_style(theme.diff_added.color()),
                wrap_w,
            ),
            DiffPreviewLine::Hunk(s) => push_wrapped_prefixed(
                lines,
                color,
                "  ",
                "  ",
                s,
                fg_style(theme.diff_hunk.color()),
                wrap_w,
            ),
            DiffPreviewLine::Context(s) => push_wrapped_prefixed(
                lines,
                color,
                "    ",
                "    ",
                s,
                fg_style(theme.diff_context.color()),
                wrap_w,
            ),
        }
    }
    if diff_lines.len() > limit {
        let hidden = diff_lines.len() - limit;
        lines.push(gutter_line(
            Some(color),
            vec![Span::styled(
                format!("  … (+{hidden} more lines)"),
                fg_style(theme.ui_muted.color()),
            )],
        ));
    }
}

fn push_compact_tool_header(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    header: CompactToolHeader<'_>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let short_title = header
        .title_override
        .unwrap_or_else(|| display_tool_title(tool.title));
    let mut header_spans = vec![Span::styled(
        short_title.to_string(),
        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
    )];
    let mut left_width = display_width(short_title);

    let stats_w = header.stats.map_or(0, |s| 1 + display_width(s));
    let status_suffix = (tool.status != "completed").then(|| format!(" ({})", tool.status));
    let status_w = status_suffix.as_deref().map_or(0, display_width);
    let badge_reserve = header
        .right_badge
        .as_ref()
        .map_or(0, |(b, _)| display_width(b) + 2);

    if let Some(s) = header.summary {
        let avail = opts
            .width
            .saturating_sub(left_width + 1 + stats_w + status_w + badge_reserve);
        if avail > 0 {
            let truncated = truncate_chars(s, avail);
            left_width += 1 + display_width(&truncated);
            header_spans.push(Span::styled(
                format!(" {truncated}"),
                fg_style(theme.tool_input.color()),
            ));
        }
    }
    if let Some(st) = header.stats {
        left_width += 1 + display_width(st);
        push_edit_stats_spans(&mut header_spans, st, theme);
    }
    if let Some(st) = status_suffix {
        left_width += display_width(&st);
        header_spans.push(Span::styled(st, fg_style(color)));
    }
    if let Some((badge, badge_color)) = header.right_badge
        && left_width + 1 + display_width(&badge) <= opts.width
    {
        append_right_aligned_span(&mut header_spans, left_width, opts.width, badge, badge_color);
    }
    lines.push(gutter_line(Some(color), header_spans));
}

fn render_repo_search_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    summary: Option<&str>,
    parsed: Option<&ParsedRepoSearchOutput>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let badge = if tool.status == "completed" {
        parsed.map(|p| {
            let badge_color = if p.no_hits {
                theme.status_warning.color()
            } else {
                theme.ui_muted.color()
            };
            (p.badge.clone(), badge_color)
        })
    } else {
        None
    };
    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: None,
            summary,
            stats: None,
            right_badge: badge,
        },
        opts,
    );

    if matches!(tool.status, "failed" | "error") {
        if let Some(out) = tool.output_preview {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }

    if tool.status != "completed" {
        return;
    }
    let Some(parsed) = parsed else {
        return;
    };
    if parsed.matches.is_empty() {
        return;
    }

    let limit = if opts.search_preview_lines == 0 {
        usize::MAX
    } else {
        opts.search_preview_lines
    };
    let shown = parsed.matches.len().min(limit);
    for m in parsed.matches.iter().take(shown) {
        if m.text.is_empty() {
            let loc = truncate_chars(&m.location, opts.width.saturating_sub(2));
            lines.push(gutter_line(
                Some(color),
                vec![Span::styled(
                    format!("  {loc}"),
                    fg_style(theme.tool_input.color()),
                )],
            ));
            continue;
        }
        let loc_prefix = format!("  {}: ", m.location);
        let loc_w = display_width(&loc_prefix);
        let text_avail = opts.width.saturating_sub(loc_w);
        if text_avail > 0 {
            lines.push(gutter_line(
                Some(color),
                vec![
                    Span::styled(loc_prefix, fg_style(theme.tool_input.color())),
                    Span::styled(
                        truncate_chars(&m.text, text_avail),
                        fg_style(theme.tool_output.color()),
                    ),
                ],
            ));
        } else {
            lines.push(gutter_line(
                Some(color),
                vec![Span::styled(
                    truncate_chars(&format!("  {}", m.location), opts.width),
                    fg_style(theme.tool_input.color()),
                )],
            ));
        }
    }

    let total = parsed.total_matches.max(parsed.matches.len());
    if total > shown {
        let hidden = total - shown;
        lines.push(gutter_line(
            Some(color),
            vec![Span::styled(
                format!("  … (+{hidden} more matches)"),
                fg_style(theme.ui_muted.color()),
            )],
        ));
    }
}

fn push_git_stat_summary_spans(spans: &mut Vec<Span<'static>>, summary: &str, theme: &Theme) {
    let mut run = String::new();
    let mut run_kind = 0u8; // 0 = other, 1 = '+', 2 = '-'
    let flush = |spans: &mut Vec<Span<'static>>, run: &mut String, kind: u8| {
        if run.is_empty() {
            return;
        }
        let color = match kind {
            1 => theme.diff_added.color(),
            2 => theme.diff_removed.color(),
            _ => theme.ui_muted.color(),
        };
        spans.push(Span::styled(std::mem::take(run), fg_style(color)));
    };
    for ch in summary.chars() {
        let kind = match ch {
            '+' => 1,
            '-' => 2,
            _ => 0,
        };
        if kind != run_kind {
            flush(spans, &mut run, run_kind);
            run_kind = kind;
        }
        run.push(ch);
    }
    flush(spans, &mut run, run_kind);
}

fn render_git_stat_file_line(
    lines: &mut Vec<Line<'static>>,
    color: Color,
    entry: &GitStatFileLine,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let max_w = opts.width.saturating_sub(2);
    if max_w == 0 {
        return;
    }
    let sep = " | ";
    let sum_w = display_width(&entry.summary);
    if sum_w + display_width(sep) + 6 <= max_w {
        let path_avail = max_w - sum_w - display_width(sep);
        let path_trunc = truncate_chars(&entry.path, path_avail);
        let mut spans = vec![
            Span::styled(
                format!("  {path_trunc}"),
                fg_style(theme.tool_input.color()),
            ),
            Span::styled(sep.to_string(), fg_style(theme.ui_muted.color())),
        ];
        push_git_stat_summary_spans(&mut spans, &entry.summary, theme);
        lines.push(gutter_line(Some(color), spans));
    } else {
        let combined = truncate_chars(&format!("{} | {}", entry.path, entry.summary), max_w);
        lines.push(gutter_line(
            Some(color),
            vec![Span::styled(
                format!("  {combined}"),
                fg_style(theme.tool_input.color()),
            )],
        ));
    }
}

fn render_repo_git_status_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    summary: Option<&str>,
    parsed: Option<&ParsedGitStatusOutput>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let branch_opt = parsed
        .map(|p| p.branch.as_str())
        .filter(|b| !b.is_empty());
    let header_summary = match (summary, branch_opt) {
        (Some(arg), Some(branch)) => Some(format!("{arg} · {branch}")),
        (Some(arg), None) => Some(arg.to_string()),
        (None, Some(branch)) => Some(branch.to_string()),
        (None, None) => None,
    };
    let badge = if tool.status == "completed" {
        parsed.map(|p| {
            let mut counts = Vec::new();
            if p.staged_count > 0 {
                counts.push(format!("{} staged", p.staged_count));
            }
            if p.unstaged_count > 0 {
                counts.push(format!("{} unstaged", p.unstaged_count));
            }
            if p.untracked_count > 0 {
                counts.push(format!("{} untracked", p.untracked_count));
            }
            if counts.is_empty() {
                ("clean".to_string(), theme.ui_muted.color())
            } else {
                (counts.join(" · "), theme.status_warning.color())
            }
        })
    } else {
        None
    };

    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: None,
            summary: header_summary.as_deref(),
            stats: None,
            right_badge: badge,
        },
        opts,
    );

    if matches!(tool.status, "failed" | "error") {
        if let Some(out) = tool.output_preview {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }
    if tool.status != "completed" {
        return;
    }
    let Some(parsed) = parsed else {
        return;
    };

    let mut rows: Vec<(&'static str, &str, Color, &str)> = Vec::new();
    for (code, path) in &parsed.staged {
        let code_color = if code == "D" {
            theme.diff_removed.color()
        } else {
            theme.diff_added.color()
        };
        rows.push(("  staged    ", code.as_str(), code_color, path.as_str()));
    }
    for (code, path) in &parsed.unstaged {
        let code_color = if code == "D" {
            theme.diff_removed.color()
        } else {
            theme.status_warning.color()
        };
        rows.push(("  unstaged  ", code.as_str(), code_color, path.as_str()));
    }
    for path in &parsed.untracked {
        rows.push(("  untracked ", "?", theme.ui_muted.color(), path.as_str()));
    }
    if rows.is_empty() {
        return;
    }

    let shown = rows.len().min(MAX_GIT_PREVIEW_LINES);
    for &(label, code, code_color, path) in rows.iter().take(shown) {
        let code_prefix = format!("{code} ");
        let used = display_width(label) + display_width(&code_prefix);
        let path_avail = opts.width.saturating_sub(used);
        lines.push(gutter_line(
            Some(color),
            vec![
                Span::styled(label.to_string(), fg_style(theme.ui_muted.color())),
                Span::styled(code_prefix, fg_style(code_color)),
                Span::styled(
                    truncate_chars(path, path_avail),
                    fg_style(theme.tool_output.color()),
                ),
            ],
        ));
    }

    let total = (parsed.staged_count + parsed.unstaged_count + parsed.untracked_count).max(rows.len());
    if total > shown {
        let hidden = total - shown;
        lines.push(gutter_line(
            Some(color),
            vec![Span::styled(
                format!("  … (+{hidden} more files)"),
                fg_style(theme.ui_muted.color()),
            )],
        ));
    }
}

fn render_repo_git_log_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    summary: Option<&str>,
    parsed: Option<&ParsedGitLogOutput>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let badge = if tool.status == "completed" {
        parsed.map(|p| {
            if p.no_commits {
                ("no commits".to_string(), theme.status_warning.color())
            } else {
                let n = p.commits.len();
                let word = if n == 1 { "commit" } else { "commits" };
                (format!("{n} {word}"), theme.ui_muted.color())
            }
        })
    } else {
        None
    };

    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: None,
            summary,
            stats: None,
            right_badge: badge,
        },
        opts,
    );

    if matches!(tool.status, "failed" | "error") {
        if let Some(out) = tool.output_preview {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }
    if tool.status != "completed" {
        return;
    }
    let Some(parsed) = parsed else {
        return;
    };
    if parsed.commits.is_empty() {
        return;
    }

    let shown = parsed.commits.len().min(MAX_GIT_PREVIEW_LINES);
    for entry in parsed.commits.iter().take(shown) {
        let hash_col = format!("  {} ", entry.hash);
        let date_col = format!("{} ", entry.date);
        let used = display_width(&hash_col) + display_width(&date_col);
        let subj_avail = opts.width.saturating_sub(used);
        let mut spans = vec![
            Span::styled(hash_col, fg_style(theme.tool_input.color())),
            Span::styled(date_col, fg_style(theme.ui_muted.color())),
        ];
        if subj_avail > 0 {
            spans.push(Span::styled(
                truncate_chars(&entry.subject, subj_avail),
                fg_style(theme.tool_output.color()),
            ));
        }
        lines.push(gutter_line(Some(color), spans));
    }

    if parsed.commits.len() > shown {
        let hidden = parsed.commits.len() - shown;
        lines.push(gutter_line(
            Some(color),
            vec![Span::styled(
                format!("  … (+{hidden} more commits)"),
                fg_style(theme.ui_muted.color()),
            )],
        ));
    }
}

fn render_repo_git_diff_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    summary: Option<&str>,
    parsed: Option<&ParsedGitDiffOutput>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let stats_str = (tool.status == "completed")
        .then_some(parsed)
        .flatten()
        .filter(|p| !p.no_diff)
        .map(|p| format!("(+{}/-{})", p.added, p.removed));
    let badge = if tool.status == "completed" {
        parsed.and_then(|p| {
            if p.no_diff {
                Some(("no changes".to_string(), theme.ui_muted.color()))
            } else if p.file_count > 0 {
                let word = if p.file_count == 1 { "file" } else { "files" };
                Some((format!("{} {word}", p.file_count), theme.ui_muted.color()))
            } else {
                None
            }
        })
    } else {
        None
    };

    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: None,
            summary,
            stats: stats_str.as_deref(),
            right_badge: badge,
        },
        opts,
    );

    if matches!(tool.status, "failed" | "error") {
        if let Some(out) = tool.output_preview {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }
    if tool.status != "completed" {
        return;
    }
    let Some(parsed) = parsed else {
        return;
    };
    if !parsed.lines.is_empty() {
        render_diff_preview_lines(lines, color, &parsed.lines, opts);
    }
}

fn render_repo_git_commit_block(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    summary: Option<&str>,
    parsed: Option<&ParsedGitCommitOutput>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let is_commit_tool = display_tool_title(tool.title) == "repo_git_commit";

    let stats_str = (tool.status == "completed")
        .then_some(parsed)
        .flatten()
        .filter(|p| !p.empty && (p.insertions.is_some() || p.deletions.is_some()))
        .map(|p| format!("(+{}/-{})", p.insertions.unwrap_or(0), p.deletions.unwrap_or(0)));

    let badge = if tool.status == "completed" {
        parsed.and_then(|p| {
            if p.empty {
                return Some(("empty".to_string(), theme.ui_muted.color()));
            }
            let mut parts = Vec::new();
            if let Some(hash) = p.short_hash.as_deref()
                && !summary.is_some_and(|s| s.contains(hash))
            {
                parts.push(hash.to_string());
            }
            if let Some(fc) = p.files_changed {
                let word = if fc == 1 { "file" } else { "files" };
                parts.push(format!("{fc} {word}"));
            }
            (!parts.is_empty()).then(|| (parts.join(" · "), theme.ui_muted.color()))
        })
    } else {
        None
    };

    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: None,
            summary,
            stats: stats_str.as_deref(),
            right_badge: badge,
        },
        opts,
    );

    if matches!(tool.status, "failed" | "error") {
        if let Some(out) = tool.output_preview {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }
    if tool.status != "completed" {
        return;
    }
    let Some(parsed) = parsed else {
        return;
    };

    let show_subject = !is_commit_tool || !summary.is_some_and(|s| s.contains('"'));
    if show_subject && let Some(subj) = parsed.subject.as_deref() {
        let mut spans = Vec::new();
        let mut used = 2usize;
        if let Some(hash) = parsed.short_hash.as_deref() {
            let prefix = format!("  {hash} ");
            used = display_width(&prefix);
            spans.push(Span::styled(prefix, fg_style(theme.tool_input.color())));
        } else {
            spans.push(Span::styled("  ".to_string(), fg_style(theme.tool_input.color())));
        }
        let avail = opts.width.saturating_sub(used);
        if avail > 0 {
            spans.push(Span::styled(
                truncate_chars(subj, avail),
                fg_style(theme.tool_output.color()),
            ));
        }
        lines.push(gutter_line(Some(color), spans));
    }

    if !parsed.diff_lines.is_empty() {
        render_diff_preview_lines(lines, color, &parsed.diff_lines, opts);
    } else if !parsed.stat_files.is_empty() {
        let shown = parsed.stat_files.len().min(MAX_GIT_PREVIEW_LINES);
        for entry in parsed.stat_files.iter().take(shown) {
            render_git_stat_file_line(lines, color, entry, opts);
        }
        let total = parsed
            .files_changed
            .unwrap_or(parsed.stat_files.len())
            .max(parsed.stat_files.len());
        if total > shown {
            let hidden = total - shown;
            lines.push(gutter_line(
                Some(color),
                vec![Span::styled(
                    format!("  … (+{hidden} more files)"),
                    fg_style(theme.ui_muted.color()),
                )],
            ));
        }
    }
}

fn render_tool_call_block(
    lines: &mut Vec<Line<'static>>,
    tool: ToolCallRenderArgs<'_>,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let short_title = display_tool_title(tool.title);
    let kind_badge = tool
        .kind
        .filter(|k| *k != "other")
        .map(|k| format!(" [{k}]"))
        .unwrap_or_default();
    let arg_summary = format_tool_arg_summary(tool.title, tool.input_preview);

    if short_title == "repo_search" {
        let parsed = tool.output_preview.and_then(parse_repo_search_output);
        if arg_summary.is_some() || parsed.is_some() || tool.input_preview.is_none() {
            render_repo_search_block(
                lines,
                &tool,
                arg_summary.as_deref(),
                parsed.as_ref(),
                opts,
            );
            return;
        }
    }

    if short_title == "repo_read_context"
        && (arg_summary.is_some() || tool.input_preview.is_none())
    {
        let badge = if tool.status == "completed" {
            parse_read_context_badge(arg_summary.as_deref(), tool.output_preview)
                .map(|b| (b, theme.ui_muted.color()))
        } else {
            None
        };
        push_compact_tool_header(
            lines,
            &tool,
            CompactToolHeader {
                title_override: None,
                summary: arg_summary.as_deref(),
                stats: None,
                right_badge: badge,
            },
            opts,
        );
        if matches!(tool.status, "failed" | "error")
            && let Some(out) = tool.output_preview
        {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }

    match short_title {
        "repo_git_status" => {
            let parsed = tool
                .output_preview
                .and_then(parse_repo_git_status_output);
            render_repo_git_status_block(
                lines,
                &tool,
                arg_summary.as_deref(),
                parsed.as_ref(),
                opts,
            );
            return;
        }
        "repo_git_log" => {
            let parsed = tool.output_preview.and_then(parse_repo_git_log_output);
            render_repo_git_log_block(
                lines,
                &tool,
                arg_summary.as_deref(),
                parsed.as_ref(),
                opts,
            );
            return;
        }
        "repo_git_diff" => {
            let parsed = tool.output_preview.and_then(parse_repo_git_diff_output);
            render_repo_git_diff_block(
                lines,
                &tool,
                arg_summary.as_deref(),
                parsed.as_ref(),
                opts,
            );
            return;
        }
        "repo_git_show" | "repo_git_commit" => {
            let parsed = tool.output_preview.and_then(parse_repo_git_commit_output);
            render_repo_git_commit_block(
                lines,
                &tool,
                arg_summary.as_deref(),
                parsed.as_ref(),
                opts,
            );
            return;
        }
        _ => {}
    }

    let compact_readonly = tool.status == "completed"
        && is_compact_readonly_mcp_tool(tool.title)
        && (arg_summary.is_some() || tool.input_preview.is_none());

    if compact_readonly {
        push_compact_tool_header(
            lines,
            &tool,
            CompactToolHeader {
                title_override: None,
                summary: arg_summary.as_deref(),
                stats: None,
                right_badge: None,
            },
            opts,
        );
        return;
    }

    if let Some(preview) = parse_edit_preview(tool.title, tool.input_preview, tool.output_preview) {
        render_edit_tool_block(lines, &tool, &preview, opts);
        return;
    }

    if is_sandbox_exec_title(tool.title) || is_sandbox_job_status_title(tool.title) {
        render_sandbox_tool_block(lines, &tool, &kind_badge, arg_summary.as_deref(), opts);
        return;
    }

    if let Some(file_read) =
        parse_agent_file_read(tool.title, tool.kind, tool.input_preview, tool.output_preview)
    {
        match file_read {
            ParsedAgentFileRead::McpSchema {
                server,
                tool: tool_name,
            } => {
                let badge = Some((
                    server.unwrap_or_else(|| "schema".to_string()),
                    theme.ui_muted.color(),
                ));
                push_compact_tool_header(
                    lines,
                    &tool,
                    CompactToolHeader {
                        title_override: Some("mcp_schema"),
                        summary: Some(&tool_name),
                        stats: None,
                        right_badge: badge,
                    },
                    opts,
                );
            }
            ParsedAgentFileRead::FileRead { summary, badge } => {
                let right_badge = (tool.status == "completed")
                    .then_some(badge)
                    .flatten()
                    .map(|b| (b, theme.ui_muted.color()));
                push_compact_tool_header(
                    lines,
                    &tool,
                    CompactToolHeader {
                        title_override: Some("File"),
                        summary: Some(&summary),
                        stats: None,
                        right_badge,
                    },
                    opts,
                );
            }
        }
        if matches!(tool.status, "failed" | "error")
            && let Some(out) = tool.output_preview
        {
            render_tool_error_output(lines, color, out, opts);
        }
        return;
    }

    let header_spans = vec![
        Span::styled(
            short_title.to_string(),
            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(kind_badge, fg_style(theme.tool_input.color())),
        Span::styled(format!(" ({})", tool.status), fg_style(color)),
    ];
    lines.push(gutter_line(Some(color), header_spans));
    if let Some(inp_line) = arg_summary.as_deref().or(tool.input_preview) {
        let single = truncate_chars(&sanitize_single_line(inp_line), 240);
        push_wrapped_prefixed(
            lines,
            color,
            "  in: ",
            "      ",
            &single,
            fg_style(theme.tool_input.color()),
            opts.width.saturating_sub(6),
        );
    }
    if let Some(out) = tool.output_preview {
        render_bounded_multiline_output(
            lines,
            out,
            MultilineOutputOpts {
                gutter: color,
                first_prefix: " out: ",
                max_lines: MAX_GENERIC_OUTPUT_LINES,
                text_style: fg_style(theme.tool_output.color()),
                muted_color: theme.ui_muted.color(),
                wrap_w: opts.width.saturating_sub(6),
            },
        );
    }
}

fn highlight_selected_message(
    lines: &mut [Line<'static>],
    msg_start: usize,
    msg_end: usize,
    theme: &Theme,
    width: usize,
) {
    // Paint the selected message band with `ui_selected_bg`, but keep the first
    // (gutter) cell in its own per-message color so the type indicator stays
    // visible. Cells are painted left-to-right, so appending a filler span
    // alone would not cover cells already owned by gutter/text spans: patch
    // every span's background and append a full-width filler for the empty
    // tail (Paragraph clips it at the render area width).
    let bg = theme.ui_selected_bg.color();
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
        Block::default().style(Style::default().bg(app.theme.chat_input_bg.color())),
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
    let input_gutter_color = app.theme.chat_user_gutter.color();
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
            .style(fg_style(app.theme.ui_muted.color()));
        frame.render_widget(hint, text_area);
    } else if app.input.is_empty() && app.session_id.is_empty() {
        let hint = Paragraph::new(format!("(agent: {})", app.agent_status))
            .style(fg_style(app.theme.ui_muted.color()));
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
            .style(Style::default().bg(app.theme.chat_input_bg.color()));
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

