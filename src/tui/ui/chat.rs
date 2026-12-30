// SPDX-License-Identifier: GPL-2.0-or-later

//! Chat view layout: virtualized transcript, divider, prompt input,
//! autocomplete popups, and chat status bar.

use super::*;
use crate::keybindings::BindContext;
use crate::rc::commands::CommandId;

pub(super) fn render_chat(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let mb_kind = app.minibuffer.as_ref().map(|m| m.kind);
    let layout = if let Some(mb) = app.minibuffer.as_ref() {
        measure_input_box(
            area.width,
            area.height,
            &mb.buf.text,
            minibuffer_prefix(mb.kind),
        )
    } else {
        measure_input_box(area.width, area.height, &app.input, "")
    };

    // Unified layout: transcript fills the top, optional pinned plan strip,
    // staged attachments strip, and queued prompt strip sit directly above
    // the divider, then the input/minibuffer zone, then the status bar.
    let base_reserved = layout.height.saturating_add(5);
    let queued_height = u16::from(!app.queued_prompts.is_empty() && area.height > base_reserved);
    let attachments_height = u16::from(
        !app.pending_attachments.is_empty()
            && area.height > base_reserved.saturating_add(queued_height),
    );
    let available_for_plan = area.height.saturating_sub(
        base_reserved
            .saturating_add(queued_height)
            .saturating_add(attachments_height),
    );
    let plan_height = measure_plan_banner_height(app, available_for_plan);

    let mut constraints = vec![Constraint::Min(3)];
    if plan_height > 0 {
        constraints.push(Constraint::Length(plan_height));
    }
    if attachments_height > 0 {
        constraints.push(Constraint::Length(attachments_height));
    }
    if queued_height > 0 {
        constraints.push(Constraint::Length(queued_height));
    }
    constraints.push(Constraint::Length(1));
    constraints.push(Constraint::Length(layout.height));
    constraints.push(Constraint::Length(1));
    let rects = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let mut cursor = 0usize;
    let Some(&transcript_rect) = rects.get(cursor) else {
        return;
    };
    cursor += 1;
    let plan_rect = if plan_height > 0 {
        let r = rects.get(cursor).copied();
        cursor += 1;
        r
    } else {
        None
    };
    let attachments_rect = if attachments_height > 0 {
        let r = rects.get(cursor).copied();
        cursor += 1;
        r
    } else {
        None
    };
    let queued_rect = if queued_height > 0 {
        let r = rects.get(cursor).copied();
        cursor += 1;
        r
    } else {
        None
    };
    let (Some(&divider_rect), Some(&input_rect), Some(&status_rect)) = (
        rects.get(cursor),
        rects.get(cursor + 1),
        rects.get(cursor + 2),
    ) else {
        return;
    };

    app.mouse_layout = crate::tui::app::MouseLayoutCache::default();
    app.mouse_layout.transcript_area = Some(transcript_rect);
    app.mouse_layout.plan_banner_area = plan_rect;
    app.mouse_layout.input_area = Some(input_rect);
    render_transcript(frame, transcript_rect, app);
    if let Some(rect) = plan_rect {
        render_plan_banner(frame, rect, app);
    }
    if let Some(rect) = attachments_rect {
        render_attachments_strip(frame, rect, app);
    }
    if let Some(rect) = queued_rect {
        render_queued_prompts_strip(frame, rect, app);
    }
    render_divider(frame, divider_rect, app);
    let cursor_pos = if mb_kind.is_some() {
        render_minibuffer_row(frame, input_rect, app, &layout)
    } else {
        render_input(frame, input_rect, app, &layout)
    };
    if let Some(pos) = cursor_pos {
        frame.set_cursor_position((pos.0, pos.1));
        app.cursor_pos = Some(pos);
    }
    render_status_bar(frame, status_rect, app);

    // Floating autocomplete popups anchor directly above the divider row.
    if app.modal.is_none() {
        if mb_kind == Some(MinibufferKind::Command) {
            if let Some(state) = &app.command_popup {
                render_command_popup(
                    frame,
                    area,
                    divider_rect.y,
                    &app.theme,
                    state,
                    &app.command_matcher,
                );
            }
        } else if mb_kind == Some(MinibufferKind::HistorySearch) {
            if let Some(hs) = &app.history_search {
                render_history_search_popup(frame, area, divider_rect.y, &app.theme, hs);
            }
        } else if mb_kind.is_none() {
            if let Some(state) = &app.slash_popup {
                render_command_popup(
                    frame,
                    area,
                    divider_rect.y,
                    &app.theme,
                    state,
                    &app.slash_matcher,
                );
            } else if app.file_popup.is_some() {
                render_file_popup(frame, area, divider_rect.y, app);
            }
        }
    }
}

const MAX_EXPANDED_PLAN_BANNER_HEIGHT: u16 = 7;

fn measure_plan_banner_height(app: &AppState, max_height: u16) -> u16 {
    if max_height == 0 || app.plan_banner_mode == PlanBannerMode::Hidden {
        return 0;
    }
    let Some(plan) = app.featured_active_plan() else {
        return 0;
    };
    match app.plan_banner_mode {
        PlanBannerMode::Hidden => 0,
        PlanBannerMode::Compact => 1,
        PlanBannerMode::Expanded => {
            let content_rows = match &plan.content {
                PlanContent::Items { entries } => entries.len(),
                PlanContent::Markdown { content, .. } => content.lines().count().max(1),
            };
            let desired = 1u16.saturating_add(u16::try_from(content_rows).unwrap_or(u16::MAX));
            desired
                .clamp(2, MAX_EXPANDED_PLAN_BANNER_HEIGHT)
                .min(max_height)
        }
    }
}

fn plan_banner_hint(app: &AppState) -> String {
    let toggle = app
        .keymap
        .primary_key_for(BindContext::Chat, CommandId::PlanToggle);
    let open = app
        .keymap
        .primary_key_for(BindContext::Chat, CommandId::PlanPopup);
    match (toggle, open) {
        (Some(t), Some(o)) => format!("{t}:view  {o}:full"),
        (Some(t), None) => format!("{t}:view  :plan-popup"),
        (None, Some(o)) => format!("{o}:plan-popup"),
        (None, None) => ":plan-popup".to_string(),
    }
}

fn plan_banner_prefix_spans(app: &AppState, plan: &PlanState) -> Vec<Span<'static>> {
    let theme = &app.theme;
    let plan_gutter = theme.chat_plan_gutter.color();
    let title = plan.display_title();
    let header_title = if title == "Plan" {
        "Plan".to_string()
    } else {
        format!("Plan: {title}")
    };
    let mut spans = vec![Span::styled(
        header_title,
        fg_style(plan_gutter).add_modifier(Modifier::BOLD),
    )];
    if let Some((done, total)) = plan.progress_counts() {
        spans.push(Span::styled(
            format!(" [{done}/{total}]"),
            fg_style(theme.ui_muted.color()),
        ));
    }
    let extra = app.active_plan_count().saturating_sub(1);
    if extra > 0 {
        spans.push(Span::styled(
            format!(" (+{extra})"),
            fg_style(theme.status_running.color()),
        ));
    }
    spans
}

fn build_plan_banner_header(app: &AppState, plan: &PlanState, inner_w: usize) -> Line<'static> {
    let theme = &app.theme;
    let plan_gutter = theme.chat_plan_gutter.color();
    let mut spans = plan_banner_prefix_spans(app, plan);
    let hint = plan_banner_hint(app);
    let left_w = spans_width(&spans) as usize;
    if left_w + 2 + display_width(&hint) <= inner_w {
        append_right_aligned_span(&mut spans, left_w, inner_w, hint, theme.ui_muted.color());
    }
    gutter_line(Some(plan_gutter), spans)
}

fn render_plan_banner(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(plan) = app.featured_active_plan().cloned() else {
        return;
    };
    let theme = &app.theme;
    let plan_gutter = theme.chat_plan_gutter.color();
    let inner_w = area.width.saturating_sub(2) as usize;
    let mut out: Vec<Line<'static>> = Vec::with_capacity(area.height as usize);

    if app.plan_banner_mode == PlanBannerMode::Compact || area.height == 1 {
        let mut spans = plan_banner_prefix_spans(app, &plan);
        let hint = plan_banner_hint(app);
        let hint_w = display_width(&hint);
        let left_w = spans_width(&spans) as usize;
        let reserve_hint = inner_w > left_w + hint_w + 16;
        let avail_preview =
            inner_w.saturating_sub(left_w + if reserve_hint { hint_w + 2 } else { 0 });

        if let Some((mark_opt, preview)) = plan.current_step_preview()
            && avail_preview >= 6
        {
            let sep = "  ";
            let mark_str = mark_opt.map(|m| format!("{m} ")).unwrap_or_default();
            let prefix_w = display_width(sep) + display_width(&mark_str);
            if avail_preview > prefix_w + 2 {
                let text =
                    truncate_chars(&sanitize_single_line(&preview), avail_preview - prefix_w);
                spans.push(Span::raw(sep));
                if let Some(m) = mark_opt {
                    let (_, mc) = plan_status_mark(
                        match m {
                            "[x]" => Some("completed"),
                            "[~]" => Some("in_progress"),
                            _ => Some("pending"),
                        },
                        theme,
                    );
                    spans.push(Span::styled(format!("{m} "), fg_style(mc)));
                }
                spans.push(Span::styled(text, fg_style(theme.chat_plan_text.color())));
            }
        }
        if reserve_hint {
            let cur_w = spans_width(&spans) as usize;
            append_right_aligned_span(&mut spans, cur_w, inner_w, hint, theme.ui_muted.color());
        }
        out.push(gutter_line(Some(plan_gutter), spans));
    } else {
        out.push(build_plan_banner_header(app, &plan, inner_w));
        let body_rows = area.height.saturating_sub(1) as usize;
        match &plan.content {
            PlanContent::Items { entries } => {
                let focus_idx = entries
                    .iter()
                    .position(|e| e.status.as_deref() == Some("in_progress"))
                    .or_else(|| {
                        entries
                            .iter()
                            .position(|e| e.status.as_deref() != Some("completed"))
                    })
                    .unwrap_or(0);
                let (mut start, mut end) = if entries.len() <= body_rows {
                    (0, entries.len())
                } else {
                    let half = body_rows / 2;
                    let s = focus_idx.saturating_sub(half);
                    let e = (s + body_rows).min(entries.len());
                    let s = e.saturating_sub(body_rows);
                    (s, e)
                };
                let has_earlier = start > 0 && body_rows >= 3;
                if has_earlier {
                    start += 1;
                }
                let has_later = end < entries.len() && body_rows >= 2;
                if has_later && end > start {
                    end -= 1;
                }
                if has_earlier {
                    out.push(gutter_line(
                        Some(plan_gutter),
                        vec![Span::styled(
                            format!("… +{start} earlier"),
                            fg_style(theme.ui_muted.color()),
                        )],
                    ));
                }
                for entry in entries.get(start..end).unwrap_or_default() {
                    let (mark, mark_color) = plan_status_mark(entry.status.as_deref(), theme);
                    let prio_tag = plan_priority_tag(entry.priority, theme);
                    let prefix_w = mark.len() + 1 + prio_tag.as_ref().map_or(0, |(t, _)| t.len());
                    let avail = inner_w.saturating_sub(prefix_w);
                    let text = truncate_chars(&sanitize_single_line(&entry.content), avail);
                    let mut spans = vec![Span::styled(format!("{mark} "), fg_style(mark_color))];
                    if let Some((tag, c)) = prio_tag {
                        spans.push(Span::styled(tag, fg_style(c)));
                    }
                    spans.push(Span::styled(text, fg_style(theme.chat_plan_text.color())));
                    out.push(gutter_line(Some(plan_gutter), spans));
                }
                if has_later {
                    let remaining = entries.len().saturating_sub(end);
                    out.push(gutter_line(
                        Some(plan_gutter),
                        vec![Span::styled(
                            format!("… +{remaining} more"),
                            fg_style(theme.ui_muted.color()),
                        )],
                    ));
                }
            }
            PlanContent::Markdown { content, .. } => {
                let md_w = inner_w.max(8);
                let content_hash = crate::tui::transcript_cache::render_cache_hash(content);
                let cache_hit = app.ui_caches.plan_banner_md.as_ref().is_some_and(|c| {
                    c.content_hash == content_hash && c.width == md_w && c.theme == app.theme
                });
                if !cache_hit {
                    let mut rendered = Vec::new();
                    render_markdown_lines(content, md_w, &app.theme, &mut rendered);
                    app.ui_caches.plan_banner_md =
                        Some(crate::tui::transcript_cache::CachedMarkdownLines {
                            key_id: String::new(),
                            version: 0,
                            content_hash,
                            width: md_w,
                            theme: app.theme.clone(),
                            lines: rendered,
                        });
                }
                let theme = &app.theme;
                let rendered = app
                    .ui_caches
                    .plan_banner_md
                    .as_ref()
                    .map(|c| c.lines.as_slice())
                    .unwrap_or_default();
                let truncated = rendered.len() > body_rows;
                let take = if truncated {
                    body_rows.saturating_sub(1)
                } else {
                    body_rows
                };
                for line in rendered.iter().take(take) {
                    out.push(gutter_line(Some(plan_gutter), line.spans.clone()));
                }
                if truncated {
                    let remaining = content.lines().count().saturating_sub(take);
                    out.push(gutter_line(
                        Some(plan_gutter),
                        vec![Span::styled(
                            format!("… (+{remaining} more lines, :plan-popup to view)"),
                            fg_style(theme.ui_muted.color()),
                        )],
                    ));
                }
            }
        }
    }

    frame.render_widget(
        Paragraph::new(out).style(Style::default().bg(theme.chat_bg.color())),
        area,
    );
}

fn render_chat_strip(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    gutter: Color,
    label: &str,
    preview: &str,
    hint: &str,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let inner_w = area.width.saturating_sub(2) as usize;
    let mut spans = vec![Span::styled(
        label.to_string(),
        fg_style(gutter).add_modifier(Modifier::BOLD),
    )];
    let left_w = spans_width(&spans) as usize;
    let hint_w = display_width(hint);
    let reserve_hint = !hint.is_empty() && inner_w > left_w + hint_w + 10;
    let avail_preview = inner_w.saturating_sub(left_w + if reserve_hint { hint_w + 2 } else { 0 });
    if avail_preview > 0 && !preview.is_empty() {
        spans.push(Span::styled(
            truncate_chars(preview, avail_preview),
            fg_style(theme.ui_text.color()),
        ));
    }
    if reserve_hint {
        let cur_w = spans_width(&spans) as usize;
        append_right_aligned_span(
            &mut spans,
            cur_w,
            inner_w,
            hint.to_string(),
            theme.ui_muted.color(),
        );
    }
    frame.render_widget(
        Paragraph::new(vec![gutter_line(Some(gutter), spans)])
            .style(Style::default().bg(theme.chat_bg.color())),
        area,
    );
}

fn render_attachments_strip(frame: &mut Frame, area: Rect, app: &AppState) {
    if app.pending_attachments.is_empty() {
        return;
    }
    let label = format!("Attached ({}): ", app.pending_attachments.len());
    let preview = app
        .pending_attachments
        .iter()
        .enumerate()
        .map(|(i, att)| format!("[{}] {}", i + 1, sanitize_single_line(&att.label)))
        .collect::<Vec<_>>()
        .join("  ");
    render_chat_strip(
        frame,
        area,
        &app.theme,
        app.theme.ui_accent.color(),
        &label,
        &preview,
        ":attach clear",
    );
}

fn render_queued_prompts_strip(frame: &mut Frame, area: Rect, app: &AppState) {
    let Some(first) = app.queued_prompts.front() else {
        return;
    };
    let label = format!("Queued ({}): ", app.queued_prompts.len());
    let preview = sanitize_single_line(first);
    render_chat_strip(
        frame,
        area,
        &app.theme,
        app.theme.status_pending.color(),
        &label,
        &preview,
        "↑:edit  Esc:clear",
    );
}

/// Render the divider row separating the transcript from the prompt input:
/// transcript mode hints, live turn spinner + elapsed timer while generating,
/// and a right-aligned new-output badge when scrolled up.
fn render_divider(frame: &mut Frame, area: Rect, app: &AppState) {
    let width = area.width as usize;
    let unseen_or_search = if app
        .minibuffer
        .as_ref()
        .is_some_and(|m| m.kind == MinibufferKind::HistorySearch)
    {
        app.history_search.as_ref().map(|hs| {
            let total = hs.matches.len();
            let pos = if total == 0 { 0 } else { hs.selected + 1 };
            format!(" {pos}/{total} ")
        })
    } else if app.has_unseen_output && !app.auto_scroll && app.max_scroll > 0 {
        Some(match app.chat_focus {
            ChatFocus::Transcript => " ↓ New output (G) ".to_string(),
            ChatFocus::Input => {
                format!(
                    " ↓ New output ({}) ",
                    app.keymap
                        .display_keys_for(BindContext::Chat, CommandId::ScrollDown)
                )
            }
        })
    } else if app.chat_focus == ChatFocus::Transcript
        && !app.transcript_search_query.trim().is_empty()
    {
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
    let stashed_badge = app.stashed_prompt.is_some().then_some(" [stashed] ");
    let right_badge = match (app.loop_warning.as_deref(), stashed_badge, unseen_or_search) {
        (None, None, None) => None,
        (warn, stash, extra) => {
            let mut s = String::new();
            if let Some(w) = warn {
                s.push_str(w);
            }
            if let Some(st) = stash {
                s.push_str(st);
            }
            if let Some(e) = extra {
                s.push_str(&e);
            }
            Some(s)
        }
    };

    let (left_label, left_color) = if app
        .minibuffer
        .as_ref()
        .is_some_and(|m| m.kind == MinibufferKind::Command)
    {
        (
            " Command (Tab:complete  Up/Down:history  Enter:run  Esc:cancel) ".to_string(),
            app.theme.ui_command_gutter.color(),
        )
    } else if app
        .minibuffer
        .as_ref()
        .is_some_and(|m| m.kind == MinibufferKind::HistorySearch)
    {
        (
            " History Search (Ctrl+r/Down:older  Up:newer  Enter/Tab:insert  Esc:cancel) "
                .to_string(),
            app.theme.ui_command_gutter.color(),
        )
    } else if app.chat_focus == ChatFocus::Transcript {
        (
            " Transcript (j/k:select  f:fork  x:exclude  d:delete  y:copy  |:pipe  Enter:view  /:find  n/N  Esc:input) "
                .to_string(),
            app.theme.ui_selected_gutter.color(),
        )
    } else if app.is_generating {
        let spinner = spinner_frame(app.tick);
        let phase = app.active_turn_phase();
        let cancel = app
            .keymap
            .display_keys_for(BindContext::Chat, CommandId::Cancel);
        let text = match app.turn_started_at {
            Some(started) => format!(
                " {spinner} {phase} {}  ({cancel}: cancel)",
                format_duration_compact(started.elapsed())
            ),
            None => format!(" {spinner} {phase}  ({cancel}: cancel)"),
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

const MAX_HISTORY_POPUP_ROWS: usize = 8;

/// Render the reverse history search popup above the divider row.
fn render_history_search_popup(
    frame: &mut Frame,
    area: Rect,
    anchor_y: u16,
    theme: &Theme,
    state: &crate::tui::app::HistorySearchState,
) {
    if state.matches.is_empty() {
        return;
    }
    let content_rows = state.matches.len().min(MAX_HISTORY_POPUP_ROWS);
    let Some(popup) = render_popup_anchor(frame, area, anchor_y, content_rows, theme) else {
        return;
    };
    let scroll = state
        .selected
        .saturating_sub(popup.height.saturating_sub(1) as usize);
    let max_w = popup.width.saturating_sub(2) as usize;
    let items: Vec<ListItem> = state
        .matches
        .iter()
        .enumerate()
        .skip(scroll)
        .take(popup.height as usize)
        .map(|(i, &idx)| {
            let text = state.entries.get(idx).map(String::as_str).unwrap_or("");
            let preview = truncate_chars(&sanitize_single_line(text), max_w);
            let style = if i == state.selected {
                fg_style(theme.modal_selected_fg.color())
                    .bg(theme.ui_accent.color())
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color())
            };
            ListItem::new(format!(" {preview}")).style(style)
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.modal_bg.color())),
        popup,
    );
}

/// Render the `@path` fuzzy file autocomplete popup above the chat input.
fn render_file_popup(frame: &mut Frame, area: Rect, anchor_y: u16, app: &AppState) {
    let Some(state) = &app.file_popup else { return };
    if state.matches.is_empty() {
        return;
    }
    let content_rows = state
        .matches
        .len()
        .min(crate::tui::file_complete::MAX_FILE_POPUP_ROWS);
    let Some(popup) = render_popup_anchor(frame, area, anchor_y, content_rows, &app.theme) else {
        return;
    };
    let scroll = state
        .selected
        .saturating_sub(popup.height.saturating_sub(1) as usize);

    let items: Vec<ListItem> = state
        .matches
        .iter()
        .enumerate()
        .skip(scroll)
        .take(popup.height as usize)
        .map(|(i, &idx)| {
            let path = sanitize_single_line(app.file_matcher.path(idx).unwrap_or(""));
            let style = if i == state.selected {
                fg_style(app.theme.modal_selected_fg.color())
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

fn get_or_render_block<'a>(
    cache: &'a mut TranscriptRenderCache,
    items: &[ChatItem],
    idx: usize,
    opts: &BlockRenderOpts<'_>,
) -> Option<&'a CachedBlock> {
    if cache.get(idx).is_none() {
        let item = items.get(idx)?;
        let block = render_item_block(item, opts);
        cache.store(idx, block);
    }
    cache.get(idx)
}

use crate::tui::transcript_cache::ToolGroupSlot;

fn estimate_wrapped_lines(text: &str, width: usize) -> usize {
    let w = width.max(1);
    text.lines()
        .map(|l| (display_width(l).div_ceil(w)).max(1))
        .sum::<usize>()
        .max(1)
}

fn estimate_item_height(item: &ChatItem, width: usize, show_thoughts: bool) -> usize {
    match item {
        ChatItem::ThoughtBlock { text, .. } => {
            if !show_thoughts {
                0
            } else {
                estimate_wrapped_lines(text, width)
            }
        }
        ChatItem::UserMessage { text, .. } | ChatItem::AssistantMessage { text, .. } => {
            estimate_wrapped_lines(text, width)
        }
        ChatItem::ToolCallBlock {
            output_preview,
            display,
            ..
        } => {
            let body_lines = if let Some(d) = display {
                let extra = match &d.body {
                    crate::tool_display::ToolDisplayBody::None => 0,
                    crate::tool_display::ToolDisplayBody::Lines { rows, .. } => rows.len(),
                    crate::tool_display::ToolDisplayBody::Diff {
                        header_row,
                        lines,
                        footer,
                    } => {
                        lines.len()
                            + usize::from(header_row.is_some())
                            + usize::from(footer.is_some())
                    }
                    crate::tool_display::ToolDisplayBody::Command {
                        stdout_lines,
                        stderr_lines,
                        footer,
                        error,
                        ..
                    } => {
                        stdout_lines.len()
                            + stderr_lines.len()
                            + usize::from(!footer.is_empty())
                            + usize::from(error.is_some())
                            + 1
                    }
                };
                extra.saturating_add(1)
            } else if let Some(preview) = output_preview.as_deref()
                && !preview.is_empty()
            {
                estimate_wrapped_lines(preview, width).min(16)
            } else {
                1
            };
            body_lines.saturating_add(1)
        }
        ChatItem::SystemNotice(text) => estimate_wrapped_lines(text, width),
    }
}

fn recompute_item_offsets(item_heights: &[usize]) -> (Vec<usize>, usize, Option<usize>) {
    let last_visible_idx = item_heights.iter().rposition(|&h| h > 0);
    let mut total_lines = 0usize;
    let mut item_offsets = Vec::with_capacity(item_heights.len());
    for (idx, &h) in item_heights.iter().enumerate() {
        item_offsets.push(total_lines);
        if h == 0 {
            continue;
        }
        total_lines += h;
        if last_visible_idx.is_some_and(|last| idx < last) {
            total_lines += 1;
        }
    }
    (item_offsets, total_lines, last_visible_idx)
}

fn classify_tool_group_item(item: &ChatItem, counts: &mut (usize, usize, usize)) {
    let ChatItem::ToolCallBlock {
        title,
        kind,
        display,
        ..
    } = item
    else {
        counts.2 += 1;
        return;
    };
    match kind.as_deref() {
        Some("read") => {
            counts.0 += 1;
            return;
        }
        Some("search") => {
            counts.1 += 1;
            return;
        }
        _ => {}
    }
    let short_title = display
        .as_ref()
        .map(|d| d.tool.as_str())
        .unwrap_or_else(|| display_tool_title(title));
    match crate::mcp::tools::classify_tui_tool_label(short_title) {
        crate::mcp::tools::TuiToolClass::Read => counts.0 += 1,
        crate::mcp::tools::TuiToolClass::Search => counts.1 += 1,
        _ => counts.2 += 1,
    }
}

fn compute_tool_group_slots(items: &[ChatItem]) -> Vec<ToolGroupSlot> {
    let mut slots = vec![ToolGroupSlot::Normal; items.len()];
    let mut i = 0usize;
    while i < items.len() {
        let Some(item) = items.get(i) else {
            break;
        };
        if !crate::tui::app::is_collapsible_read_only_tool(item) {
            i += 1;
            continue;
        }
        let start = i;
        let mut counts = (0usize, 0usize, 0usize);
        while let Some(curr) = items.get(i)
            && crate::tui::app::is_collapsible_read_only_tool(curr)
        {
            classify_tool_group_item(curr, &mut counts);
            i += 1;
        }
        let run_len = i - start;
        if run_len >= 2 {
            if let Some(slot) = slots.get_mut(start) {
                *slot = ToolGroupSlot::GroupHeader {
                    count: run_len,
                    reads: counts.0,
                    searches: counts.1,
                    other: counts.2,
                };
            }
            if let Some(rest) = slots.get_mut(start + 1..i) {
                rest.fill(ToolGroupSlot::FoldedMember);
            }
        }
    }
    slots
}

fn render_collapsed_tool_group_line(
    count: usize,
    reads: usize,
    searches: usize,
    other: usize,
    theme: &Theme,
) -> Line<'static> {
    let mut parts: Vec<String> = Vec::new();
    if reads > 0 {
        parts.push(if reads == 1 {
            "1 file".to_string()
        } else {
            format!("{reads} files")
        });
    }
    if searches > 0 {
        parts.push(if searches == 1 {
            "1 search".to_string()
        } else {
            format!("{searches} searches")
        });
    }
    if other > 0 {
        parts.push(if other == 1 {
            "1 tool".to_string()
        } else {
            format!("{other} tools")
        });
    }
    let summary = parts.join(", ");
    gutter_line(
        Some(theme.status_ok.color()),
        vec![
            Span::styled(
                format!("▸ Explored {summary} ({count} calls)"),
                fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" (Ctrl+x Ctrl+o: expand)", fg_style(theme.ui_muted.color())),
        ],
    )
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

    if !app
        .transcript_cache
        .has_tool_group_slots(app.collapse_tools)
    {
        let slots = if app.collapse_tools {
            compute_tool_group_slots(&app.items)
        } else {
            Vec::new()
        };
        app.transcript_cache
            .store_tool_group_slots(app.collapse_tools, slots);
    }
    let collapse_tools = app.collapse_tools;
    let visible_height = area.height as usize;
    let sel_idx_opt = (app.chat_focus == ChatFocus::Transcript)
        .then(|| app.selected_message_index())
        .flatten();

    // Pass A: use cached exact heights where available and fast arithmetic
    // estimates for uncached offscreen blocks so resize stays responsive.
    let mut item_heights: Vec<usize> = Vec::with_capacity(app.items.len());
    for (idx, item) in app.items.iter().enumerate() {
        let h = match app.transcript_cache.tool_group_slot(collapse_tools, idx) {
            ToolGroupSlot::FoldedMember => 0,
            ToolGroupSlot::GroupHeader { .. } => 1,
            ToolGroupSlot::Normal => app
                .transcript_cache
                .count(idx)
                .unwrap_or_else(|| estimate_item_height(item, width, app.show_thoughts)),
        };
        item_heights.push(h);
    }

    let mut item_offsets: Vec<usize>;
    let mut total_lines: usize;
    let mut last_visible_idx: Option<usize>;
    let mut selected_line_range: Option<(usize, usize)>;

    // Materialize exact rendered blocks only for items intersecting the viewport
    // (plus the selected item when transcript focus is active), converging in
    // at most 3 iterations so scrolling and selection remain pixel-exact.
    let mut iter = 0usize;
    loop {
        (item_offsets, total_lines, last_visible_idx) = recompute_item_offsets(&item_heights);

        selected_line_range = None;
        if let Some(sel_idx) = sel_idx_opt
            && let Some(&abs_start) = item_offsets.get(sel_idx)
        {
            match app
                .transcript_cache
                .tool_group_slot(collapse_tools, sel_idx)
            {
                ToolGroupSlot::FoldedMember => {}
                ToolGroupSlot::GroupHeader { .. } => {
                    selected_line_range = Some((abs_start, abs_start + 1));
                }
                ToolGroupSlot::Normal => {
                    if let Some(block) = get_or_render_block(
                        &mut app.transcript_cache,
                        &app.items,
                        sel_idx,
                        &block_opts,
                    ) {
                        let exact_h = block.lines.len();
                        if let Some(slot) = item_heights.get_mut(sel_idx)
                            && *slot != exact_h
                        {
                            *slot = exact_h;
                            (item_offsets, total_lines, last_visible_idx) =
                                recompute_item_offsets(&item_heights);
                        }
                        if let Some(&updated_start) = item_offsets.get(sel_idx) {
                            selected_line_range = Some((
                                updated_start + block.msg_start,
                                updated_start + block.msg_end,
                            ));
                        }
                    }
                }
            }
        }

        app.max_scroll = total_lines.saturating_sub(visible_height);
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
                if app.chat_focus == ChatFocus::Input {
                    app.auto_scroll = true;
                }
            }
        }

        let window_start = app.scroll_offset;
        let window_end = window_start.saturating_add(visible_height);
        let mut changed_height = false;
        for idx in 0..app.items.len() {
            if app.transcript_cache.tool_group_slot(collapse_tools, idx) != ToolGroupSlot::Normal {
                continue;
            }
            let Some(&offset) = item_offsets.get(idx) else {
                continue;
            };
            let est_h = item_heights.get(idx).copied().unwrap_or(0);
            if offset > window_end || offset.saturating_add(est_h) < window_start {
                continue;
            }
            if app.transcript_cache.count(idx).is_none()
                && let Some(item) = app.items.get(idx)
            {
                let block = render_item_block(item, &block_opts);
                let exact_h = block.lines.len();
                app.transcript_cache.store(idx, block);
                if exact_h != est_h
                    && let Some(slot) = item_heights.get_mut(idx)
                {
                    *slot = exact_h;
                    changed_height = true;
                }
            }
        }
        iter += 1;
        if !changed_height || iter >= 3 {
            break;
        }
    }

    // Pass B: clone only the visible window of lines into a buffer. Blocks are
    // separated by one blank spacer line each, so blocks advance by `n + 1`
    // in absolute coordinates while the last unfolded block has no trailing
    // spacer.
    let mut visible: Vec<Line<'static>> = Vec::new();
    let mut line_cursor = 0usize;
    let window_end = app.scroll_offset + visible_height;
    let active_spinner = app.is_generating.then(|| spinner_frame(app.tick));
    for idx in 0..app.items.len() {
        if line_cursor >= window_end {
            break;
        }
        let h = item_heights.get(idx).copied().unwrap_or(0);
        if h == 0 {
            continue;
        }
        match app.transcript_cache.tool_group_slot(collapse_tools, idx) {
            ToolGroupSlot::FoldedMember => continue,
            ToolGroupSlot::GroupHeader {
                count,
                reads,
                searches,
                other,
            } => {
                if line_cursor + 1 > app.scroll_offset {
                    let row_y = area.y.saturating_add(visible.len() as u16);
                    app.mouse_layout.transcript_row_items.push((row_y, idx));
                    visible.push(render_collapsed_tool_group_line(
                        count, reads, searches, other, theme,
                    ));
                }
                line_cursor += 1;
            }
            ToolGroupSlot::Normal => {
                if line_cursor + h > app.scroll_offset
                    && let Some(block) =
                        get_or_render_block(&mut app.transcript_cache, &app.items, idx, &block_opts)
                {
                    let start = app.scroll_offset.saturating_sub(line_cursor);
                    // The window ends at `window_end` in absolute coordinates;
                    // clamp to the block's own length. Using `n - start` here
                    // would invert the range whenever the viewport cuts into
                    // the middle of a block.
                    let end = block
                        .lines
                        .len()
                        .min(window_end.saturating_sub(line_cursor));
                    let spinner_status = (start == 0 && active_spinner.is_some())
                        .then_some(app.items.get(idx))
                        .flatten()
                        .and_then(|item| match item {
                            ChatItem::ToolCallBlock { status, .. }
                                if matches!(status.as_str(), "in_progress" | "pending") =>
                            {
                                Some(status.as_str())
                            }
                            _ => None,
                        });
                    let mut sliced: Vec<Line<'static>> =
                        block.lines.get(start..end).unwrap_or_default().to_vec();
                    if let Some(status) = spinner_status
                        && let Some(spin) = active_spinner
                        && let Some(first_line) = sliced.first_mut()
                        && first_line.spans.len() >= 2
                    {
                        let spin_text = format!("{spin} ");
                        let spin_w = display_width(&spin_text);
                        if let Some(gap_idx) =
                            first_line.spans.len().checked_sub(2).filter(|&i| i >= 2)
                            && let Some(gap_span) = first_line.spans.get_mut(gap_idx)
                            && gap_span.style == Style::default()
                            && !gap_span.content.is_empty()
                            && gap_span.content.bytes().all(|b| b == b' ')
                            && gap_span.content.len() > spin_w
                        {
                            gap_span.content = " ".repeat(gap_span.content.len() - spin_w).into();
                        }
                        first_line.spans.insert(
                            2,
                            Span::styled(spin_text, fg_style(tool_status_color(status, theme))),
                        );
                    }
                    let base_row = visible.len();
                    for rel in 0..sliced.len() {
                        app.mouse_layout
                            .transcript_row_items
                            .push((area.y.saturating_add((base_row + rel) as u16), idx));
                    }
                    visible.extend(sliced);
                }
                line_cursor += h;
            }
        }
        if last_visible_idx.is_some_and(|last| idx < last) {
            if line_cursor >= app.scroll_offset && line_cursor < window_end {
                visible.push(Line::from(""));
            }
            line_cursor += 1;
        }
    }

    // Apply selection highlight to the cloned visible slice (cache stays clean).
    if app.chat_focus == ChatFocus::Transcript
        && let Some((abs_msg_start, abs_msg_end)) = selected_line_range
    {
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

    let search_needle = app.transcript_search_query.trim();
    if !search_needle.is_empty()
        && (app.chat_focus == ChatFocus::Transcript
            || app
                .minibuffer
                .as_ref()
                .is_some_and(|m| m.kind == MinibufferKind::TranscriptSearch))
    {
        highlight_search_matches_in_lines(&mut visible, search_needle, theme);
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
    display: Option<&'a ToolDisplay>,
    location: Option<&'a str>,
    mime_type: Option<&'a str>,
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
    let msg_start = lines.len();

    match item {
        ChatItem::UserMessage {
            excluded, ts, text, ..
        } => {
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
        }
        ChatItem::ToolCallBlock {
            title,
            kind,
            status,
            input_preview,
            output_preview,
            display,
            location,
            mime_type,
            ..
        } => {
            render_tool_call_block(
                &mut lines,
                ToolCallRenderArgs {
                    title,
                    kind: kind.as_deref(),
                    status,
                    input_preview: input_preview.as_deref(),
                    output_preview: output_preview.as_deref(),
                    display: display.as_deref(),
                    location: location.as_deref(),
                    mime_type: mime_type.as_deref(),
                },
                opts,
            );
        }
        ChatItem::AssistantMessage { excluded, text, .. } => {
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
                lines.push(gutter_line(
                    Some(theme.chat_agent_gutter.color()),
                    Vec::new(),
                ));
            }
        }
        ChatItem::SystemNotice(text) => {
            for l in wrap_plain_lines(text, width) {
                lines.push(gutter_line(
                    Some(theme.chat_system_gutter.color()),
                    vec![Span::styled(l, fg_style(theme.chat_system_text.color()))],
                ));
            }
            if lines.len() == msg_start {
                lines.push(gutter_line(
                    Some(theme.chat_system_gutter.color()),
                    Vec::new(),
                ));
            }
        }
    }

    let msg_end = lines.len();
    CachedBlock {
        lines,
        msg_start,
        msg_end,
    }
}

const MAX_SANDBOX_PREVIEW_LINES: usize = 6;
const MAX_GENERIC_OUTPUT_LINES: usize = 4;
const MAX_DISPLAY_PREVIEW_LINES: usize = 6;

fn tone_color(tone: DisplayTone, theme: &Theme) -> Color {
    match tone {
        DisplayTone::Muted => theme.ui_muted.color(),
        DisplayTone::Accent => theme.tool_input.color(),
        DisplayTone::Text => theme.tool_output.color(),
        DisplayTone::Ok => theme.status_ok.color(),
        DisplayTone::Warning => theme.status_warning.color(),
        DisplayTone::Error => theme.status_error.color(),
        DisplayTone::Added => theme.diff_added.color(),
        DisplayTone::Removed => theme.diff_removed.color(),
    }
}

fn tool_status_color(status: &str, theme: &Theme) -> Color {
    match status {
        "completed" => theme.status_ok.color(),
        "failed" | "error" => theme.status_error.color(),
        "in_progress" => theme.status_running.color(),
        _ => theme.status_pending.color(),
    }
}

fn tool_status_prefix(status: &str, theme: &Theme) -> Option<(&'static str, Color)> {
    matches!(status, "failed" | "error").then(|| ("✗ ", theme.status_error.color()))
}

fn tool_status_suffix(status: &str) -> Option<String> {
    match status {
        "" | "completed" | "in_progress" | "pending" | "failed" | "error" => None,
        other => Some(format!(" ({other})")),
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
        let (counts, rest) = inner
            .split_once(", ")
            .map_or((inner, None), |(c, r)| (c, Some(r)));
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
        stream_lines
            .get(stream_lines.len() - keep..)
            .unwrap_or_default()
    } else {
        stream_lines
    };
    for line in slice {
        push_wrapped_prefixed(lines, gutter, "    ", "    ", line, text_style, wrap_w);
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
    let mut header_spans = Vec::new();
    let mut left_width = 0usize;
    if let Some((pfx, pfx_color)) = tool_status_prefix(tool.status, theme) {
        left_width += display_width(pfx);
        header_spans.push(Span::styled(pfx.to_string(), fg_style(pfx_color)));
    }
    if let Some(base) = short_title.strip_suffix("[root]") {
        header_spans.push(Span::styled(
            base.to_string(),
            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            "[root]".to_string(),
            fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
        ));
    } else if let Some(base) = short_title.strip_suffix("[user]") {
        header_spans.push(Span::styled(
            base.to_string(),
            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            "[user]".to_string(),
            fg_style(theme.ui_muted.color()),
        ));
    } else {
        header_spans.push(Span::styled(
            short_title.to_string(),
            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
        ));
    }
    left_width += display_width(short_title);

    let stats_w = header.stats.map_or(0, |s| 1 + display_width(s));
    let status_suffix = tool_status_suffix(tool.status);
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
        append_right_aligned_span(
            &mut header_spans,
            left_width,
            opts.width,
            badge,
            badge_color,
        );
    }
    lines.push(gutter_line(Some(color), header_spans));
}

fn render_display_span_row(
    lines: &mut Vec<Line<'static>>,
    color: Color,
    row: &[ToolDisplaySpan],
    opts: &BlockRenderOpts<'_>,
) {
    if row.is_empty() {
        return;
    }
    let theme = opts.theme;
    let mut spans = vec![Span::raw("  ".to_string())];
    let mut used = 2usize;
    for sp in row {
        let avail = opts.width.saturating_sub(used);
        if avail == 0 {
            break;
        }
        let text = truncate_chars(&sp.text, avail);
        if text.is_empty() {
            continue;
        }
        used += display_width(&text);
        spans.push(Span::styled(text, fg_style(tone_color(sp.tone, theme))));
    }
    lines.push(gutter_line(Some(color), spans));
}

fn render_tool_display(
    lines: &mut Vec<Line<'static>>,
    tool: &ToolCallRenderArgs<'_>,
    display: &ToolDisplay,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let right_badge = match &display.body {
        ToolDisplayBody::Command {
            elapsed: Some(el), ..
        } => Some((el.clone(), color)),
        _ => display
            .badge
            .as_ref()
            .map(|b| (b.text.clone(), tone_color(b.tone, theme))),
    };

    push_compact_tool_header(
        lines,
        tool,
        CompactToolHeader {
            title_override: Some(&display.tool),
            summary: display.summary.as_deref(),
            stats: display.stats.as_deref(),
            right_badge,
        },
        opts,
    );

    let failed = matches!(tool.status, "failed" | "error");
    match &display.body {
        ToolDisplayBody::None => {
            if failed && let Some(out) = tool.output_preview {
                render_tool_error_output(lines, color, out, opts);
            }
        }
        ToolDisplayBody::Lines {
            rows,
            total,
            unit,
            use_search_cap,
        } => {
            if failed {
                if let Some(out) = tool.output_preview {
                    render_tool_error_output(lines, color, out, opts);
                }
                return;
            }
            if rows.is_empty() {
                return;
            }
            let limit = if *use_search_cap {
                if opts.search_preview_lines == 0 {
                    usize::MAX
                } else {
                    opts.search_preview_lines
                }
            } else {
                MAX_DISPLAY_PREVIEW_LINES
            };
            let shown = rows.len().min(limit);
            for row in rows.iter().take(shown) {
                render_display_span_row(lines, color, row, opts);
            }
            let effective_total = (*total).max(rows.len());
            if effective_total > shown {
                let hidden = effective_total - shown;
                lines.push(gutter_line(
                    Some(color),
                    vec![Span::styled(
                        format!("  … (+{hidden} more {unit})"),
                        fg_style(theme.ui_muted.color()),
                    )],
                ));
            }
        }
        ToolDisplayBody::Diff {
            header_row,
            lines: diff_lines,
            footer,
        } => {
            if failed {
                if let Some(out) = tool.output_preview {
                    render_tool_error_output(lines, color, out, opts);
                }
                return;
            }
            if let Some(row) = header_row {
                render_display_span_row(lines, color, row, opts);
            }
            if !diff_lines.is_empty() {
                render_diff_preview_lines(lines, color, diff_lines, opts);
            }
            if let Some(foot) = footer.as_deref() {
                push_wrapped_prefixed(
                    lines,
                    color,
                    "  ",
                    "  ",
                    foot,
                    fg_style(theme.ui_muted.color()),
                    opts.width.saturating_sub(2),
                );
            }
        }
        ToolDisplayBody::Command {
            command,
            elapsed: _,
            stdout_lines,
            stderr_lines,
            footer,
            error,
        } => {
            if !command.is_empty() {
                let single = sanitize_single_line(command);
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
            if let Some(err) = error.as_deref() {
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
                if failed || error.is_some() || footer.iter().any(|s| s.tone == DisplayTone::Error)
                {
                    theme.status_error.color()
                } else {
                    theme.status_warning.color()
                };
            match (!stdout_lines.is_empty(), !stderr_lines.is_empty()) {
                (true, false) => push_sandbox_stream_tail(
                    lines,
                    color,
                    stdout_lines,
                    MAX_SANDBOX_PREVIEW_LINES,
                    fg_style(theme.tool_output.color()),
                    opts,
                ),
                (false, true) => push_sandbox_stream_tail(
                    lines,
                    color,
                    stderr_lines,
                    MAX_SANDBOX_PREVIEW_LINES,
                    fg_style(stderr_color),
                    opts,
                ),
                (true, true) => {
                    push_sandbox_stream_tail(
                        lines,
                        color,
                        stdout_lines,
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
                        stderr_lines,
                        MAX_SANDBOX_PREVIEW_LINES / 2,
                        fg_style(stderr_color),
                        opts,
                    );
                }
                (false, false) => {}
            }

            if !footer.is_empty() {
                let muted = fg_style(theme.ui_muted.color());
                let mut footer_spans = vec![Span::styled("  ".to_string(), muted)];
                for (i, sp) in footer.iter().enumerate() {
                    if i > 0 {
                        footer_spans.push(Span::styled(" · ".to_string(), muted));
                    }
                    footer_spans.push(Span::styled(
                        sp.text.clone(),
                        fg_style(tone_color(sp.tone, theme)),
                    ));
                }
                lines.push(gutter_line(Some(color), footer_spans));
            }
        }
    }
}

fn render_tool_call_block(
    lines: &mut Vec<Line<'static>>,
    tool: ToolCallRenderArgs<'_>,
    opts: &BlockRenderOpts<'_>,
) {
    if let Some(display) = tool.display {
        render_tool_display(lines, &tool, display, opts);
        return;
    }

    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let short_title = display_tool_title(tool.title);
    let kind_badge = tool
        .kind
        .filter(|k| *k != "other")
        .map(|k| format!(" [{k}]"))
        .unwrap_or_default();

    let parsed_input = tool
        .input_preview
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let input_obj = parsed_input.as_ref().and_then(|v| v.as_object());
    let arg_summary = input_obj.and_then(format_generic_json_summary);
    let is_empty_json_obj = input_obj.is_some_and(|m| m.is_empty());

    // Standard ACP `kind: "search"` tool calls carrying a JSON `query` (and
    // optional `domain` / `site`) get a synthesized subject and labeled body
    // lines without the redundant `[search]` badge or raw JSON preview.
    if let Some(search) = parse_search_call_display_from_obj(tool.kind, input_obj) {
        render_search_call(lines, tool, &search, opts);
        return;
    }

    // Universal compact ACP rendering for standard `read` tools: keep to 1 line
    // (avoid dumping raw file contents or JSON tool schemas) and avoid duplicating
    // a path/location that already appears inside `title`.
    if tool.kind == Some("read") {
        let candidate = tool.location.or(arg_summary.as_deref());
        let summary = candidate.filter(|s| !s.is_empty() && !short_title.contains(*s));
        let right_badge = tool
            .mime_type
            .map(|m| (m.to_string(), theme.ui_muted.color()));
        push_compact_tool_header(
            lines,
            &tool,
            CompactToolHeader {
                title_override: None,
                summary,
                stats: None,
                right_badge,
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

    let mut header_spans = Vec::new();
    let mut left_width = 0usize;
    if let Some((pfx, pfx_color)) = tool_status_prefix(tool.status, theme) {
        left_width += display_width(pfx);
        header_spans.push(Span::styled(pfx.to_string(), fg_style(pfx_color)));
    }
    left_width += display_width(short_title);
    header_spans.push(Span::styled(
        short_title.to_string(),
        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
    ));
    if !kind_badge.is_empty() {
        left_width += display_width(&kind_badge);
        header_spans.push(Span::styled(kind_badge, fg_style(theme.tool_input.color())));
    }
    if let Some(st) = tool_status_suffix(tool.status) {
        left_width += display_width(&st);
        header_spans.push(Span::styled(st, fg_style(color)));
    }
    if let Some(mime) = tool.mime_type
        && left_width + 1 + display_width(mime) <= opts.width
    {
        append_right_aligned_span(
            &mut header_spans,
            left_width,
            opts.width,
            mime.to_string(),
            theme.ui_muted.color(),
        );
    }
    lines.push(gutter_line(Some(color), header_spans));

    let in_line = arg_summary.as_deref().or(tool.location).or_else(|| {
        tool.input_preview
            .filter(|raw| !is_empty_json_obj && !raw.trim().is_empty())
    });
    if let Some(inp_line) = in_line {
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
        let out_color = if matches!(tool.status, "failed" | "error") {
            theme.status_error.color()
        } else {
            theme.tool_output.color()
        };
        render_bounded_multiline_output(
            lines,
            out,
            MultilineOutputOpts {
                gutter: color,
                first_prefix: " out: ",
                max_lines: MAX_GENERIC_OUTPUT_LINES,
                text_style: fg_style(out_color),
                muted_color: theme.ui_muted.color(),
                wrap_w: opts.width.saturating_sub(6),
            },
        );
    }
}

const MAX_SEARCH_FIELD_CHARS: usize = 512;

fn push_wrapped_labeled_field(
    lines: &mut Vec<Line<'static>>,
    gutter: Color,
    label: &str,
    value: &str,
    opts: &BlockRenderOpts<'_>,
) {
    let first_prefix = format!("  {label}: ");
    let prefix_w = display_width(&first_prefix);
    let cont_prefix = " ".repeat(prefix_w);
    let wrap_w = opts.width.saturating_sub(prefix_w).max(1);
    let label_style = fg_style(opts.theme.ui_muted.color());
    let value_style = fg_style(opts.theme.tool_input.color());
    let wrapped = wrap_plain_lines(value, wrap_w);
    if wrapped.is_empty() {
        lines.push(gutter_line(
            Some(gutter),
            vec![Span::styled(first_prefix, label_style)],
        ));
        return;
    }
    for (idx, chunk) in wrapped.into_iter().enumerate() {
        let spans = if idx == 0 {
            vec![
                Span::styled(first_prefix.clone(), label_style),
                Span::styled(chunk, value_style),
            ]
        } else {
            vec![Span::styled(format!("{cont_prefix}{chunk}"), value_style)]
        };
        lines.push(gutter_line(Some(gutter), spans));
    }
}

/// Render a parsed ACP `kind: "search"` tool call as a synthesized subject
/// (without the redundant `[search]` badge) plus labeled body lines instead of
/// escaped titles or raw JSON previews.
fn render_search_call(
    lines: &mut Vec<Line<'static>>,
    tool: ToolCallRenderArgs<'_>,
    search: &SearchCallDisplay,
    opts: &BlockRenderOpts<'_>,
) {
    let theme = opts.theme;
    let color = tool_status_color(tool.status, theme);
    let subject = &search.subject;
    let mut header_spans = Vec::new();
    let mut left_width = 0usize;
    if let Some((pfx, pfx_color)) = tool_status_prefix(tool.status, theme) {
        left_width += display_width(pfx);
        header_spans.push(Span::styled(pfx.to_string(), fg_style(pfx_color)));
    }
    left_width += display_width(subject);
    header_spans.push(Span::styled(
        subject.clone(),
        fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
    ));
    if let Some(st) = tool_status_suffix(tool.status) {
        left_width += display_width(&st);
        header_spans.push(Span::styled(st, fg_style(color)));
    }
    if let Some(mime) = tool.mime_type
        && left_width + 1 + display_width(mime) <= opts.width
    {
        append_right_aligned_span(
            &mut header_spans,
            left_width,
            opts.width,
            mime.to_string(),
            theme.ui_muted.color(),
        );
    }
    lines.push(gutter_line(Some(color), header_spans));

    for (label, value) in &search.fields {
        let truncated = truncate_chars(value, MAX_SEARCH_FIELD_CHARS);
        push_wrapped_labeled_field(lines, color, label, &truncated, opts);
    }

    if let Some(out) = tool.output_preview {
        let out_color = if matches!(tool.status, "failed" | "error") {
            theme.status_error.color()
        } else {
            theme.tool_output.color()
        };
        render_bounded_multiline_output(
            lines,
            out,
            MultilineOutputOpts {
                gutter: color,
                first_prefix: " out: ",
                max_lines: MAX_GENERIC_OUTPUT_LINES,
                text_style: fg_style(out_color),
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
    // Paint the selected message band with `chat_selected_bg`, but keep the first
    // (gutter) cell in its own per-message color so the type indicator stays
    // visible. Cells are painted left-to-right, so appending a filler span
    // alone would not cover cells already owned by gutter/text spans: patch
    // every span's background and append a full-width filler for the empty
    // tail (Paragraph clips it at the render area width).
    let bg = theme.chat_selected_bg.color();
    for line in lines.get_mut(msg_start..msg_end).unwrap_or_default() {
        let mut first_cell_kept = false;
        for span in &mut line.spans {
            if !first_cell_kept && unicode_width::UnicodeWidthStr::width(span.content.as_ref()) > 0
            {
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

pub(crate) fn highlight_search_matches_in_lines(
    lines: &mut [Line<'static>],
    needle: &str,
    theme: &Theme,
) {
    let needle_folded = fold_search_needle(needle);
    if needle_folded.is_empty() {
        return;
    }
    let match_style = Style::default()
        .fg(theme.ui_search_match_fg.color())
        .bg(theme.ui_search_match.color())
        .add_modifier(Modifier::BOLD);

    for line in lines {
        let mut first_cell_kept = false;
        let old_spans = std::mem::take(&mut line.spans);
        let mut new_spans: Vec<Span<'static>> = Vec::with_capacity(old_spans.len());
        let mut body_spans: Vec<Span<'static>> = Vec::new();
        let mut body_ranges: Vec<(usize, usize, Style)> = Vec::new();
        let mut line_chars: Vec<char> = Vec::new();

        for span in old_spans {
            if !first_cell_kept && unicode_width::UnicodeWidthStr::width(span.content.as_ref()) > 0
            {
                // Keep the gutter cell's own color untouched.
                first_cell_kept = true;
                new_spans.push(span);
                continue;
            }
            let start = line_chars.len();
            line_chars.extend(span.content.as_ref().chars());
            let end = line_chars.len();
            body_ranges.push((start, end, span.style));
            body_spans.push(span);
        }

        let ranges = find_case_insensitive_matches(&line_chars, &needle_folded);
        if ranges.is_empty() {
            new_spans.extend(body_spans);
        } else {
            for (start, end, style) in body_ranges {
                append_highlighted_char_slice(
                    &mut new_spans,
                    &line_chars,
                    start..end,
                    &ranges,
                    style,
                    match_style,
                );
            }
        }
        line.spans = new_spans;
    }
}

fn render_input(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    layout: &InputBoxLayout,
) -> Option<(u16, u16)> {
    let status_hint;
    let placeholder = if app.input.is_empty() && app.read_only {
        Some((
            "(read-only archive: repository directory missing on disk)",
            app.theme.ui_muted.color(),
        ))
    } else if app.input.is_empty() && app.session_id.is_empty() {
        status_hint = format!("(agent: {})", app.agent_status);
        Some((status_hint.as_str(), app.theme.ui_muted.color()))
    } else {
        None
    };
    let spec = InputBoxSpec {
        text: &app.input,
        cursor_chars: app.cursor_chars,
        prefix: "",
        gutter_color: app.theme.chat_user_gutter.color(),
        prefix_color: app.theme.chat_user_gutter.color(),
        text_color: app.theme.ui_text.color(),
        placeholder,
        show_cursor: app.modal.is_none() && app.chat_focus == ChatFocus::Input,
    };
    render_input_box(
        frame,
        area,
        &app.theme,
        &spec,
        layout,
        &mut app.input_viewport,
    )
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let spinner = spinner_frame(app.tick);
    let cancel_label = app
        .keymap
        .primary_key_for(BindContext::Chat, CommandId::Cancel)
        .unwrap_or_else(|| "Esc".to_string());
    let help_label = app
        .keymap
        .primary_key_for(BindContext::Chat, CommandId::Help);
    let repo_name = sanitize_single_line(&app.repo.repo_name());
    let git_branch = app.repo.branch.as_deref().map(sanitize_single_line);
    let session_title = app.session_title.as_deref().map(sanitize_single_line);
    let usage_cost = app
        .usage_cost
        .as_ref()
        .map(crate::acp::types::UsageCost::format_compact);
    let plan_summary = app.status_bar_plan_summary();

    let sandbox_platform = app.current_sandbox_platform();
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
        sandbox_os: sandbox_platform.os.as_deref(),
        sandbox_arch: sandbox_platform.arch.as_deref(),
        refs_count: app.refs_count,
        mcp_mode: &app.mcp_mode,
        mcp_calls: app.mcp_calls(),
        mcp_access: app.mcp_access.as_short_str(),
        checkpoint_count: app.checkpoint_count,
        plan_summary: plan_summary.as_deref(),
        usage_used: app.usage_used,
        usage_size: app.usage_size,
        usage_cost: usage_cost.as_deref(),
        session_title: session_title.as_deref(),
        show_thoughts: app.show_thoughts,
    };

    let sections = app.status_bar.chat_format.render_sections(&ctx, &app.theme);
    render_status_sections(frame, area, &app.theme, sections);
}
