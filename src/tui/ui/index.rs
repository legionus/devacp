// SPDX-License-Identifier: GPL-2.0-or-later

//! Mutt-style Sessions and Memories index screen rendering.

use super::*;

pub(super) fn render_index(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let mb_kind = app.minibuffer.as_ref().map(|m| m.kind);
    let active_layout = app.minibuffer.as_ref().map(|mb| {
        measure_input_box(
            area.width,
            area.height,
            &mb.buf.text,
            minibuffer_prefix(mb.kind),
        )
    });
    let input_height = active_layout.as_ref().map_or(1, |l| l.height);

    // Unified 4-band layout matching Chat: table, divider, echo/command
    // minibuffer, and permanent index status bar.
    let [table_area, divider_area, input_area, status_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .areas(area);

    app.mouse_layout = crate::tui::app::MouseLayoutCache::default();
    match app.index.mode {
        IndexMode::Sessions => {
            render_sessions_table(frame, table_area, app);
            app.mouse_layout.index_scroll_offset = app.index.scroll_offset;
        }
        IndexMode::Memories => {
            render_memories_table(frame, table_area, app);
            app.mouse_layout.index_scroll_offset = app.index.memory_scroll_offset;
        }
    }
    app.mouse_layout.index_table_area = Some(table_area);

    render_index_divider(frame, divider_area, app, mb_kind);

    if let Some(layout) = active_layout {
        if let Some(pos) = render_minibuffer_row(frame, input_area, app, &layout) {
            frame.set_cursor_position((pos.0, pos.1));
            app.cursor_pos = Some(pos);
        }
    } else {
        render_index_echo_bar(frame, input_area, app);
    }

    render_index_status_bar(frame, status_area, app);

    if mb_kind == Some(MinibufferKind::Command)
        && app.modal.is_none()
        && let Some(state) = &app.command_popup
    {
        render_command_popup(
            frame,
            area,
            divider_area.y,
            &app.theme,
            state,
            &app.command_matcher,
        );
    }
}

fn render_index_divider(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    mb_kind: Option<MinibufferKind>,
) {
    let width = area.width as usize;
    let label = match mb_kind {
        Some(MinibufferKind::Command) => {
            " Command (Tab:complete  Up/Down:history  Enter:run  Esc:cancel) "
        }
        Some(MinibufferKind::IndexLimit) => {
            " Limit (~a ~r ~m ~t ~k ~s ~b  Enter:apply  Esc:cancel) "
        }
        Some(MinibufferKind::IndexTag) => " Tags (comma-separated  Enter:save  Esc:cancel) ",
        _ => "",
    };
    let line = if label.is_empty() {
        Line::from(Span::raw(" ".repeat(width)))
    } else {
        Line::from(Span::styled(
            truncate_chars(label, width),
            fg_style(app.theme.ui_command_gutter.color()).add_modifier(Modifier::BOLD),
        ))
    };
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(app.theme.ui_divider.color())),
        area,
    );
}

fn is_error_flash(msg: &str) -> bool {
    [
        "Failed",
        "Unknown",
        "Command failed",
        "Invalid",
        "Filter failed",
        "Tag update failed",
        "Sort failed",
        "Expunge failed",
    ]
    .iter()
    .any(|prefix| msg.starts_with(prefix))
}

fn render_index_echo_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
    let flash_clean = app.index.status_flash.as_deref().map(sanitize_single_line);
    let placeholder_text = app
        .keymap
        .primary_key_for(
            crate::keybindings::BindContext::Global,
            crate::rc::commands::CommandId::CommandLine,
        )
        .map(|k| format!(": or {k} for commands"))
        .unwrap_or_else(|| ": for commands".to_string());
    let (prefix, prefix_color, text, text_color, placeholder) = if let Some(ref flash) = flash_clean
    {
        let color = if is_error_flash(flash) {
            theme.status_error.color()
        } else {
            theme.ui_accent.color()
        };
        ("", theme.ui_muted.color(), flash.as_str(), color, None)
    } else if !app.index.limit_query.is_empty() {
        (
            "Limit: ",
            theme.ui_muted.color(),
            app.index.limit_query.as_str(),
            theme.ui_text.color(),
            None,
        )
    } else {
        (
            "",
            theme.ui_muted.color(),
            "",
            theme.ui_text.color(),
            Some((placeholder_text.as_str(), theme.ui_muted.color())),
        )
    };
    let layout = measure_input_box(area.width, area.height, text, prefix);
    let spec = InputBoxSpec {
        text,
        cursor_chars: 0,
        prefix,
        gutter_color: theme.ui_muted.color(),
        prefix_color,
        text_color,
        placeholder,
        show_cursor: false,
    };
    let mut viewport = InputViewport::default();
    let _ = render_input_box(frame, area, theme, &spec, &layout, &mut viewport);
}

fn adjust_scroll_window(selected: usize, scroll_offset: &mut usize, visible_rows: usize) {
    if selected < *scroll_offset {
        *scroll_offset = selected;
    } else if selected >= *scroll_offset + visible_rows {
        *scroll_offset = selected + 1 - visible_rows;
    }
}

fn index_row_style(
    is_selected: bool,
    is_marked_del: bool,
    is_highlighted: bool,
    theme: &Theme,
) -> Style {
    if is_selected {
        fg_style(theme.ui_selected_fg.color())
            .bg(theme.ui_selected_bg.color())
            .add_modifier(Modifier::BOLD)
    } else if is_marked_del {
        fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD)
    } else if is_highlighted {
        fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.ui_text.color())
    }
}

fn render_sessions_table(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let theme = &app.theme;
    let narrow = (area.width as usize) < 92;
    let show_repo = app.index.active_repo_filter.is_none();
    let date_w = if narrow { 11 } else { 16 };
    let repo_w = if show_repo { 14 } else { 0 };
    let agent_w = if narrow { 12 } else { 18 };

    let mut widths: Vec<Constraint> = vec![
        Constraint::Length(3), // #
        Constraint::Length(2), // flags
        Constraint::Length(date_w as u16),
    ];
    if show_repo {
        widths.push(Constraint::Length(repo_w as u16));
    }
    widths.push(Constraint::Length(agent_w as u16));
    widths.push(Constraint::Length(4)); // Msgs
    widths.push(Constraint::Min(0)); // Subject

    let header_style = fg_style(theme.ui_text.color())
        .bg(theme.ui_panel_bg.color())
        .add_modifier(Modifier::BOLD);
    let mut header_cells: Vec<Cell> = vec![
        Cell::from(Line::from("#").alignment(Alignment::Right)),
        Cell::from("F"),
        Cell::from("Date"),
    ];
    if show_repo {
        header_cells.push(Cell::from("Repo"));
    }
    header_cells.push(Cell::from("Agent"));
    header_cells.push(Cell::from(Line::from("Msgs").alignment(Alignment::Right)));
    header_cells.push(Cell::from("Subject"));
    let header = Row::new(header_cells).style(header_style);

    // Window the rows so only the visible slice (plus the header row) is built.
    let visible_rows = area.height.saturating_sub(1) as usize;
    let mut rows: Vec<Row> = Vec::with_capacity(visible_rows.min(app.index.rows.len()));
    if visible_rows > 0 && !app.index.rows.is_empty() {
        adjust_scroll_window(
            app.index.selected_row,
            &mut app.index.scroll_offset,
            visible_rows,
        );
        for (row_idx, row) in app
            .index
            .rows
            .iter()
            .enumerate()
            .skip(app.index.scroll_offset)
            .take(visible_rows)
        {
            let s = &row.summary;
            let is_selected = row_idx == app.index.selected_row;
            let is_marked_del = app.index.marked_delete.contains(&s.id);
            let is_current = app.devacp_session_id.as_deref() == Some(s.id.as_str());
            let repo_missing = app.index.missing_repos.contains(&s.repo_root);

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
            let dt_str = if narrow {
                dt_full
                    .get(5..16)
                    .map_or_else(|| dt_full.clone(), str::to_string)
            } else {
                dt_full
            };

            let agent_model = if s.model.is_empty() {
                s.agent.clone()
            } else {
                format!("{}/{}", s.agent, s.model)
            };

            let tag_badge = if s.tags.is_empty() {
                String::new()
            } else {
                format!("[{}] ", s.tags.join(","))
            };
            let subject_full = format!("{}{}{}", row.tree_prefix, tag_badge, s.display_subject());

            let style = index_row_style(is_selected, is_marked_del, is_current, theme);
            let mut cells: Vec<Cell> = vec![
                Cell::from(Line::from(format!("{}", row_idx + 1)).alignment(Alignment::Right)),
                Cell::from(flags),
                Cell::from(dt_str),
            ];
            if show_repo {
                cells.push(Cell::from(s.repo_name.clone()));
            }
            cells.push(Cell::from(agent_model));
            cells.push(Cell::from(
                Line::from(format!("{}", s.message_count)).alignment(Alignment::Right),
            ));
            cells.push(Cell::from(subject_full));
            rows.push(Row::new(cells).style(style));
        }
    }

    let table = Table::new(rows, widths).column_spacing(1).header(header);
    frame.render_widget(table, area);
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
    // Window the rows so only the visible slice (plus the header row) is built.
    let visible_rows = area.height.saturating_sub(1) as usize;
    if visible_rows > 0 && !app.index.memory_rows.is_empty() {
        adjust_scroll_window(
            app.index.selected_memory_row,
            &mut app.index.memory_scroll_offset,
            visible_rows,
        );
    }

    // Size the Key and Tags columns to the widest visible row content so
    // they never reserve width they do not use; the Tags column is hidden
    // entirely when no visible row carries tags. Freed width goes to Title.
    let mut key_w = 0usize;
    let mut tags_w = 0usize;
    for m in app
        .index
        .memory_rows
        .iter()
        .skip(app.index.memory_scroll_offset)
        .take(visible_rows)
    {
        key_w = key_w.max(m.key.chars().count());
        tags_w = tags_w.max(
            m.tags
                .iter()
                .map(|t| t.chars().count() + 1)
                .sum::<usize>()
                .saturating_sub(1),
        );
    }
    let key_w = key_w.clamp(1, 24);
    let tags_w = tags_w.min(16);

    let mut widths: Vec<Constraint> = vec![
        Constraint::Length(3), // #
        Constraint::Length(2), // flags
        Constraint::Length(date_w as u16),
    ];
    if show_repo {
        widths.push(Constraint::Length(repo_w as u16));
    }
    widths.push(Constraint::Length(key_w as u16));
    if tags_w > 0 {
        widths.push(Constraint::Length(tags_w as u16));
    }
    widths.push(Constraint::Min(0)); // Title

    let header_style = fg_style(theme.ui_text.color())
        .bg(theme.ui_panel_bg.color())
        .add_modifier(Modifier::BOLD);
    let mut header_cells: Vec<Cell> = vec![
        Cell::from(Line::from("#").alignment(Alignment::Right)),
        Cell::from("F"),
        Cell::from("Date"),
    ];
    if show_repo {
        header_cells.push(Cell::from("Repo"));
    }
    header_cells.push(Cell::from("Key"));
    if tags_w > 0 {
        header_cells.push(Cell::from("Tags"));
    }
    header_cells.push(Cell::from("Title"));
    let header = Row::new(header_cells).style(header_style);

    let mut rows: Vec<Row> = Vec::with_capacity(visible_rows.min(app.index.memory_rows.len()));
    for (row_idx, m) in app
        .index
        .memory_rows
        .iter()
        .enumerate()
        .skip(app.index.memory_scroll_offset)
        .take(visible_rows)
    {
        let is_selected = row_idx == app.index.selected_memory_row;
        let is_marked_del = app.index.marked_delete_memories.contains(&m.id);
        let repo_missing = app.index.missing_repos.contains(&m.repo_root);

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
        let dt_str = if narrow {
            dt_full
                .get(5..16)
                .map_or_else(|| dt_full.clone(), str::to_string)
        } else {
            dt_full
        };

        let tags_joined = m.tags.join(",");

        let style = index_row_style(is_selected, is_marked_del, false, theme);
        let mut cells: Vec<Cell> = vec![
            Cell::from(Line::from(format!("{}", row_idx + 1)).alignment(Alignment::Right)),
            Cell::from(flags),
            Cell::from(dt_str),
        ];
        if show_repo {
            cells.push(Cell::from(m.repo_name.clone()));
        }
        cells.push(Cell::from(m.key.clone()));
        if tags_w > 0 {
            cells.push(Cell::from(tags_joined));
        }
        cells.push(Cell::from(m.display_title()));
        rows.push(Row::new(cells).style(style));
    }

    let table = Table::new(rows, widths).column_spacing(1).header(header);
    frame.render_widget(table, area);
}

fn render_index_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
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
    let help_label = app.keymap.primary_key_for(
        crate::keybindings::BindContext::Index,
        crate::rc::commands::CommandId::Help,
    );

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
