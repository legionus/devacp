// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sanitize::sanitize_single_line;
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
    render_divider(frame, chunks[1]);
    render_input(frame, chunks[2], app);
    render_divider(frame, chunks[3]);
    render_status_bar(frame, chunks[4], app);

    if let Some(modal) = &app.modal {
        render_modal(frame, area, app, modal);
    }
}

fn render_divider(frame: &mut Frame, area: Rect) {
    let line = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            line,
            Style::default().fg(Color::DarkGray),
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
    let mut lines: Vec<Line<'static>> = Vec::new();

    for item in &app.items {
        match item {
            ChatItem::UserMessage(text) => {
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(Color::Green),
                        vec![Span::styled(l, Style::default().fg(Color::White))],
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
                        Some(Color::DarkGray),
                        vec![Span::styled(l, Style::default())],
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
                    "completed" => ("✓", Color::Green),
                    "failed" | "error" => ("✗", Color::Red),
                    "in_progress" => ("⚙", Color::Yellow),
                    _ => ("⏳", Color::Yellow),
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
                            Style::default().fg(color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            title.clone(),
                            Style::default()
                                .fg(Color::LightYellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(kind_badge, Style::default().fg(Color::DarkGray)),
                        Span::styled(format!(" ({status})"), Style::default().fg(color)),
                    ],
                ));
                if let Some(inp) = input_preview {
                    for l in wrap_plain_lines(inp, width.saturating_sub(4)) {
                        lines.push(gutter_line(
                            Some(color),
                            vec![Span::styled(
                                format!("  in: {l}"),
                                Style::default().fg(Color::DarkGray),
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
                                Style::default().fg(Color::Gray),
                            )],
                        ));
                    }
                }
            }
            ChatItem::PlanBlock(entries) => {
                lines.push(gutter_line(
                    Some(Color::Blue),
                    vec![Span::styled(
                        "Plan",
                        Style::default()
                            .fg(Color::Blue)
                            .add_modifier(Modifier::BOLD),
                    )],
                ));
                for entry in entries {
                    for l in wrap_plain_lines(entry, width) {
                        lines.push(gutter_line(
                            Some(Color::Blue),
                            vec![Span::styled(l, Style::default().fg(Color::LightBlue))],
                        ));
                    }
                }
                lines.push(Line::default());
            }
            ChatItem::AssistantMessage(text) => {
                render_markdown_lines(text, width, &mut lines);
                lines.push(Line::default());
            }
            ChatItem::SystemNotice(text) => {
                for l in wrap_plain_lines(text, width) {
                    lines.push(gutter_line(
                        Some(Color::DarkGray),
                        vec![Span::styled(l, Style::default().fg(Color::DarkGray))],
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
        .map(|_| Line::from(Span::styled(" ", Style::default().bg(Color::Green))))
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

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let help_hint = match app.keybindings.help.primary_label() {
        Some(key) => format!(" {key}:help"),
        None => " /help".to_string(),
    };
    let help_len = help_hint.chars().count() as u16;
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(1), Constraint::Length(help_len)])
        .split(area);

    let status_span = if app.is_generating {
        let spinner = SPINNER_FRAMES[app.tick % SPINNER_FRAMES.len()];
        let cancel_label = app
            .keybindings
            .cancel
            .primary_label()
            .unwrap_or_else(|| "Esc".to_string());
        Span::styled(
            format!(" {spinner} {cancel_label}:stop"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" ●", Style::default().fg(Color::Green))
    };

    let model_badge = if app.current_model.is_empty() {
        "default-model".to_string()
    } else {
        app.current_model.clone()
    };
    let branch_badge = if app.repo.is_git {
        format!(
            "git:{}",
            sanitize_single_line(app.repo.branch.as_deref().unwrap_or("HEAD"))
        )
    } else {
        "dir".to_string()
    };
    let repo_label = sanitize_single_line(&app.repo.repo_name());
    let mcp_calls = app.mcp_calls();
    let mcp_badge = if app.mcp_mode == "off" {
        "MCP:off".to_string()
    } else if let Some(calls) = mcp_calls {
        format!("MCP:devacp-repo({}:{calls})", app.mcp_mode)
    } else {
        format!("MCP:devacp-repo({})", app.mcp_mode)
    };
    let mcp_style = if mcp_calls.unwrap_or(0) > 0 {
        Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Magenta)
    };

    let mut spans = vec![
        status_span,
        Span::raw(" "),
        Span::styled(
            &app.agent_name,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" | ", Style::default().fg(Color::DarkGray)),
        Span::styled(model_badge, Style::default().fg(Color::Yellow)),
        Span::styled(" | ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("mode:{}", app.current_mode),
            Style::default().fg(Color::Green),
        ),
        Span::styled(" | ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{repo_label} ({branch_badge})"),
            Style::default().fg(Color::LightBlue),
        ),
        Span::styled(" | ", Style::default().fg(Color::DarkGray)),
        Span::styled(mcp_badge, mcp_style),
    ];

    if app.usage_size > 0 {
        let pct = (app.usage_used as f64 / app.usage_size as f64) * 100.0;
        let ctx_str = format!(
            "ctx:{}/{} ({:.1}%)",
            format_compact_tokens(app.usage_used),
            format_compact_tokens(app.usage_size),
            pct
        );
        spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(ctx_str, Style::default().fg(Color::Gray)));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), cols[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            help_hint,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))),
        cols[1],
    );
}

pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn render_modal(frame: &mut Frame, area: Rect, app: &AppState, modal: &ActiveModal) {
    match modal {
        ActiveModal::Permission { req, selected, .. } => {
            let popup = centered_rect(72, 55, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .title(" Permission Request ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow));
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
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::default(),
                Line::from(Span::styled(
                    format!("Input: {input_str}"),
                    Style::default().fg(Color::Gray),
                )),
                Line::default(),
                Line::from(Span::styled(
                    "Choose with Up/Down + Enter (or 1..9, Esc=cancel):",
                    Style::default().fg(Color::DarkGray),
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
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Yellow)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    };
                    ListItem::new(format!("{prefix}{}. {}", i + 1, opt.name)).style(style)
                })
                .collect();
            frame.render_widget(List::new(list_items), chunks[1]);
        }
        ActiveModal::ModePicker { selected } => {
            let popup = centered_rect(55, 45, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .title(" Select Mode (Enter=apply, Esc=close) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Green));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let list_items: Vec<ListItem> = app
                .available_modes
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let mark = if m.id == app.current_mode { "*" } else { " " };
                    let desc = m.description.as_deref().unwrap_or("");
                    let style = if i == *selected {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Green)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    };
                    ListItem::new(format!("{mark} {} — {}", m.name, desc)).style(style)
                })
                .collect();
            frame.render_widget(List::new(list_items), inner);
        }
        ActiveModal::ModelPicker { selected } => {
            let popup = centered_rect(60, 60, area);
            frame.render_widget(Clear, popup);
            let block = Block::default()
                .title(" Select Model (Enter=apply, Esc=close) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let list_items: Vec<ListItem> = app
                .available_models
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let mark = if m.model_id == app.current_model {
                        "*"
                    } else {
                        " "
                    };
                    let style = if i == *selected {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    };
                    ListItem::new(format!("{mark} {} ({})", m.name, m.model_id)).style(style)
                })
                .collect();
            frame.render_widget(List::new(list_items), inner);
        }
        ActiveModal::Help => {
            let popup = centered_rect(76, 80, area);
            frame.render_widget(Clear, popup);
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
                .border_style(Style::default().fg(Color::Cyan));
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
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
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
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )),
                gutter_line(
                    Some(Color::Green),
                    vec![Span::raw("Green  = Prompt & your messages")],
                ),
                gutter_line(
                    Some(Color::Cyan),
                    vec![Span::raw("Cyan   = Agent response")],
                ),
                gutter_line(
                    Some(Color::DarkGray),
                    vec![Span::raw("Gray   = Agent thinking / system notices")],
                ),
                gutter_line(
                    Some(Color::Yellow),
                    vec![Span::raw("Yellow/Green/Red = Tool call status")],
                ),
                Line::default(),
                Line::from(Span::styled(
                    "Local Slash Commands:",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("  /help              Show this help"),
                Line::from("  /mode [id]         Switch agent mode (or open picker)"),
                Line::from("  /model [id]        Switch model (or open picker)"),
                Line::from("  /thoughts          Toggle reasoning block visibility"),
                Line::from("  /repo              Show current git repo summary"),
                Line::from("  /clear             Clear chat transcript"),
                Line::from("  /quit | /exit      Exit devacp"),
                Line::default(),
                Line::from(Span::styled(
                    "Embedded devacp-repo MCP Tools (attached automatically):",
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from("  repo_overview, repo_tree, repo_search, repo_symbols,"),
                Line::from("  repo_read_context, repo_git_status, repo_git_diff,"),
                Line::from("  repo_git_show, repo_git_log, repo_related_files"),
            ];
            if !app.available_commands.is_empty() {
                help_lines.push(Line::default());
                help_lines.push(Line::from(Span::styled(
                    "Agent Slash Commands (forwarded to ACP agent):",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                )));
                for cmd in app.available_commands.iter().take(10) {
                    help_lines.push(Line::from(format!("  /{} — {}", cmd.name, cmd.description)));
                }
            }
            frame.render_widget(Paragraph::new(help_lines).wrap(Wrap { trim: false }), inner);
        }
    }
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

fn render_markdown_lines(text: &str, width: usize, out: &mut Vec<Line<'static>>) {
    let mut in_code_block = false;
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            out.push(gutter_line(
                Some(Color::Cyan),
                vec![Span::styled(
                    raw_line.to_string(),
                    Style::default().fg(Color::DarkGray),
                )],
            ));
            continue;
        }
        if in_code_block {
            for l in wrap_plain_lines(raw_line, width.saturating_sub(2)) {
                out.push(gutter_line(
                    Some(Color::Cyan),
                    vec![Span::styled(
                        format!("│ {l}"),
                        Style::default().fg(Color::Yellow),
                    )],
                ));
            }
            continue;
        }
        if trimmed.starts_with('#') {
            for l in wrap_plain_lines(raw_line, width) {
                out.push(gutter_line(
                    Some(Color::Cyan),
                    vec![Span::styled(
                        l,
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )],
                ));
            }
            continue;
        }
        for l in wrap_plain_lines(raw_line, width) {
            out.push(render_inline_markdown_line(&l));
        }
    }
}

fn render_inline_markdown_line(line: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let mut in_code = false;
    let mut in_bold = false;

    while i < chars.len() {
        if chars[i] == '`' {
            if !buf.is_empty() {
                spans.push(styled_span(std::mem::take(&mut buf), in_code, in_bold));
            }
            in_code = !in_code;
            i += 1;
            continue;
        }
        if !in_code && i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if !buf.is_empty() {
                spans.push(styled_span(std::mem::take(&mut buf), in_code, in_bold));
            }
            in_bold = !in_bold;
            i += 2;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    if !buf.is_empty() {
        spans.push(styled_span(buf, in_code, in_bold));
    }
    gutter_line(Some(Color::Cyan), spans)
}

fn styled_span(text: String, in_code: bool, in_bold: bool) -> Span<'static> {
    let mut style = Style::default();
    if in_code {
        style = style.fg(Color::Yellow);
    } else if in_bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    Span::styled(text, style)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_ui.rs"]
mod tests;
