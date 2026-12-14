// SPDX-License-Identifier: GPL-2.0-or-later

//! Mutt-style Sessions and Memories index screen rendering.

use super::*;

pub(super) fn render_index(frame: &mut Frame, area: Rect, app: &mut AppState) {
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
