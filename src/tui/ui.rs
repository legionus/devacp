// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sanitize::sanitize_single_line;
use crate::status_bar::{StatusBarContext, fg_style};
#[cfg(test)]
pub use crate::status_bar::format_compact_tokens;
use crate::theme::Theme;
use crate::tui::app::{ActiveModal, AppState, ChatItem, compact_json_preview};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn render(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    let text_width = area.width.saturating_sub(2).max(1) as usize;
    let input_height = count_wrapped_lines(&app.input, text_width)
        .max(1)
        .clamp(1, 5) as u16;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    render_transcript(frame, chunks[0], app);
    render_divider(frame, chunks[1], &app.theme);
    render_input(frame, chunks[2], app);
    render_divider(frame, chunks[3], &app.theme);
    render_status_bar(frame, chunks[4], app);

    if let Some(modal) = &app.modal {
        render_modal(frame, area, app, modal);
    }
}

fn render_divider(frame: &mut Frame, area: Rect, theme: &Theme) {
    let line = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            line,
            fg_style(theme.divider.color()),
        ))),
        area,
    );
}

fn gutter_line(color: Option<Color>, mut rest: Vec<Span<'static>>) -> Line<'static> {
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
    let mut lines: Vec<Line<'static>> = Vec::new();

    for item in &app.items {
        match item {
            ChatItem::UserMessage(text) => {
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(theme.prompt_gutter.color()),
                        vec![Span::styled(l, fg_style(theme.user_text.color()))],
                    ));
                }
                lines.push(Line::default());
            }
            ChatItem::ThoughtBlock(text) => {
                if !app.show_thoughts {
                    continue;
                }
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(theme.thinking_gutter.color()),
                        vec![Span::styled(l, fg_style(theme.thinking_text.color()))],
                    ));
                }
                lines.push(Line::default());
            }
            ChatItem::ToolCallBlock {
                title,
                kind,
                status,
                input_preview,
                output_preview,
                ..
            } => {
                let (icon, color) = match status.as_str() {
                    "completed" => ("✓", theme.tool_completed.color()),
                    "failed" | "error" => ("✗", theme.tool_failed.color()),
                    "in_progress" => ("⚙", theme.tool_running.color()),
                    _ => ("⏳", theme.tool_running.color()),
                };
                let kind_badge = kind
                    .as_deref()
                    .map(|k| format!(" [{k}]"))
                    .unwrap_or_default();
                lines.push(gutter_line(
                    Some(color),
                    vec![
                        Span::styled(
                            format!("{icon} "),
                            fg_style(color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            title.clone(),
                            fg_style(theme.tool_title.color()).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(kind_badge, fg_style(theme.tool_input.color())),
                        Span::styled(format!(" ({status})"), fg_style(color)),
                    ],
                ));
                if let Some(inp) = input_preview {
                    for l in wrap_plain_lines(inp, width.saturating_sub(4)) {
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
                    for l in wrap_plain_lines(out, width.saturating_sub(4)) {
                        lines.push(gutter_line(
                            Some(color),
                            vec![Span::styled(
                                format!(" out: {l}"),
                                fg_style(theme.tool_output.color()),
                            )],
                        ));
                    }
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
                lines.push(Line::default());
            }
            ChatItem::AssistantMessage(text) => {
                render_markdown_lines(text, width, theme, &mut lines);
                lines.push(Line::default());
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
    }

    let total_lines = lines.len();
    let visible_height = area.height as usize;
    app.max_scroll = total_lines.saturating_sub(visible_height);
    if app.auto_scroll {
        app.scroll_offset = app.max_scroll;
    } else {
        app.scroll_offset = app.scroll_offset.min(app.max_scroll);
    }

    let para = Paragraph::new(lines).scroll((app.scroll_offset as u16, 0));
    frame.render_widget(para, area);

    if total_lines > visible_height {
        let mut sb_state = ScrollbarState::new(app.max_scroll).position(app.scroll_offset);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, area, &mut sb_state);
    }
}

fn render_input(frame: &mut Frame, area: Rect, app: &AppState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    let gutter_lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| {
            Line::from(Span::styled(
                " ",
                Style::default().bg(app.theme.prompt_gutter.color()),
            ))
        })
        .collect();
    frame.render_widget(Paragraph::new(gutter_lines), cols[0]);

    let text_area = cols[2];
    let text_width = text_area.width.max(1) as usize;
    let (cx, cy) = cursor_xy(&app.input, app.cursor_chars, text_width);
    let scroll_y = cy.saturating_sub(text_area.height.saturating_sub(1) as usize);

    let para = Paragraph::new(app.input.as_str())
        .wrap(Wrap { trim: false })
        .scroll((scroll_y as u16, 0));
    frame.render_widget(para, text_area);

    if app.modal.is_none() && text_area.width > 0 && text_area.height > 0 {
        let cursor_x = text_area.x + (cx as u16).min(text_area.width.saturating_sub(1));
        let cursor_y =
            text_area.y + (cy.saturating_sub(scroll_y) as u16).min(text_area.height.saturating_sub(1));
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

fn spans_width(spans: &[Span<'_>]) -> u16 {
    let total: usize = spans
        .iter()
        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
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
        mcp_mode: &app.mcp_mode,
        mcp_calls: app.mcp_calls(),
        usage_used: app.usage_used,
        usage_size: app.usage_size,
        session_title: session_title.as_deref(),
        show_thoughts: app.show_thoughts,
    };

    let mut sections = app.status_bar.format.render_sections(&ctx, &app.theme);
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

fn render_modal(frame: &mut Frame, area: Rect, app: &AppState, modal: &ActiveModal) {
    let theme = &app.theme;
    match modal {
        ActiveModal::Permission { req, selected, .. } => {
            let popup = centered_rect(72, 55, area);
            frame.render_widget(Clear, popup);
            let perm_color = theme.modal_permission.color();
            let block = Block::default()
                .title(" Permission Request ")
                .borders(Borders::ALL)
                .border_style(fg_style(perm_color));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(4), Constraint::Length(6)])
                .split(inner);

            let title = req
                .tool_call
                .title
                .as_deref()
                .unwrap_or("Tool execution");
            let kind = req.tool_call.kind.as_deref().unwrap_or("unknown");
            let input_str = req
                .tool_call
                .raw_input
                .as_ref()
                .map(compact_json_preview)
                .unwrap_or_else(|| "(no parameters)".to_string());

            let info = Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("Tool: {title} [{kind}]"),
                    fg_style(theme.user_text.color()).add_modifier(Modifier::BOLD),
                )),
                Line::default(),
                Line::from(Span::styled(
                    format!("Input: {input_str}"),
                    fg_style(theme.tool_output.color()),
                )),
                Line::default(),
                Line::from(Span::styled(
                    "Choose with Up/Down + Enter (or 1..9, Esc=cancel):",
                    fg_style(theme.system_text.color()),
                )),
            ])
            .wrap(Wrap { trim: false });
            frame.render_widget(info, chunks[0]);

            let list_items: Vec<ListItem> = req
                .options
                .iter()
                .enumerate()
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
        ActiveModal::Help => {
            let popup = centered_rect(76, 80, area);
            frame.render_widget(Clear, popup);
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
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(fg_style(help_color));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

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

            let mut help_lines = vec![
                Line::from(Span::styled(
                    "Keybindings:",
                    fg_style(help_color).add_modifier(Modifier::BOLD),
                )),
                Line::from(format!("  {:<24} {}", kb.help.display_joined(), "Toggle this help popup")),
                Line::from(format!("  {:<24} {}", kb.submit.display_joined(), "Send prompt")),
                Line::from(format!("  {:<24} {}", kb.newline.display_joined(), "Insert newline in prompt")),
                Line::from(format!("  {:<24} {}", kb.cancel.display_joined(), "Cancel active generation / close popup")),
                Line::from(format!("  {:<24} {}", kb.quit_or_cancel.display_joined(), "Cancel generation, or quit when idle")),
                Line::from(format!("  {:<24} {}", history_label, "Navigate prompt input history")),
                Line::from(format!("  {:<24} {}", scroll_label, "Scroll transcript")),
                Line::from(format!("  {:<24} {}", kb.mode_picker.display_joined(), "Open mode selector")),
                Line::from(format!("  {:<24} {}", kb.model_picker.display_joined(), "Open model selector")),
                Line::from(format!("  {:<24} {}", kb.toggle_thoughts.display_joined(), "Toggle thinking/reasoning blocks")),
                Line::from(format!("  {:<24} {}", "1..9 / Enter", "Choose option in permission prompt")),
                Line::default(),
                Line::from(Span::styled(
                    "Left Gutter Colors:",
                    fg_style(theme.tool_running.color()).add_modifier(Modifier::BOLD),
                )),
                gutter_line(
                    Some(theme.prompt_gutter.color()),
                    vec![Span::raw(format!(
                        "{} = Prompt & your messages",
                        theme.prompt_gutter
                    ))],
                ),
                gutter_line(
                    Some(theme.agent_gutter.color()),
                    vec![Span::raw(format!(
                        "{} = Agent response",
                        theme.agent_gutter
                    ))],
                ),
                gutter_line(
                    Some(theme.thinking_gutter.color()),
                    vec![Span::raw(format!(
                        "{} = Agent thinking / system notices",
                        theme.thinking_gutter
                    ))],
                ),
                gutter_line(
                    Some(theme.tool_running.color()),
                    vec![Span::raw(format!(
                        "{}/{}/{} = Tool call status",
                        theme.tool_running, theme.tool_completed, theme.tool_failed
                    ))],
                ),
                Line::default(),
                Line::from(Span::styled(
                    "Local Slash Commands:",
                    fg_style(help_color).add_modifier(Modifier::BOLD),
                )),
                Line::from("  /help              Show this help"),
                Line::from("  /mode [id]         Switch agent mode (or open picker)"),
                Line::from("  /model [id]        Switch model (or open picker)"),
                Line::from("  /thoughts          Toggle reasoning block visibility"),
                Line::from("  /repo              Show current git repo summary"),
                Line::from("  /sessions          List saved devacp sessions for this repo"),
                Line::from("  /clear             Clear chat transcript"),
                Line::from("  /quit | /exit      Exit devacp"),
                Line::default(),
                Line::from(Span::styled(
                    "Embedded devacp-repo MCP Tools (attached automatically):",
                    fg_style(theme.status_mcp.color()).add_modifier(Modifier::BOLD),
                )),
                Line::from("  repo_overview, repo_tree, repo_search, repo_symbols,"),
                Line::from("  repo_read_context, repo_git_status, repo_git_diff,"),
                Line::from("  repo_git_show, repo_git_log, repo_related_files"),
            ];
            if !app.available_commands.is_empty() {
                help_lines.push(Line::default());
                help_lines.push(Line::from(Span::styled(
                    "Agent Slash Commands (forwarded to ACP agent):",
                    fg_style(theme.status_mode.color()).add_modifier(Modifier::BOLD),
                )));
                for cmd in app.available_commands.iter().take(10) {
                    help_lines.push(Line::from(format!("  /{} — {}", cmd.name, cmd.description)));
                }
            }
            frame.render_widget(Paragraph::new(help_lines).wrap(Wrap { trim: false }), inner);
        }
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
    let popup = centered_rect(spec.size_pct.0, spec.size_pct.1, area);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(spec.title)
        .borders(Borders::ALL)
        .border_style(fg_style(spec.accent));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let list_items: Vec<ListItem> = rows
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let style = if i == spec.selected {
                fg_style(theme.modal_selected_fg.color())
                    .bg(spec.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.user_text.color())
            };
            ListItem::new(row).style(style)
        })
        .collect();
    frame.render_widget(List::new(list_items), inner);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}

fn count_wrapped_lines(text: &str, width: usize) -> usize {
    let w = width.max(1);
    let mut lines = 1usize;
    let mut x = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            lines += 1;
            x = 0;
            continue;
        }
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if x + cw > w {
            lines += 1;
            x = 0;
        }
        x += cw;
    }
    lines
}

fn cursor_xy(text: &str, cursor_chars: usize, width: usize) -> (usize, usize) {
    let w = width.max(1);
    let mut x = 0usize;
    let mut y = 0usize;
    for ch in text.chars().take(cursor_chars) {
        if ch == '\n' {
            x = 0;
            y += 1;
            continue;
        }
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if x + cw > w {
            x = 0;
            y += 1;
        }
        x += cw;
    }
    (x, y)
}

fn wrap_plain_lines(text: &str, width: usize) -> Vec<String> {
    let w = width.max(10);
    let mut result = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            result.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut cur_w = 0usize;
        for ch in raw_line.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
            if cur_w + cw > w && !current.is_empty() {
                result.push(std::mem::take(&mut current));
                cur_w = 0;
            }
            current.push(ch);
            cur_w += cw;
        }
        if !current.is_empty() {
            result.push(current);
        }
    }
    result
}

fn render_markdown_lines(text: &str, width: usize, theme: &Theme, out: &mut Vec<Line<'static>>) {
    let mut in_code_block = false;
    let agent_gutter = theme.agent_gutter.color();
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            out.push(gutter_line(
                Some(agent_gutter),
                vec![Span::styled(
                    raw_line.to_string(),
                    fg_style(theme.markdown_fence.color()),
                )],
            ));
            continue;
        }
        if in_code_block {
            for l in wrap_plain_lines(raw_line, width.saturating_sub(2)) {
                out.push(gutter_line(
                    Some(agent_gutter),
                    vec![Span::styled(
                        format!("│ {l}"),
                        fg_style(theme.markdown_code.color()),
                    )],
                ));
            }
            continue;
        }
        if trimmed.starts_with('#') {
            for l in wrap_plain_lines(raw_line, width) {
                out.push(gutter_line(
                    Some(agent_gutter),
                    vec![Span::styled(
                        l,
                        fg_style(theme.markdown_heading.color()).add_modifier(Modifier::BOLD),
                    )],
                ));
            }
            continue;
        }
        for l in wrap_plain_lines(raw_line, width) {
            out.push(render_inline_markdown_line(&l, theme));
        }
    }
}

fn render_inline_markdown_line(line: &str, theme: &Theme) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let mut in_code = false;
    let mut in_bold = false;

    while i < chars.len() {
        if chars[i] == '`' {
            if !buf.is_empty() {
                spans.push(styled_span(std::mem::take(&mut buf), in_code, in_bold, theme));
            }
            in_code = !in_code;
            i += 1;
            continue;
        }
        if !in_code && i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if !buf.is_empty() {
                spans.push(styled_span(std::mem::take(&mut buf), in_code, in_bold, theme));
            }
            in_bold = !in_bold;
            i += 2;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    if !buf.is_empty() {
        spans.push(styled_span(buf, in_code, in_bold, theme));
    }
    gutter_line(Some(theme.agent_gutter.color()), spans)
}

fn styled_span(text: String, in_code: bool, in_bold: bool, theme: &Theme) -> Span<'static> {
    let mut style = fg_style(theme.agent_text.color());
    if in_code {
        style = fg_style(theme.markdown_code.color());
    } else if in_bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    Span::styled(text, style)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_ui.rs"]
mod tests;
