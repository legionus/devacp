// SPDX-License-Identifier: GPL-2.0-or-later

//! Floating modal dialogs: permission prompts, pickers, text/memory viewers,
//! memory editor, and full-screen help overlay.

use super::*;
use crate::acp::elicitation::{ElicitationField, ElicitationFieldKind, ElicitationMode};
use crate::acp::types::{
    ConfigOptionValue, NoticeSeverity, PermissionOptionKind, PermissionRequest, QuotaMeter,
    RateLimitInfo, SessionConfigOption, SessionConfigOptionEntry, format_currency_amount,
};
use crate::sandbox::SandboxDriverKind;
use crate::tool_display::{build_lcs_edit_diff, build_write_file_diff};
use crate::tui::app::{
    ConfigPickerState, ElicitationAction, ElicitationFormState, ElicitationModalKind,
    ElicitationModalState, ElicitationUrlState, FormFieldInput, FormFocus,
};
use crate::tui::picker_filter::PickerFilter;
use crate::tui::text_width::grapheme_width;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn scroll_u16(scroll: usize) -> u16 {
    u16::try_from(scroll).unwrap_or(u16::MAX)
}

fn truncate_graphemes_to_width(s: &str, max_width: usize) -> String {
    if display_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let ellipsis = "…";
    let ellipsis_w = display_width(ellipsis);
    if max_width <= ellipsis_w {
        let mut out = String::new();
        let mut used = 0usize;
        for g in s.graphemes(true) {
            let gw = grapheme_width(g);
            if used + gw > max_width {
                break;
            }
            out.push_str(g);
            used += gw;
        }
        return out;
    }
    let budget = max_width - ellipsis_w;
    let mut out = String::new();
    let mut used = 0usize;
    for g in s.graphemes(true) {
        let gw = grapheme_width(g);
        if used + gw > budget {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out.push_str(ellipsis);
    out
}

const DEFAULT_TEXT_VIEWER_CONTROLS: &str = "y=copy, j/k/PgUp/PgDn=scroll, Esc/Enter/q=close";

struct TextViewerSpec<'a> {
    size_pct: (u16, u16),
    title: &'a str,
    controls: &'a str,
    accent: Color,
    header: &'a str,
    header_style: Style,
    body: &'a str,
    scroll: usize,
}

fn render_text_viewer_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    spec: TextViewerSpec<'_>,
) -> usize {
    let theme = &app.theme;
    let popup = popup_rect(app, spec.size_pct, area);
    let panel_title = format!(" {} ({}) ", sanitize_single_line(spec.title), spec.controls,);
    let inner = render_panel(frame, popup, theme, &panel_title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return spec.scroll;
    }
    let inner_w = inner.width as usize;
    let wrap_w = if inner.width > 12 {
        inner_w - 1
    } else {
        inner_w
    };
    let mut view_lines: Vec<Line<'static>> = Vec::new();
    if !spec.header.is_empty() {
        for line in wrap_plain_lines(spec.header, wrap_w) {
            view_lines.push(Line::from(Span::styled(line, spec.header_style)));
        }
        view_lines.push(Line::from(Span::styled(
            "─".repeat(wrap_w),
            fg_style(theme.ui_divider.color()),
        )));
    }
    let body_style = fg_style(theme.tool_output.color());
    for line in wrap_plain_lines(spec.body, wrap_w) {
        view_lines.push(Line::from(Span::styled(line, body_style)));
    }
    let has_scrollbar = view_lines.len() > inner.height as usize && inner.width > 12;
    let max_scroll = view_lines.len().saturating_sub(inner.height as usize);
    let clamped = spec.scroll.min(max_scroll);
    let text_area = if has_scrollbar {
        Rect {
            width: inner.width - 1,
            ..inner
        }
    } else {
        inner
    };
    frame.render_widget(
        Paragraph::new(view_lines).scroll((scroll_u16(clamped), 0)),
        text_area,
    );
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, inner, &mut sb_state);
    }
    clamped
}

struct AuthDialogView<'a> {
    methods: &'a [crate::acp::types::AuthMethod],
    selected: usize,
    has_terminal_login: bool,
    in_progress: Option<&'a str>,
    auth_url: Option<&'a str>,
    output_lines: &'a [String],
    error: Option<&'a str>,
    empty_message: Option<&'a str>,
    scroll: usize,
}

fn render_auth_dialog(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    view: AuthDialogView<'_>,
) -> usize {
    let theme = &app.theme;
    let popup = popup_rect(app, (80, 68), area);
    let accent = theme.modal_permission.color();
    let is_empty =
        view.in_progress.is_none() && view.methods.is_empty() && !view.has_terminal_login;
    let title = if is_empty {
        " ACP Authentication (Esc/Enter/q=close) "
    } else {
        " ACP Authentication "
    };
    let inner = render_panel(frame, popup, theme, title, accent);
    if inner.width == 0 || inner.height == 0 {
        return view.scroll;
    }

    let wrap_w = inner.width as usize;
    let agent_display = if app.agent_name.is_empty() {
        "(none)"
    } else {
        app.agent_name.as_str()
    };
    let mut header_lines: Vec<Line<'static>> = vec![Line::from(vec![
        Span::styled("Agent: ", fg_style(theme.ui_muted.color())),
        Span::styled(
            agent_display.to_string(),
            fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD),
        ),
    ])];

    if is_empty {
        let msg = view
            .empty_message
            .filter(|m| !m.trim().is_empty())
            .unwrap_or("Active ACP agent does not advertise any authentication methods.");
        header_lines.push(Line::default());
        for line in wrap_plain_lines(msg, wrap_w) {
            header_lines.push(Line::from(Span::styled(
                line,
                fg_style(theme.ui_muted.color()),
            )));
        }
        frame.render_widget(Paragraph::new(header_lines), inner);
        return view.scroll;
    }

    if let Some(method_id) = view.in_progress {
        let spinner = spinner_frame(app.tick);
        header_lines.push(Line::from(Span::styled(
            format!("{spinner} Authenticating with '{method_id}'..."),
            fg_style(theme.status_running.color()).add_modifier(Modifier::BOLD),
        )));
    } else {
        header_lines.push(Line::from(Span::styled(
            "Authentication required by ACP agent.",
            fg_style(theme.ui_text.color()),
        )));
    }

    if let Some(err) = view.error {
        for line in wrap_plain_lines(&format!("Error: {err}"), wrap_w) {
            header_lines.push(Line::from(Span::styled(
                line,
                fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
            )));
        }
    }

    if let Some(url) = view.auth_url {
        header_lines.push(Line::default());
        for line in wrap_plain_lines(&format!("URL: {url}"), wrap_w) {
            header_lines.push(Line::from(Span::styled(
                line,
                fg_style(theme.status_running.color())
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )));
        }
        header_lines.push(Line::from(Span::styled(
            "Open this URL in your browser (press 'c' to copy to clipboard).",
            fg_style(theme.ui_muted.color()),
        )));
    }

    header_lines.push(Line::default());
    let selected_is_terminal = view
        .methods
        .get(view.selected)
        .is_some_and(|m| m.kind.is_terminal());
    let hint = if view.in_progress.is_some() {
        "Waiting for authentication... (c=copy URL, j/k/PgUp/PgDn=scroll, Esc=dismiss)"
    } else if view.methods.is_empty() && view.has_terminal_login {
        "Press Enter or 't' to run interactive terminal login, or Esc to cancel."
    } else if selected_is_terminal {
        if view.has_terminal_login {
            "Selected method uses terminal login (Enter / t=terminal login, Up/Down, Esc=cancel):"
        } else {
            "Selected method requires terminal login (configure login_args or log in via terminal; Esc=cancel):"
        }
    } else if view.has_terminal_login {
        "Choose an authentication method (Up/Down + Enter, 1..9, t=terminal login, Esc=cancel):"
    } else {
        "Choose an authentication method (Up/Down + Enter, 1..9, Esc=cancel):"
    };
    header_lines.push(Line::from(Span::styled(
        hint,
        fg_style(theme.ui_muted.color()),
    )));

    let header_len = header_lines.len() as u16;
    if view.in_progress.is_some() {
        let max_hdr = inner.height.saturating_sub(2).max(1);
        let [header_area, log_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(header_len.min(max_hdr)),
                Constraint::Min(1),
            ])
            .areas(inner);
        frame.render_widget(Paragraph::new(header_lines), header_area);

        let mut log_lines: Vec<Line<'static>> = Vec::new();
        for raw in view.output_lines {
            for wrapped in wrap_plain_lines(raw, wrap_w) {
                log_lines.push(Line::from(Span::styled(
                    wrapped,
                    fg_style(theme.tool_output.color()),
                )));
            }
        }
        let max_scroll = log_lines.len().saturating_sub(log_area.height as usize);
        let clamped = view.scroll.min(max_scroll);
        frame.render_widget(
            Paragraph::new(log_lines).scroll((scroll_u16(clamped), 0)),
            log_area,
        );
        return clamped;
    }

    let list_h = (view.methods.len() as u16).clamp(1, 6);
    let log_min = if view.output_lines.is_empty() { 0 } else { 2 };
    let [header_area, list_area, log_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_len.min(inner.height.saturating_sub(list_h).max(1))),
            Constraint::Length(list_h),
            Constraint::Min(log_min),
        ])
        .areas(inner);
    frame.render_widget(Paragraph::new(header_lines), header_area);

    let list_items: Vec<ListItem> = view
        .methods
        .iter()
        .enumerate()
        .skip(
            view.selected
                .saturating_sub(list_area.height.saturating_sub(1) as usize),
        )
        .take(list_area.height as usize)
        .map(|(i, m)| {
            let prefix = if i == view.selected { "▶ " } else { "  " };
            let style = if i == view.selected {
                fg_style(theme.modal_selected_fg.color())
                    .bg(accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color())
            };
            let title = if m.name.is_empty() {
                m.id.clone()
            } else {
                format!("{} ({})", m.name, m.id)
            };
            let badge = m
                .kind
                .badge()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            let label = match m.description.as_deref().filter(|d| !d.is_empty()) {
                Some(desc) => format!("{prefix}{}. {title}{badge} — {desc}", i + 1),
                None => format!("{prefix}{}. {title}{badge}", i + 1),
            };
            ListItem::new(label).style(style)
        })
        .collect();
    frame.render_widget(List::new(list_items), list_area);

    if !view.output_lines.is_empty() && log_area.height > 0 {
        let log_lines: Vec<Line<'static>> = view
            .output_lines
            .iter()
            .rev()
            .take(log_area.height as usize)
            .rev()
            .map(|l| Line::from(Span::styled(l.clone(), fg_style(theme.tool_output.color()))))
            .collect();
        frame.render_widget(Paragraph::new(log_lines), log_area);
    }
    view.scroll
}

fn append_permission_locations(
    info_lines: &mut Vec<Line<'static>>,
    req: &PermissionRequest,
    theme: &Theme,
) {
    if req.tool_call.locations.is_empty() {
        return;
    }
    let shown: Vec<String> = req
        .tool_call
        .locations
        .iter()
        .take(4)
        .filter_map(|loc| {
            let p = sanitize_single_line(&loc.path);
            if p.is_empty() {
                return None;
            }
            Some(match loc.line {
                Some(line) => format!("{p}:{line}"),
                None => p,
            })
        })
        .collect();
    if shown.is_empty() {
        return;
    }
    let extra = req.tool_call.locations.len().saturating_sub(shown.len());
    let suffix = if extra > 0 {
        format!(" (+{extra} more)")
    } else {
        String::new()
    };
    info_lines.push(Line::from(vec![
        Span::styled(
            "Files: ",
            fg_style(theme.ui_muted.color()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{}{suffix}", shown.join(", ")),
            fg_style(theme.tool_input.color()),
        ),
    ]));
}

const MAX_PERMISSION_DIFF_FILES: usize = 16;
const MAX_PERMISSION_DIFF_LINES: usize = 200;

fn append_permission_diffs(
    info_lines: &mut Vec<Line<'static>>,
    req: &PermissionRequest,
    theme: &Theme,
    ui_caches: &mut crate::tui::transcript_cache::UiRenderCaches,
) {
    if req.tool_call.diffs.is_empty() {
        return;
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for diff in &req.tool_call.diffs {
        diff.path.hash(&mut hasher);
        diff.old_text.hash(&mut hasher);
        diff.new_text.hash(&mut hasher);
    }
    let content_hash = hasher.finish();
    let colors = [
        theme.diff_header.color(),
        theme.diff_added.color(),
        theme.diff_removed.color(),
        theme.diff_hunk.color(),
        theme.diff_context.color(),
        theme.ui_muted.color(),
    ];
    let hit = ui_caches
        .permission_diff
        .as_ref()
        .is_some_and(|c| c.content_hash == content_hash && c.colors == colors);
    if !hit {
        let mut diff_lines: Vec<Line<'static>> = Vec::new();
        let mut remaining_lines = MAX_PERMISSION_DIFF_LINES;
        for (idx, diff) in req
            .tool_call
            .diffs
            .iter()
            .take(MAX_PERMISSION_DIFF_FILES)
            .enumerate()
        {
            if remaining_lines == 0 {
                break;
            }
            let path = sanitize_single_line(&diff.path);
            let (stats, preview) = match diff.old_text.as_deref() {
                Some(old) => build_lcs_edit_diff(old, &diff.new_text, false),
                None => build_write_file_diff(&diff.new_text),
            };
            if idx > 0 {
                diff_lines.push(Line::default());
            }
            diff_lines.push(Line::from(Span::styled(
                format!(
                    "--- {} {stats} ---",
                    if path.is_empty() { "file" } else { &path }
                ),
                fg_style(colors[0]).add_modifier(Modifier::BOLD),
            )));
            let take_n = preview.len().min(remaining_lines);
            for dline in preview.iter().take(take_n) {
                let (prefix, text, color) = match dline {
                    DiffPreviewLine::Added(s) => ("+ ", s.as_str(), colors[1]),
                    DiffPreviewLine::Removed(s) => ("- ", s.as_str(), colors[2]),
                    DiffPreviewLine::Hunk(s) => ("", s.as_str(), colors[3]),
                    DiffPreviewLine::Context(s) => ("  ", s.as_str(), colors[4]),
                };
                diff_lines.push(Line::from(Span::styled(
                    format!("{prefix}{}", truncate_chars(text, 160)),
                    fg_style(color),
                )));
            }
            remaining_lines = remaining_lines.saturating_sub(take_n);
            if preview.len() > take_n {
                diff_lines.push(Line::from(Span::styled(
                    format!("… (+{} more diff lines)", preview.len() - take_n),
                    fg_style(colors[5]),
                )));
            }
        }
        let extra_diffs = req
            .tool_call
            .diffs
            .len()
            .saturating_sub(MAX_PERMISSION_DIFF_FILES);
        if extra_diffs > 0 {
            diff_lines.push(Line::from(Span::styled(
                format!("… (+{extra_diffs} more file diffs)"),
                fg_style(colors[5]),
            )));
        }
        ui_caches.permission_diff = Some(crate::tui::transcript_cache::CachedPermissionDiff {
            content_hash,
            colors,
            lines: diff_lines,
        });
    }
    if let Some(cached) = ui_caches.permission_diff.as_ref() {
        info_lines.extend(cached.lines.iter().cloned());
    }
}

fn append_permission_content_and_input(
    info_lines: &mut Vec<Line<'static>>,
    req: &PermissionRequest,
    theme: &Theme,
) {
    if let Some(text) = req.tool_call.text_content.as_deref() {
        let clean = sanitize_terminal_text(text);
        let bounded = truncate_chars(clean.trim_end(), 4096);
        let mut lines_iter = bounded.lines().collect::<Vec<_>>();
        if !lines_iter.is_empty() {
            let truncated = lines_iter.len() > 40;
            lines_iter.truncate(40);
            for line in lines_iter {
                info_lines.push(Line::from(Span::styled(
                    line.to_string(),
                    fg_style(theme.tool_output.color()),
                )));
            }
            if truncated {
                info_lines.push(Line::from(Span::styled(
                    "...",
                    fg_style(theme.tool_output.color()),
                )));
            }
        }
    }

    match req.tool_call.raw_input.as_ref() {
        Some(serde_json::Value::String(text)) => {
            let clean = sanitize_terminal_text(text);
            let bounded = truncate_chars(clean.trim_end(), 4096);
            let mut raw_lines: Vec<&str> = bounded.lines().collect();
            let line_truncated = raw_lines.len() > 80;
            if line_truncated {
                raw_lines.truncate(80);
            }
            if raw_lines.is_empty() {
                if req.tool_call.diffs.is_empty() && req.tool_call.text_content.is_none() {
                    info_lines.push(Line::from(Span::styled(
                        "Input: (no parameters)",
                        fg_style(theme.tool_output.color()),
                    )));
                }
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
            if other.is_some()
                || (req.tool_call.diffs.is_empty() && req.tool_call.text_content.is_none())
            {
                let input_str = other
                    .map(compact_json_preview)
                    .unwrap_or_else(|| "(no parameters)".to_string());
                info_lines.push(Line::from(Span::styled(
                    format!("Input: {input_str}"),
                    fg_style(theme.tool_output.color()),
                )));
            }
        }
    }
}

fn permission_option_accent(kind: Option<&PermissionOptionKind>, theme: &Theme) -> Color {
    match kind {
        Some(k) if k.is_allow() => theme.modal_permission_allow.color(),
        Some(k) if k.is_reject() => theme.modal_permission_reject.color(),
        _ => theme.modal_permission.color(),
    }
}

fn wrap_permission_info_lines(lines: &[Line<'static>], width: usize) -> Vec<Line<'static>> {
    let w = width.max(1);
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        match line.spans.as_slice() {
            [] => out.push(Line::default()),
            [span] => {
                let chunks = wrap_plain_lines(span.content.as_ref(), w);
                if chunks.is_empty() {
                    out.push(Line::default());
                } else {
                    for chunk in chunks {
                        out.push(Line::from(Span::styled(chunk, span.style)));
                    }
                }
            }
            spans => {
                if spans_width(spans) as usize <= w {
                    out.push(line.clone());
                } else {
                    let combined: String = spans.iter().map(|s| s.content.as_ref()).collect();
                    let style = spans.last().map_or_else(Style::default, |s| s.style);
                    for chunk in wrap_plain_lines(&combined, w) {
                        out.push(Line::from(Span::styled(chunk, style)));
                    }
                }
            }
        }
    }
    out
}

fn render_permission_modal(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    theme: &Theme,
    view: PermissionModalView<'_>,
) -> (Option<(u16, u16)>, usize) {
    let req = view.req;
    let popup = popup_rect(app, (80, 78), area);
    let perm_color = theme.modal_permission.color();
    let modal_title = if !view.is_acp {
        " MCP Permission Request ".to_string()
    } else {
        let queued = app.pending_acp_permission_count();
        if queued > 0 {
            format!(" ACP Permission Request (1/{}) ", queued + 1)
        } else {
            " ACP Permission Request ".to_string()
        }
    };
    let inner = render_panel(frame, popup, theme, &modal_title, perm_color);

    let opts_height = if view.reason_input.is_some() {
        3
    } else {
        (req.options.len() as u16).clamp(2, 7)
    };
    let [info_area, hint_area, opts_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(opts_height),
        ])
        .areas(inner);

    let raw_title = req.tool_call.title.as_deref().unwrap_or("Tool execution");
    let search_display = if req.tool_call.diffs.is_empty() && req.tool_call.text_content.is_none() {
        parse_search_call_display_from_obj(
            req.tool_call.kind.as_deref(),
            req.tool_call
                .raw_input
                .as_ref()
                .and_then(serde_json::Value::as_object),
        )
        .filter(|s| !s.has_extra_fields)
    } else {
        None
    };
    let kind = req.tool_call.kind.as_deref().unwrap_or("unknown");
    let status_part = req
        .tool_call
        .status
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let id_part = req
        .tool_call
        .tool_call_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|id| format!(" #{}", truncate_chars(id, 24)))
        .unwrap_or_default();
    let header_text = match &search_display {
        Some(search) => format!("Tool: {}{status_part}{id_part}", search.subject),
        None => format!("Tool: {raw_title} [{kind}]{status_part}{id_part}"),
    };

    let mut info_lines = vec![
        Line::from(Span::styled(
            header_text,
            fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];
    append_permission_locations(&mut info_lines, req, theme);
    append_permission_diffs(&mut info_lines, req, theme, &mut app.ui_caches);
    if let Some(search) = search_display {
        for (label, value) in search.fields {
            info_lines.push(Line::from(vec![
                Span::styled(
                    format!("{label}: "),
                    fg_style(theme.ui_muted.color()).add_modifier(Modifier::BOLD),
                ),
                Span::styled(value, fg_style(theme.tool_input.color())),
            ]));
        }
    } else {
        append_permission_content_and_input(&mut info_lines, req, theme);
    }

    let wrap_w = if info_area.width > 12 {
        (info_area.width - 1) as usize
    } else {
        info_area.width as usize
    };
    let wrapped_info = wrap_permission_info_lines(&info_lines, wrap_w);
    let has_scrollbar = wrapped_info.len() > info_area.height as usize && info_area.width > 12;
    let text_area = if has_scrollbar {
        Rect {
            width: info_area.width - 1,
            ..info_area
        }
    } else {
        info_area
    };
    let max_scroll = wrapped_info.len().saturating_sub(info_area.height as usize);
    let clamped = view.scroll.min(max_scroll);
    frame.render_widget(
        Paragraph::new(wrapped_info).scroll((scroll_u16(clamped), 0)),
        text_area,
    );
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, info_area, &mut sb_state);
    }

    let hint_text = if view.reason_input.is_some() {
        "Type rejection feedback for the agent (Enter=reject, Esc=back to choices):".to_string()
    } else {
        let mut keys = vec!["Up/Down + Enter", "1..9"];
        if max_scroll > 0 {
            keys.push("PgUp/PgDn=scroll");
        }
        if req
            .options
            .iter()
            .any(|o| matches!(o.kind, Some(PermissionOptionKind::AllowOnce)))
        {
            keys.push("y=allow once");
        }
        if req
            .options
            .iter()
            .any(|o| o.kind.as_ref().is_some_and(PermissionOptionKind::is_reject))
        {
            keys.push("n=reject");
        }
        if req.options.iter().any(|o| o.option_id == "deny_reason") {
            keys.push("r=reject with reason");
        }
        keys.push("Esc=cancel");
        format!("Choose ({}):", keys.join(", "))
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(&hint_text, hint_area.width as usize),
            fg_style(theme.ui_muted.color()),
        ))),
        hint_area,
    );

    if let Some(buf) = view.reason_input {
        let prompt_lines = vec![
            Line::from(Span::styled(
                "Reason:",
                fg_style(perm_color).add_modifier(Modifier::BOLD),
            )),
            Line::from(vec![
                Span::styled("> ", fg_style(perm_color).add_modifier(Modifier::BOLD)),
                Span::styled(buf.text.clone(), fg_style(theme.ui_text.color())),
            ]),
        ];
        frame.render_widget(Paragraph::new(prompt_lines), opts_area);
        let before_cursor: String = buf.text.chars().take(buf.cursor_chars).collect();
        let max_x = opts_area.x + opts_area.width.saturating_sub(1);
        let cx = (opts_area.x + 2 + display_width(&before_cursor) as u16).min(max_x);
        let cy = (opts_area.y + 1).min(opts_area.y + opts_area.height.saturating_sub(1));
        (Some((cx, cy)), clamped)
    } else {
        let list_items: Vec<ListItem> = req
            .options
            .iter()
            .enumerate()
            .skip(
                view.selected
                    .saturating_sub(opts_area.height.saturating_sub(1) as usize),
            )
            .take(opts_area.height as usize)
            .map(|(i, opt)| {
                let prefix = if i == view.selected { "▶ " } else { "  " };
                let accent = permission_option_accent(opt.kind.as_ref(), theme);
                let style = if i == view.selected {
                    fg_style(theme.modal_selected_fg.color())
                        .bg(accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    match opt.kind.as_ref() {
                        Some(k) if k.is_allow() || k.is_reject() => fg_style(accent),
                        _ => fg_style(theme.ui_text.color()),
                    }
                };
                let marker = opt
                    .kind
                    .as_ref()
                    .map(|k| format!(" {}", k.marker()))
                    .unwrap_or_default();
                let badge = opt
                    .kind
                    .as_ref()
                    .and_then(PermissionOptionKind::badge)
                    .map(|b| format!(" [{b}]"))
                    .unwrap_or_default();
                ListItem::new(format!("{prefix}{}. {}{marker}{badge}", i + 1, opt.name))
                    .style(style)
            })
            .collect();
        frame.render_widget(List::new(list_items), opts_area);
        (None, clamped)
    }
}

struct PermissionModalView<'a> {
    req: &'a PermissionRequest,
    selected: usize,
    scroll: usize,
    reason_input: Option<&'a TextBuffer>,
    is_acp: bool,
}

fn format_config_current_value(opt: &SessionConfigOption) -> String {
    if opt.is_boolean() {
        return match opt
            .current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_bool)
        {
            Some(true) => "[on]".to_string(),
            Some(false) => "[off]".to_string(),
            None => "[unset]".to_string(),
        };
    }
    let Some(raw) = opt
        .current_value
        .as_ref()
        .and_then(ConfigOptionValue::as_str)
    else {
        return "(unset)".to_string();
    };
    if let Some(choice) = opt.select_options().find(|c| c.value == raw) {
        let cname = choice.name.trim();
        if !cname.is_empty() {
            return sanitize_single_line(cname);
        }
    }
    sanitize_single_line(raw)
}

fn render_config_picker_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: ConfigPickerState,
) {
    let theme = &app.theme;
    let accent = theme.modal_mode.color();
    let popup = popup_rect(app, (68, 62), area);
    if app.config_options.is_empty() {
        let inner = render_panel(
            frame,
            popup,
            theme,
            " Session Config (Esc/Enter/q=close) ",
            accent,
        );
        frame.render_widget(
            Paragraph::new("No session config options advertised by this agent.")
                .style(fg_style(theme.ui_muted.color())),
            inner,
        );
        return;
    }

    let sel_opt = state.selected_option.min(app.config_options.len() - 1);
    let Some(opt) = app.config_options.get(sel_opt) else {
        return;
    };

    if let Some(sel_val) = state.selecting_value {
        let opt_title = sanitize_single_line(opt.display_name());
        let title = format!(" Config: {opt_title} (Enter/Space=apply, Esc/Backspace=back) ");
        let inner = render_panel(frame, popup, theme, &title, accent);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let [list_area, footer_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(3)])
            .areas(inner);

        let cur_raw = opt
            .current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_str);
        let mut rows: Vec<(String, Style)> = Vec::new();
        let mut flat_choice_descs: Vec<Option<String>> = Vec::new();
        let mut choice_idx = 0usize;
        let mut highlighted_row = 0usize;

        for entry in &opt.options {
            match entry {
                SessionConfigOptionEntry::Option(choice) => {
                    let is_sel = choice_idx == sel_val;
                    if is_sel {
                        highlighted_row = rows.len();
                    }
                    let mark = if cur_raw == Some(choice.value.as_str()) {
                        "*"
                    } else {
                        " "
                    };
                    let prefix = if is_sel { "▶ " } else { "  " };
                    let label = if choice.name.trim().is_empty() {
                        sanitize_single_line(&choice.value)
                    } else {
                        format!(
                            "{} ({})",
                            sanitize_single_line(&choice.name),
                            sanitize_single_line(&choice.value)
                        )
                    };
                    let style = if is_sel {
                        fg_style(theme.modal_selected_fg.color())
                            .bg(accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        fg_style(theme.ui_text.color())
                    };
                    rows.push((format!("{prefix}{mark} {label}"), style));
                    flat_choice_descs.push(choice.description.clone());
                    choice_idx += 1;
                }
                SessionConfigOptionEntry::Group(group) => {
                    let header_label = group
                        .display_name()
                        .map(sanitize_single_line)
                        .unwrap_or_else(|| "Group".to_string());
                    rows.push((
                        format!("  ── {header_label} ──"),
                        fg_style(theme.ui_muted.color()).add_modifier(Modifier::BOLD),
                    ));
                    for choice in &group.options {
                        let is_sel = choice_idx == sel_val;
                        if is_sel {
                            highlighted_row = rows.len();
                        }
                        let mark = if cur_raw == Some(choice.value.as_str()) {
                            "*"
                        } else {
                            " "
                        };
                        let prefix = if is_sel { "▶ " } else { "  " };
                        let label = if choice.name.trim().is_empty() {
                            sanitize_single_line(&choice.value)
                        } else {
                            format!(
                                "{} ({})",
                                sanitize_single_line(&choice.name),
                                sanitize_single_line(&choice.value)
                            )
                        };
                        let style = if is_sel {
                            fg_style(theme.modal_selected_fg.color())
                                .bg(accent)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            fg_style(theme.ui_text.color())
                        };
                        rows.push((format!("{prefix}{mark}   {label}"), style));
                        flat_choice_descs.push(choice.description.clone());
                        choice_idx += 1;
                    }
                }
            }
        }

        let vis_h = list_area.height as usize;
        let scroll = highlighted_row.saturating_sub(vis_h.saturating_sub(1));
        let list_items: Vec<ListItem> = rows
            .into_iter()
            .skip(scroll)
            .take(vis_h)
            .map(|(text, style)| ListItem::new(text).style(style))
            .collect();
        frame.render_widget(List::new(list_items), list_area);

        let choice_desc = flat_choice_descs
            .get(sel_val)
            .and_then(|d| d.as_deref())
            .filter(|d| !d.trim().is_empty())
            .or_else(|| opt.description.as_deref().filter(|d| !d.trim().is_empty()))
            .unwrap_or("Select a value and press Enter to apply.");
        let footer = vec![
            Line::from(Span::styled(
                "─".repeat(footer_area.width as usize),
                fg_style(theme.ui_divider.color()),
            )),
            Line::from(Span::styled(
                sanitize_single_line(choice_desc),
                fg_style(theme.ui_muted.color()),
            )),
        ];
        frame.render_widget(
            Paragraph::new(footer).wrap(Wrap { trim: false }),
            footer_area,
        );
        return;
    }

    let inner = render_panel(
        frame,
        popup,
        theme,
        " Session Config (Enter/Space=edit/toggle, Esc=close) ",
        accent,
    );
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let [list_area, footer_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(4)])
        .areas(inner);

    let vis_h = list_area.height as usize;
    let scroll = sel_opt.saturating_sub(vis_h.saturating_sub(1));
    let list_items: Vec<ListItem> = app
        .config_options
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vis_h)
        .map(|(i, o)| {
            let prefix = if i == sel_opt { "▶ " } else { "  " };
            let name = sanitize_single_line(o.display_name());
            let cat = o
                .category
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| format!(" [{}]", sanitize_single_line(c)))
                .unwrap_or_default();
            let val = format_config_current_value(o);
            let style = if i == sel_opt {
                fg_style(theme.modal_selected_fg.color())
                    .bg(accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color())
            };
            ListItem::new(format!("{prefix}{name}{cat}: {val}")).style(style)
        })
        .collect();
    frame.render_widget(List::new(list_items), list_area);

    let kind_hint = if opt.is_boolean() {
        "Boolean toggle (press Enter or Space to toggle)"
    } else {
        "Select option (press Enter or Space to choose)"
    };
    let desc = opt
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or("No description provided by agent.");
    let footer = vec![
        Line::from(Span::styled(
            "─".repeat(footer_area.width as usize),
            fg_style(theme.ui_divider.color()),
        )),
        Line::from(Span::styled(
            sanitize_single_line(desc),
            fg_style(theme.ui_text.color()),
        )),
        Line::from(Span::styled(kind_hint, fg_style(theme.ui_muted.color()))),
    ];
    frame.render_widget(
        Paragraph::new(footer).wrap(Wrap { trim: false }),
        footer_area,
    );
}

pub(super) fn render_modal(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if matches!(app.modal, Some(ActiveModal::Help)) {
        if let Some(pos) = render_help_modal(frame, area, app) {
            frame.set_cursor_position(pos);
            app.cursor_pos = Some(pos);
        }
        return;
    }
    let Some(mut modal) = app.modal.take() else {
        return;
    };
    let theme = app.theme.clone();
    let mut modal_cursor: Option<(u16, u16)> = None;
    match &mut modal {
        ActiveModal::Permission {
            req,
            selected,
            scroll,
            reason_input,
            is_acp,
            ..
        } => {
            let (cur, clamped) = render_permission_modal(
                frame,
                area,
                app,
                &theme,
                PermissionModalView {
                    req,
                    selected: *selected,
                    scroll: *scroll,
                    reason_input: reason_input.as_ref(),
                    is_acp: *is_acp,
                },
            );
            modal_cursor = cur;
            *scroll = clamped;
        }
        ActiveModal::Elicitation(state) => {
            let (cur, clamped) = render_elicitation_modal(frame, area, app, state);
            modal_cursor = cur;
            state.scroll = clamped;
        }
        ActiveModal::ModePicker { filter } => {
            let items: Vec<TaggedPickerRow<'_>> = app
                .available_modes
                .iter()
                .map(|m| TaggedPickerRow {
                    name: &m.name,
                    active: m.id == app.current_mode,
                    // Modes carry no separate user-facing tag: the mode id is an
                    // internal identifier (used for `current_mode` and
                    // `session/set_mode`), not display text, and agents commonly
                    // send `name == id`, which would duplicate the name column.
                    tag: "",
                    badge: None,
                    detail: m.description.as_deref().unwrap_or(""),
                })
                .collect();
            let title = if items.is_empty() {
                " Select Mode (Esc/Enter/q=close) "
            } else {
                " Select Mode (/=filter, Enter=apply, Esc=close) "
            };
            render_tagged_picker_table(
                frame,
                PickerSpec {
                    popup_rect: popup_rect(app, (55, 45), area),
                    title,
                    accent: theme.modal_mode.color(),
                    selected: filter.selected,
                    filter_active: filter.active,
                    filter_query: &filter.query,
                    empty_message: "No selectable modes advertised by this agent.",
                },
                filter,
                &items,
                &theme,
            );
        }
        ActiveModal::ModelPicker { filter } => {
            let items: Vec<TaggedPickerRow<'_>> = app
                .available_models
                .iter()
                .map(|m| TaggedPickerRow {
                    name: &m.name,
                    active: m.model_id == app.current_model,
                    // Only show the model id column when it differs from the
                    // display name; agents like Ollama commonly send identical
                    // strings, which would duplicate the name column.
                    tag: if m.model_id == m.name {
                        ""
                    } else {
                        m.model_id.as_str()
                    },
                    badge: None,
                    detail: m.description.as_deref().unwrap_or(""),
                })
                .collect();
            let title = if items.is_empty() {
                " Select Model (Esc/Enter/q=close) "
            } else {
                " Select Model (/=filter, Enter=apply, Esc=close) "
            };
            render_tagged_picker_table(
                frame,
                PickerSpec {
                    popup_rect: popup_rect(app, (60, 60), area),
                    title,
                    accent: theme.modal_model.color(),
                    selected: filter.selected,
                    filter_active: filter.active,
                    filter_query: &filter.query,
                    empty_message: "No selectable models advertised by this agent.",
                },
                filter,
                &items,
                &theme,
            );
        }
        ActiveModal::ConfigPicker(state) => {
            render_config_picker_modal(frame, area, app, *state);
        }
        ActiveModal::AgentPicker { filter } => {
            let items: Vec<TaggedPickerRow<'_>> = app
                .available_agents
                .iter()
                .map(|a| {
                    let status_color = match a.status {
                        crate::agents::probe::AgentAvailability::Available => {
                            theme.status_ok.color()
                        }
                        crate::agents::probe::AgentAvailability::Missing => {
                            theme.status_warning.color()
                        }
                        crate::agents::probe::AgentAvailability::Remote => {
                            theme.status_pending.color()
                        }
                        crate::agents::probe::AgentAvailability::Checking => theme.ui_muted.color(),
                    };
                    TaggedPickerRow {
                        name: &a.name,
                        active: !app.agent_label.is_empty() && a.name == app.agent_label,
                        tag: a.runtime.as_str(),
                        badge: Some((a.status.as_str(), status_color)),
                        detail: a.description.as_deref().unwrap_or(&a.command_summary),
                    }
                })
                .collect();
            let title = if items.is_empty() {
                " Select Agent (Esc/Enter/q=close) "
            } else {
                " Select Agent (/=filter, Enter=select, u=upgrade, Esc=close) "
            };
            render_tagged_picker_table(
                frame,
                PickerSpec {
                    popup_rect: popup_rect(app, (76, 60), area),
                    title,
                    accent: theme.modal_mode.color(),
                    selected: filter.selected,
                    filter_active: filter.active,
                    filter_query: &filter.query,
                    empty_message: "No agent presets or recipes available.",
                },
                filter,
                &items,
                &theme,
            );
        }
        ActiveModal::AgentBuild(state) => {
            render_agent_build_modal(frame, area, app, state);
        }
        ActiveModal::SandboxPicker { filter } => {
            let items: Vec<TaggedPickerRow<'_>> = app
                .available_sandboxes
                .iter()
                .map(|s| TaggedPickerRow {
                    name: s.name.as_deref().unwrap_or("(none)"),
                    active: s.name.as_deref() == app.sandbox_name.as_deref(),
                    tag: s.driver.map(SandboxDriverKind::as_str).unwrap_or(""),
                    badge: s.platform.as_deref().map(|p| (p, theme.ui_text.color())),
                    detail: s.description.as_deref().unwrap_or(""),
                })
                .collect();
            let title = if items.is_empty() {
                " Select Sandbox (Esc/Enter/q=close) "
            } else {
                " Select Sandbox (/=filter, Enter=switch, Esc=close) "
            };
            render_tagged_picker_table(
                frame,
                PickerSpec {
                    popup_rect: popup_rect(app, (60, 50), area),
                    title,
                    accent: theme.modal_model.color(),
                    selected: filter.selected,
                    filter_active: filter.active,
                    filter_query: &filter.query,
                    empty_message: "No sandbox presets configured.",
                },
                filter,
                &items,
                &theme,
            );
        }
        ActiveModal::RefsPicker { filter } => {
            let popup = popup_rect(app, (70, 50), area);
            // Content width inside the panel: two columns are consumed by the
            // accent bar and its spacer (see `render_panel`).
            let inner_width = popup.width.saturating_sub(2) as usize;
            let name_col = app
                .ref_options
                .iter()
                .map(|r| r.name.chars().count())
                .max()
                .unwrap_or(0)
                .min(inner_width.saturating_sub(12));
            let title = if app.ref_options.is_empty() {
                " Reference Repositories (Esc/Enter/q=close) "
            } else {
                " Reference Repositories (/=filter, read-only, Esc=close) "
            };
            let spec = PickerSpec {
                popup_rect: popup,
                title,
                accent: theme.modal_model.color(),
                selected: filter.selected,
                filter_active: filter.active,
                filter_query: &filter.query,
                empty_message: "No reference repositories attached.",
            };
            let inner = render_panel(frame, popup, &theme, spec.title, spec.accent);
            if inner.width > 0 && inner.height > 0 {
                if filter.matches.is_empty() {
                    render_picker_empty(frame, inner, &spec, &theme);
                } else {
                    let scroll = spec
                        .selected
                        .saturating_sub(inner.height.saturating_sub(1) as usize);
                    let rows: Vec<Row> = filter
                        .matches
                        .iter()
                        .enumerate()
                        .skip(scroll)
                        .take(inner.height as usize)
                        .filter_map(|(vis_i, &orig_i)| {
                            app.ref_options.get(orig_i).map(|r| (vis_i, r))
                        })
                        .map(|(vis_i, r)| {
                            let is_sel = vis_i == filter.selected;
                            let name_style = if is_sel {
                                fg_style(theme.modal_selected_fg.color())
                                    .bg(theme.modal_model.color())
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD)
                            };
                            let desc_style = if is_sel {
                                fg_style(theme.modal_selected_fg.color())
                                    .bg(theme.modal_model.color())
                            } else {
                                fg_style(theme.ui_muted.color())
                            };
                            let mut detail = r.git_summary.clone();
                            if let Some(mount) = &r.mount {
                                detail.push_str(&format!(" | env_mount={mount}"));
                            }
                            if let Some(desc) = &r.description {
                                detail.push_str(&format!(" | {desc}"));
                            }
                            Row::new(vec![
                                Cell::from(
                                    Line::from(format!("  {}", r.name)).alignment(Alignment::Right),
                                )
                                .style(name_style),
                                Cell::from(format!(" {detail}")).style(desc_style),
                            ])
                        })
                        .collect();
                    let table = Table::new(
                        rows,
                        [Constraint::Length(name_col as u16 + 2), Constraint::Min(0)],
                    )
                    .column_spacing(0);
                    frame.render_widget(table, inner);
                }
                render_filter_overlay(frame, popup, spec, &theme);
            }
        }
        ActiveModal::FolderPicker { filter } => {
            let is_mem = app.index.mode == IndexMode::Memories;
            let total: usize = app
                .index
                .folders
                .iter()
                .map(|f| {
                    if is_mem {
                        f.memory_count
                    } else {
                        f.session_count
                    }
                })
                .sum();
            let mut rows: Vec<String> = Vec::new();
            for &orig_idx in &filter.matches {
                let mark = if app.index.selected_folder == orig_idx {
                    "*"
                } else {
                    " "
                };
                if orig_idx == 0 {
                    rows.push(format!("{mark} All repositories ({total})"));
                } else if let Some(folder) = app.index.folders.get(orig_idx - 1) {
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
            }
            render_picker_modal(
                frame,
                PickerSpec {
                    popup_rect: popup_rect(app, (65, 60), area),
                    title: " Change Repository Folder (/=filter, Enter=select, Esc=close) ",
                    accent: theme.modal_mode.color(),
                    selected: filter.selected,
                    filter_active: filter.active,
                    filter_query: &filter.query,
                    empty_message: "No repositories found.",
                },
                rows,
                &theme,
            );
        }
        ActiveModal::MemoryViewer { entry, scroll } => {
            let popup = popup_rect(app, (78, 82), area);
            let s = &entry.summary;
            let inner = render_panel(
                frame,
                popup,
                &theme,
                &format!(
                    " Memory: {} ({} | e=edit, j/k/PgUp/PgDn=scroll, Esc/q=close) ",
                    s.key, s.repo_name
                ),
                theme.modal_model.color(),
            );

            if inner.width > 0 && inner.height > 0 {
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
                        fg_style(theme.ui_muted.color()),
                    )),
                    Line::from(Span::styled(
                        "─".repeat(inner.width as usize),
                        fg_style(theme.ui_divider.color()),
                    )),
                ];
                let md_width = inner.width.saturating_sub(3).max(10) as usize;
                let content_hash = crate::tui::transcript_cache::render_cache_hash(&entry.content);
                let mem_key_id = s.id.to_string();
                let hit = app.ui_caches.memory_viewer_md.as_ref().is_some_and(|c| {
                    c.key_id == mem_key_id
                        && c.version == s.updated_ts
                        && c.content_hash == content_hash
                        && c.width == md_width
                        && c.theme == theme
                });
                if !hit {
                    let mut rendered = Vec::new();
                    render_markdown_lines(&entry.content, md_width, &theme, &mut rendered);
                    app.ui_caches.memory_viewer_md =
                        Some(crate::tui::transcript_cache::CachedMarkdownLines {
                            key_id: mem_key_id,
                            version: s.updated_ts,
                            content_hash,
                            width: md_width,
                            theme: theme.clone(),
                            lines: rendered,
                        });
                }
                if let Some(cached) = app.ui_caches.memory_viewer_md.as_ref() {
                    view_lines.extend(cached.lines.iter().cloned());
                }
                let max_scroll = view_lines.len().saturating_sub(inner.height as usize);
                let clamped_scroll = (*scroll).min(max_scroll);
                *scroll = clamped_scroll;
                frame.render_widget(
                    Paragraph::new(view_lines).scroll((scroll_u16(clamped_scroll), 0)),
                    inner,
                );
            }
        }
        ActiveModal::MemoryEditor(ed) => {
            modal_cursor = render_memory_editor(frame, area, app, ed);
        }
        ActiveModal::ErrorDialog {
            title,
            summary,
            details,
            scroll,
        } => {
            *scroll = render_text_viewer_modal(
                frame,
                area,
                app,
                TextViewerSpec {
                    size_pct: (82, 75),
                    title,
                    controls: DEFAULT_TEXT_VIEWER_CONTROLS,
                    accent: theme.status_error.color(),
                    header: summary,
                    header_style: fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
                    body: details,
                    scroll: *scroll,
                },
            );
        }
        ActiveModal::SandboxError {
            name,
            message,
            scroll,
        } => {
            *scroll = render_text_viewer_modal(
                frame,
                area,
                app,
                TextViewerSpec {
                    size_pct: (82, 75),
                    title: &format!("Sandbox '{name}' failed to start"),
                    controls: "r=retry, y=copy, j/k/PgUp/PgDn=scroll, Esc/Enter/q=close",
                    accent: theme.status_error.color(),
                    header: "Press 'r' to retry starting the sandbox, 'y' to copy, or Esc/Enter/q to dismiss.",
                    header_style: fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
                    body: message,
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
            *scroll = render_text_viewer_modal(
                frame,
                area,
                app,
                TextViewerSpec {
                    size_pct: (82, 78),
                    title,
                    controls: "y=copy, c=copy code, j/k/PgUp/PgDn=scroll, Esc/Enter/q=close",
                    accent: theme.modal_model.color(),
                    header: subtitle,
                    header_style: fg_style(theme.ui_muted.color()),
                    body,
                    scroll: *scroll,
                },
            );
        }
        ActiveModal::PlanViewer {
            selected_plan,
            scroll,
        } => {
            *scroll = render_plan_viewer_modal(frame, area, app, *selected_plan, *scroll);
        }
        ActiveModal::ContextViewer { scroll } => {
            *scroll = render_context_viewer_modal(frame, area, app, *scroll);
        }
        ActiveModal::PermissionsPicker {
            rules,
            selected,
            notice,
        } => {
            render_permissions_picker_modal(frame, area, app, rules, *selected, notice.as_deref());
        }
        ActiveModal::DiffViewer(state) => {
            render_diff_viewer_modal(frame, area, app, state);
        }
        ActiveModal::AuthDialog {
            methods,
            selected,
            has_terminal_login,
            in_progress,
            auth_url,
            output_lines,
            error,
            empty_message,
            scroll,
        } => {
            *scroll = render_auth_dialog(
                frame,
                area,
                app,
                AuthDialogView {
                    methods,
                    selected: *selected,
                    has_terminal_login: *has_terminal_login,
                    in_progress: in_progress.as_deref(),
                    auth_url: auth_url.as_deref(),
                    output_lines,
                    error: error.as_deref(),
                    empty_message: empty_message.as_deref(),
                    scroll: *scroll,
                },
            );
        }
        ActiveModal::RewindPicker(state) => {
            render_rewind_picker_modal(frame, area, app, state);
        }
        ActiveModal::Help => {}
    }
    app.modal = Some(modal);
    if let Some(pos) = modal_cursor {
        frame.set_cursor_position(pos);
        app.cursor_pos = Some(pos);
    }
}

fn format_elicitation_field_badge(field: &ElicitationField) -> String {
    let mut parts = Vec::new();
    match &field.kind {
        ElicitationFieldKind::Text {
            format,
            min_length,
            max_length,
            ..
        } => {
            if let Some(fmt) = format {
                parts.push(fmt.label().to_string());
            } else {
                parts.push("string".to_string());
            }
            match (min_length, max_length) {
                (Some(min), Some(max)) => parts.push(format!("{min}..={max} chars")),
                (Some(min), None) => parts.push(format!(">={min} chars")),
                (None, Some(max)) => parts.push(format!("<={max} chars")),
                (None, None) => {}
            }
        }
        ElicitationFieldKind::Number {
            integer_only,
            minimum,
            maximum,
            ..
        } => {
            parts.push(if *integer_only { "integer" } else { "number" }.to_string());
            match (minimum, maximum) {
                (Some(min), Some(max)) => parts.push(format!("{min}..={max}")),
                (Some(min), None) => parts.push(format!(">={min}")),
                (None, Some(max)) => parts.push(format!("<={max}")),
                (None, None) => {}
            }
        }
        ElicitationFieldKind::Boolean { .. } => parts.push("boolean".to_string()),
        ElicitationFieldKind::SingleSelect { .. } => parts.push("select".to_string()),
        ElicitationFieldKind::MultiSelect {
            min_items,
            max_items,
            ..
        } => {
            parts.push("multi".to_string());
            match (min_items, max_items) {
                (Some(min), Some(max)) => parts.push(format!("{min}..={max} items")),
                (Some(min), None) => parts.push(format!(">={min} items")),
                (None, Some(max)) => parts.push(format!("<={max} items")),
                (None, None) => {}
            }
        }
    }
    format!("[{}]", parts.join(", "))
}

fn render_elicitation_action_bar(
    frame: &mut Frame,
    area: Rect,
    focused_action: Option<ElicitationAction>,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    if area.height >= 2 {
        let divider_area = Rect { height: 1, ..area };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "─".repeat(area.width as usize),
                fg_style(theme.ui_divider.color()),
            ))),
            divider_area,
        );
    }
    let btn_area = Rect {
        y: area.y + u16::from(area.height >= 2),
        height: 1,
        ..area
    };
    let buttons = [
        (
            ElicitationAction::Accept,
            " Accept ",
            theme.modal_permission_allow.color(),
        ),
        (
            ElicitationAction::Decline,
            " Decline ",
            theme.modal_permission_reject.color(),
        ),
        (
            ElicitationAction::Cancel,
            " Cancel ",
            theme.status_warning.color(),
        ),
    ];
    let mut spans = Vec::new();
    for (idx, (action, label, accent)) in buttons.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("   "));
        }
        let style = if focused_action == Some(action) {
            fg_style(theme.modal_selected_fg.color())
                .bg(accent)
                .add_modifier(Modifier::BOLD)
        } else {
            fg_style(accent).add_modifier(Modifier::BOLD)
        };
        spans.push(Span::styled(format!("[{label}]"), style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), btn_area);
}

fn render_elicitation_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &ElicitationModalState,
) -> (Option<(u16, u16)>, usize) {
    match &state.kind {
        ElicitationModalKind::Form(form) => {
            render_elicitation_form_modal(frame, area, app, state, form)
        }
        ElicitationModalKind::Url(url_state) => {
            let clamped = render_elicitation_url_modal(frame, area, app, state, url_state);
            (None, clamped)
        }
    }
}

struct ElicitationFormRow {
    lines: Vec<Line<'static>>,
    field_idx: usize,
    is_text_input: bool,
    input_col_offset: usize,
    text_len_to_cursor: usize,
}

fn build_elicitation_form_rows(
    fields: &[ElicitationField],
    form: &ElicitationFormState,
    wrap_w: usize,
    theme: &Theme,
) -> Vec<ElicitationFormRow> {
    let mut rows = Vec::new();
    for (idx, field) in fields.iter().enumerate() {
        let Some(input) = form.fields.get(idx) else {
            continue;
        };
        let focused = form.focus == FormFocus::Field(idx);
        let req_mark = if field.required { " *" } else { "" };
        let badge = format_elicitation_field_badge(field);
        let title_style = if focused {
            fg_style(theme.modal_permission.color()).add_modifier(Modifier::BOLD)
        } else {
            fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD)
        };
        let prefix = if focused { "▶ " } else { "  " };
        let badge_style = fg_style(theme.ui_muted.color());

        match input {
            FormFieldInput::Text(buf) => {
                let label_line = format!("{prefix}{}{req_mark} {badge}", field.title);
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(vec![
                        Span::styled(format!("{prefix}{}{req_mark} ", field.title), title_style),
                        Span::styled(badge, badge_style),
                    ])],
                    field_idx: idx,
                    is_text_input: false,
                    input_col_offset: label_line.chars().count(),
                    text_len_to_cursor: 0,
                });
                let prompt_prefix = if focused { "  > " } else { "    " };
                let input_w = wrap_w.saturating_sub(4).max(1);
                let before_cursor: String = buf.text.chars().take(buf.cursor_chars).collect();
                let cursor_w = display_width(&before_cursor);
                let scroll_x = cursor_w.saturating_sub(input_w.saturating_sub(1));
                let (visible_slice, skipped_w): (String, usize) = {
                    let mut skipped = 0usize;
                    let mut out = String::new();
                    let mut used = 0usize;
                    for g in buf.text.graphemes(true) {
                        let gw = grapheme_width(g);
                        if skipped < scroll_x {
                            skipped += gw;
                            continue;
                        }
                        if used + gw > input_w {
                            break;
                        }
                        out.push_str(g);
                        used += gw;
                    }
                    (out, skipped)
                };
                let value_style = if focused {
                    fg_style(theme.ui_text.color()).add_modifier(Modifier::UNDERLINED)
                } else if buf.text.is_empty() {
                    fg_style(theme.ui_muted.color())
                } else {
                    fg_style(theme.ui_text.color())
                };
                let shown = if visible_slice.is_empty() && !focused {
                    "(empty)".to_string()
                } else {
                    visible_slice
                };
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(vec![
                        Span::styled(
                            prompt_prefix,
                            if focused {
                                fg_style(theme.modal_permission.color())
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                fg_style(theme.ui_muted.color())
                            },
                        ),
                        Span::styled(shown, value_style),
                    ])],
                    field_idx: idx,
                    is_text_input: focused,
                    input_col_offset: 4,
                    text_len_to_cursor: cursor_w
                        .saturating_sub(skipped_w)
                        .min(input_w.saturating_sub(1)),
                });
            }
            FormFieldInput::Boolean(val) => {
                let mark = if *val { "[x] true" } else { "[ ] false" };
                let val_color = if *val {
                    theme.status_ok.color()
                } else {
                    theme.ui_muted.color()
                };
                let hint = if focused { "  (Space=toggle)" } else { "" };
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(vec![
                        Span::styled(format!("{prefix}{}{req_mark} ", field.title), title_style),
                        Span::styled(badge, badge_style),
                        Span::raw("  "),
                        Span::styled(mark, fg_style(val_color).add_modifier(Modifier::BOLD)),
                        Span::styled(hint, fg_style(theme.ui_muted.color())),
                    ])],
                    field_idx: idx,
                    is_text_input: false,
                    input_col_offset: 0,
                    text_len_to_cursor: 0,
                });
            }
            FormFieldInput::SingleSelect { selected } => {
                let ElicitationFieldKind::SingleSelect { options, .. } = &field.kind else {
                    continue;
                };
                let value_label = match selected.and_then(|s| options.get(s).map(|o| (s, o))) {
                    Some((i, opt)) => format!("◀ {} ▶ ({}/{})", opt.label, i + 1, options.len()),
                    None => format!("◀ (none) ▶ (0/{})", options.len()),
                };
                let hint = if focused { "  (h/l/Space=cycle)" } else { "" };
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(vec![
                        Span::styled(format!("{prefix}{}{req_mark} ", field.title), title_style),
                        Span::styled(badge, badge_style),
                        Span::raw("  "),
                        Span::styled(
                            value_label,
                            fg_style(if focused {
                                theme.ui_text.color()
                            } else {
                                theme.tool_output.color()
                            })
                            .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(hint, fg_style(theme.ui_muted.color())),
                    ])],
                    field_idx: idx,
                    is_text_input: false,
                    input_col_offset: 0,
                    text_len_to_cursor: 0,
                });
            }
            FormFieldInput::MultiSelect { checked, cursor } => {
                let ElicitationFieldKind::MultiSelect { options, .. } = &field.kind else {
                    continue;
                };
                let hint = if focused {
                    "  (j/k=move, Space=toggle)"
                } else {
                    ""
                };
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(vec![
                        Span::styled(format!("{prefix}{}{req_mark} ", field.title), title_style),
                        Span::styled(badge, badge_style),
                        Span::styled(hint, fg_style(theme.ui_muted.color())),
                    ])],
                    field_idx: idx,
                    is_text_input: false,
                    input_col_offset: 0,
                    text_len_to_cursor: 0,
                });
                for (opt_idx, opt) in options.iter().enumerate() {
                    let is_checked = checked.get(opt_idx).copied().unwrap_or(false);
                    let is_cur = focused && opt_idx == *cursor;
                    let mark = if is_checked { "[x]" } else { "[ ]" };
                    let opt_style = if is_cur {
                        fg_style(theme.modal_selected_fg.color())
                            .bg(theme.modal_permission.color())
                            .add_modifier(Modifier::BOLD)
                    } else if is_checked {
                        fg_style(theme.status_ok.color())
                    } else {
                        fg_style(theme.ui_text.color())
                    };
                    rows.push(ElicitationFormRow {
                        lines: vec![Line::from(vec![
                            Span::raw("    "),
                            Span::styled(format!("{mark} {}", opt.label), opt_style),
                        ])],
                        field_idx: idx,
                        is_text_input: false,
                        input_col_offset: 0,
                        text_len_to_cursor: 0,
                    });
                }
            }
        }

        if let Some(desc) = &field.description {
            for line in wrap_plain_lines(desc, wrap_w.saturating_sub(4).max(1)) {
                rows.push(ElicitationFormRow {
                    lines: vec![Line::from(Span::styled(
                        format!("    {line}"),
                        fg_style(theme.ui_muted.color()),
                    ))],
                    field_idx: idx,
                    is_text_input: false,
                    input_col_offset: 0,
                    text_len_to_cursor: 0,
                });
            }
        }
        rows.push(ElicitationFormRow {
            lines: vec![Line::default()],
            field_idx: idx,
            is_text_input: false,
            input_col_offset: 0,
            text_len_to_cursor: 0,
        });
    }
    rows
}

fn render_elicitation_form_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &ElicitationModalState,
    form: &ElicitationFormState,
) -> (Option<(u16, u16)>, usize) {
    let theme = &app.theme;
    let accent = theme.modal_permission.color();
    let popup = popup_rect(app, (80, 78), area);
    let queued = app.pending_acp_elicitation_count();
    let title = if queued > 0 {
        format!(
            " Elicitation Form (1/{}) (Tab=next, Ctrl+S=accept, Esc=cancel) ",
            queued + 1
        )
    } else {
        " Elicitation Form (Tab=next, Ctrl+S=accept, Esc=cancel) ".to_string()
    };
    let inner = render_panel(frame, popup, theme, &title, accent);
    if inner.width == 0 || inner.height == 0 {
        return (None, state.scroll);
    }
    let wrap_w = inner.width.saturating_sub(1).max(1) as usize;
    let mut header_lines = Vec::new();
    if let Some(tc_id) = &state.req.tool_call_id {
        header_lines.push(Line::from(Span::styled(
            format!("Tool call: {tc_id}"),
            fg_style(theme.ui_muted.color()),
        )));
    }
    for line in wrap_plain_lines(&state.req.message, wrap_w) {
        header_lines.push(Line::from(Span::styled(
            line,
            fg_style(theme.ui_text.color()),
        )));
    }
    header_lines.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        fg_style(theme.ui_divider.color()),
    )));

    let err_h = u16::from(state.error.is_some());
    let footer_h = if inner.height >= 4 { 2u16 } else { 1u16 };
    let max_hdr = inner.height.saturating_sub(footer_h + err_h + 1).max(1);
    let hdr_h = (header_lines.len() as u16).min(max_hdr);

    let [header_area, field_area, err_area, footer_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(hdr_h),
            Constraint::Min(1),
            Constraint::Length(err_h),
            Constraint::Length(footer_h),
        ])
        .areas(inner);

    frame.render_widget(Paragraph::new(header_lines), header_area);

    let fields = match &state.req.mode {
        ElicitationMode::Form { fields } => fields.as_slice(),
        ElicitationMode::Url { .. } => &[],
    };
    let mut cursor_pos = None;
    let mut clamped_scroll = 0usize;
    if fields.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "(No fields requested; choose Accept, Decline, or Cancel.)",
                fg_style(theme.ui_muted.color()),
            ))),
            field_area,
        );
    } else {
        let rows = build_elicitation_form_rows(fields, form, wrap_w, theme);
        let mut flat_lines = Vec::new();
        let mut focused_range: Option<(usize, usize)> = None;
        let mut cursor_line_info: Option<(usize, usize, usize)> = None;
        for row in rows {
            let start = flat_lines.len();
            if row.is_text_input {
                cursor_line_info = Some((start, row.input_col_offset, row.text_len_to_cursor));
            }
            for line in row.lines {
                flat_lines.push(line);
            }
            let end = flat_lines.len();
            if FormFocus::Field(row.field_idx) == form.focus {
                focused_range = Some(match focused_range {
                    Some((prev_s, _)) => (prev_s, end),
                    None => (start, end),
                });
            }
        }
        let view_h = field_area.height as usize;
        let max_scroll = flat_lines.len().saturating_sub(view_h);
        let cur_scroll = state.scroll.min(max_scroll);
        let scroll = if let Some((fs, fe)) = focused_range {
            if fs < cur_scroll {
                fs.min(max_scroll)
            } else if fe > cur_scroll.saturating_add(view_h) {
                fe.saturating_sub(view_h).min(max_scroll)
            } else {
                cur_scroll
            }
        } else {
            cur_scroll
        };
        clamped_scroll = scroll;
        let has_scrollbar = flat_lines.len() > view_h && field_area.width > 12;
        let text_area = if has_scrollbar {
            Rect {
                width: field_area.width - 1,
                ..field_area
            }
        } else {
            field_area
        };
        frame.render_widget(
            Paragraph::new(flat_lines).scroll((scroll_u16(scroll), 0)),
            text_area,
        );
        if has_scrollbar {
            let mut sb_state = ScrollbarState::new(max_scroll).position(scroll);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                field_area,
                &mut sb_state,
            );
        }
        if let Some((line_idx, col_off, rel_cur)) = cursor_line_info
            && line_idx >= scroll
            && line_idx < scroll + view_h
            && text_area.width > 0
        {
            let cur_x = text_area.x
                + (col_off + rel_cur).min(text_area.width.saturating_sub(1) as usize) as u16;
            let cur_y = text_area.y + (line_idx - scroll) as u16;
            cursor_pos = Some((cur_x, cur_y));
        }
    }

    if let Some(err) = &state.error {
        let clean = truncate_graphemes_to_width(&sanitize_single_line(err), inner.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                clean,
                fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
            ))),
            err_area,
        );
    }

    let focused_action = match form.focus {
        FormFocus::Action(a) => Some(a),
        FormFocus::Field(_) => None,
    };
    render_elicitation_action_bar(frame, footer_area, focused_action, theme);
    (cursor_pos, clamped_scroll)
}

fn render_elicitation_url_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &ElicitationModalState,
    url_state: &ElicitationUrlState,
) -> usize {
    let theme = &app.theme;
    let accent = theme.modal_permission.color();
    let popup = popup_rect(app, (80, 58), area);
    let queued = app.pending_acp_elicitation_count();
    let title = if queued > 0 {
        format!(
            " Elicitation URL (1/{}) (c=copy, h/l=select, Enter=confirm, Esc=cancel) ",
            queued + 1
        )
    } else {
        " Elicitation URL (c=copy, h/l=select, Enter=confirm, Esc=cancel) ".to_string()
    };
    let inner = render_panel(frame, popup, theme, &title, accent);
    if inner.width == 0 || inner.height == 0 {
        return state.scroll;
    }
    let wrap_w = inner.width.saturating_sub(1).max(1) as usize;
    let footer_h = if inner.height >= 4 { 2u16 } else { 1u16 };
    let [body_area, footer_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(footer_h)])
        .areas(inner);

    let mut lines = vec![Line::from(Span::styled(
        "Agent requests an external URL. Verify the host before opening:",
        fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD),
    ))];
    if let Some(tc_id) = &state.req.tool_call_id {
        lines.push(Line::from(Span::styled(
            format!("Tool call: {tc_id}"),
            fg_style(theme.ui_muted.color()),
        )));
    }
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("Host: ", fg_style(theme.ui_muted.color())),
        Span::styled(
            url_state.host_display.clone(),
            fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD),
        ),
    ]));
    for line in wrap_plain_lines(
        &format!("URL: {}", sanitize_single_line(&url_state.url)),
        wrap_w,
    ) {
        lines.push(Line::from(Span::styled(
            line,
            fg_style(theme.status_running.color())
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )));
    }
    lines.push(Line::default());
    for line in wrap_plain_lines(&state.req.message, wrap_w) {
        lines.push(Line::from(Span::styled(
            line,
            fg_style(theme.ui_text.color()),
        )));
    }
    if url_state.copied {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "Copied URL to clipboard.",
            fg_style(theme.status_ok.color()),
        )));
    }
    if url_state.completed {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "External action completed (reported by agent).",
            fg_style(theme.status_ok.color()).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::default());
    for line in wrap_plain_lines(
        "Press 'c' to copy URL, open it in your browser, then choose Accept / Decline / Cancel.",
        wrap_w,
    ) {
        lines.push(Line::from(Span::styled(
            line,
            fg_style(theme.ui_muted.color()),
        )));
    }

    let view_h = body_area.height as usize;
    let has_scrollbar = lines.len() > view_h && body_area.width > 12;
    let max_scroll = lines.len().saturating_sub(view_h);
    let clamped = state.scroll.min(max_scroll);
    let text_area = if has_scrollbar {
        Rect {
            width: body_area.width - 1,
            ..body_area
        }
    } else {
        body_area
    };
    frame.render_widget(
        Paragraph::new(lines).scroll((scroll_u16(clamped), 0)),
        text_area,
    );
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            body_area,
            &mut sb_state,
        );
    }
    render_elicitation_action_bar(frame, footer_area, Some(url_state.selected_action), theme);
    clamped
}

fn render_plan_viewer_modal(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    selected_plan: usize,
    scroll: usize,
) -> usize {
    let theme = &app.theme;
    let accent = theme.chat_plan_gutter.color();
    let popup = popup_rect(app, (84, 80), area);
    let controls = if app.plans.is_empty() {
        "Esc/Enter/q=close"
    } else if app.plans.len() > 1 {
        "Tab/h/l/1-9=switch, y=copy, j/k/PgUp/PgDn=scroll, Esc/Enter/q=close"
    } else {
        DEFAULT_TEXT_VIEWER_CONTROLS
    };
    let panel_title = format!(" Plans ({controls}) ");
    let inner = render_panel(frame, popup, theme, &panel_title, accent);
    if inner.width == 0 || inner.height == 0 {
        return scroll;
    }
    let Some(plan) = app
        .plans
        .get(selected_plan.min(app.plans.len().saturating_sub(1)))
    else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No plans recorded in this session.",
                fg_style(theme.ui_muted.color()),
            ))),
            inner,
        );
        return scroll;
    };

    let selected_idx = selected_plan.min(app.plans.len() - 1);
    let inner_w = inner.width as usize;
    let wrap_w = if inner.width > 12 {
        inner_w - 1
    } else {
        inner_w
    };
    let mut header_lines: Vec<Line<'static>> = Vec::new();
    if app.plans.len() > 1 {
        let mut tab_spans: Vec<Span<'static>> = Vec::new();
        for (i, p) in app.plans.iter().enumerate() {
            if i > 0 {
                tab_spans.push(Span::raw("  "));
            }
            let badge = if p.completed {
                " [completed]".to_string()
            } else if let Some((done, total)) = p.progress_counts() {
                format!(" [{done}/{total}]")
            } else {
                String::new()
            };
            let label = format!(" [{}] {}{} ", i + 1, p.display_title(), badge);
            let style = if i == selected_idx {
                fg_style(theme.modal_selected_fg.color())
                    .bg(accent)
                    .add_modifier(Modifier::BOLD)
            } else if p.completed {
                fg_style(theme.ui_muted.color())
            } else {
                fg_style(accent)
            };
            tab_spans.push(Span::styled(label, style));
        }
        header_lines.push(Line::from(tab_spans));
    }

    let (status_label, status_color) = if plan.completed {
        ("completed", theme.status_ok.color())
    } else {
        ("active", theme.status_running.color())
    };
    let mut meta_spans = vec![
        Span::styled(
            format!("ID: {}  ", plan.plan_id),
            fg_style(theme.ui_muted.color()),
        ),
        Span::styled("Status: ", fg_style(theme.ui_muted.color())),
        Span::styled(
            status_label,
            fg_style(status_color).add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some((done, total)) = plan.progress_counts() {
        meta_spans.push(Span::styled(
            format!("  Progress: {done}/{total}"),
            fg_style(theme.ui_muted.color()),
        ));
    }
    if let PlanContent::Markdown { path: Some(p), .. } = &plan.content {
        meta_spans.push(Span::styled(
            format!("  Path: {p}"),
            fg_style(theme.ui_muted.color()),
        ));
    }
    header_lines.push(Line::from(meta_spans));
    header_lines.push(Line::from(Span::styled(
        "─".repeat(wrap_w),
        fg_style(theme.ui_divider.color()),
    )));

    let mut body_lines: Vec<Line<'static>> = Vec::new();
    match &plan.content {
        PlanContent::Items { entries } => {
            for entry in entries {
                let (mark, mark_color) = plan_status_mark(entry.status.as_deref(), theme);
                let prio_tag = plan_priority_tag(entry.priority, theme);
                let prefix_w = mark.len() + 1 + prio_tag.as_ref().map_or(0, |(t, _)| t.len());
                let entry_wrap_w = wrap_w.saturating_sub(prefix_w).max(8);
                let wrapped = wrap_plain_lines(&entry.content, entry_wrap_w);
                if wrapped.is_empty() {
                    let mut spans = vec![Span::styled(format!("{mark} "), fg_style(mark_color))];
                    if let Some((tag, c)) = prio_tag {
                        spans.push(Span::styled(tag, fg_style(c)));
                    }
                    body_lines.push(Line::from(spans));
                } else {
                    for (idx, line_text) in wrapped.into_iter().enumerate() {
                        if idx == 0 {
                            let mut spans =
                                vec![Span::styled(format!("{mark} "), fg_style(mark_color))];
                            if let Some((ref tag, c)) = prio_tag {
                                spans.push(Span::styled(tag.clone(), fg_style(c)));
                            }
                            spans.push(Span::styled(
                                line_text,
                                fg_style(theme.chat_plan_text.color()),
                            ));
                            body_lines.push(Line::from(spans));
                        } else {
                            body_lines.push(Line::from(Span::styled(
                                format!("{}{line_text}", " ".repeat(prefix_w)),
                                fg_style(theme.chat_plan_text.color()),
                            )));
                        }
                    }
                }
            }
        }
        PlanContent::Markdown { content, .. } => {
            let md_w = wrap_w.max(8);
            let content_hash = crate::tui::transcript_cache::render_cache_hash(content);
            let hit = app.ui_caches.plan_viewer_md.as_ref().is_some_and(|c| {
                c.key_id == plan.plan_id
                    && c.content_hash == content_hash
                    && c.width == md_w
                    && c.theme == *theme
            });
            if !hit {
                let mut rendered = Vec::new();
                render_markdown_lines(content, md_w, theme, &mut rendered);
                app.ui_caches.plan_viewer_md =
                    Some(crate::tui::transcript_cache::CachedMarkdownLines {
                        key_id: plan.plan_id.clone(),
                        version: 0,
                        content_hash,
                        width: md_w,
                        theme: theme.clone(),
                        lines: rendered,
                    });
            }
            if let Some(cached) = app.ui_caches.plan_viewer_md.as_ref() {
                body_lines.extend(cached.lines.iter().cloned());
            }
        }
    }

    let header_h = header_lines.len().min(inner.height as usize);
    let header_area = Rect {
        height: header_h as u16,
        ..inner
    };
    frame.render_widget(Paragraph::new(header_lines), header_area);

    let body_area = Rect {
        y: inner.y.saturating_add(header_h as u16),
        height: inner.height.saturating_sub(header_h as u16),
        ..inner
    };
    if body_area.height == 0 {
        return scroll;
    }

    let has_scrollbar = body_lines.len() > body_area.height as usize && inner.width > 12;
    let max_scroll = body_lines.len().saturating_sub(body_area.height as usize);
    let clamped = scroll.min(max_scroll);
    let text_area = if has_scrollbar {
        Rect {
            width: body_area.width - 1,
            ..body_area
        }
    } else {
        body_area
    };
    frame.render_widget(
        Paragraph::new(body_lines).scroll((scroll_u16(clamped), 0)),
        text_area,
    );
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, body_area, &mut sb_state);
    }
    clamped
}

fn push_wrapped_kv(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    value: &str,
    wrap_w: usize,
    label_style: Style,
    value_style: Style,
) {
    let prefix = format!("  {label}: ");
    let prefix_w = prefix.chars().count();
    let avail = wrap_w.saturating_sub(prefix_w).max(8);
    let wrapped = wrap_plain_lines(value, avail);
    if wrapped.is_empty() {
        lines.push(Line::from(Span::styled(prefix, label_style)));
        return;
    }
    let indent = " ".repeat(prefix_w);
    for (idx, chunk) in wrapped.into_iter().enumerate() {
        let lead = if idx == 0 {
            prefix.as_str()
        } else {
            indent.as_str()
        };
        lines.push(Line::from(vec![
            Span::styled(lead.to_string(), label_style),
            Span::styled(chunk, value_style),
        ]));
    }
}

fn render_diff_viewer_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &mut crate::tui::app::DiffViewerState,
) {
    let theme = &app.theme;
    let accent = theme.diff_header.color();
    // Anchor directly above the divider row like every other devacp modal.
    let popup = popup_rect(app, (92, 74), area);
    let trunc_tag = if state.truncated { "[truncated] " } else { "" };
    let title = if state.files.is_empty() {
        format!(" Git Diff {trunc_tag}(r=refresh, Esc/q=close) ")
    } else {
        format!(
            " Git Diff {trunc_tag}(Tab/h/l=file, j/k/PgUp/PgDn=scroll, r=refresh, Esc/q=close) "
        )
    };
    let inner = render_panel(frame, popup, theme, &title, accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if let Some(err) = state.error.as_deref() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_chars(&sanitize_single_line(err), inner.width as usize),
                fg_style(theme.status_error.color()),
            ))),
            inner,
        );
        return;
    }

    if state.files.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Working tree has no tracked git diff.",
                fg_style(theme.ui_muted.color()),
            ))),
            inner,
        );
        return;
    }

    let sel_idx = state.selected_file.min(state.files.len() - 1);
    let Some(active_file) = state.files.get(sel_idx) else {
        return;
    };

    let diff_area = if inner.width >= 48 {
        let left_w = ((inner.width as u32 * 30) / 100).clamp(18, 34) as u16;
        let [list_area, sep_area, right_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(left_w),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .areas(inner);

        let list_h = list_area.height as usize;
        let list_scroll = sel_idx.saturating_sub(list_h.saturating_sub(1));
        let items: Vec<ListItem> = state
            .files
            .iter()
            .enumerate()
            .skip(list_scroll)
            .take(list_h)
            .map(|(idx, f)| {
                let is_sel = idx == sel_idx;
                let stats = format!(" +{}/-{}", f.additions, f.deletions);
                let avail_path = (list_area.width as usize).saturating_sub(stats.chars().count());
                let short_path = truncate_chars(&f.path, avail_path);
                if is_sel {
                    ListItem::new(Line::from(Span::styled(
                        format!("{short_path}{stats}"),
                        fg_style(theme.modal_selected_fg.color())
                            .bg(accent)
                            .add_modifier(Modifier::BOLD),
                    )))
                } else {
                    ListItem::new(Line::from(vec![
                        Span::styled(short_path, fg_style(theme.ui_text.color())),
                        Span::styled(
                            format!(" +{}", f.additions),
                            fg_style(theme.diff_added.color()),
                        ),
                        Span::styled("/", fg_style(theme.ui_muted.color())),
                        Span::styled(
                            format!("-{}", f.deletions),
                            fg_style(theme.diff_removed.color()),
                        ),
                    ]))
                }
            })
            .collect();
        frame.render_widget(List::new(items), list_area);

        let sep_lines: Vec<Line<'static>> = (0..sep_area.height)
            .map(|_| Line::from(Span::styled("│", fg_style(theme.ui_muted.color()))))
            .collect();
        frame.render_widget(Paragraph::new(sep_lines), sep_area);
        right_area
    } else {
        let [hdr_area, body_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .areas(inner);
        let hdr = format!(
            " [{}/{}] {} (+{}/-{})",
            sel_idx + 1,
            state.files.len(),
            active_file.path,
            active_file.additions,
            active_file.deletions
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_chars(&hdr, hdr_area.width as usize),
                fg_style(accent).add_modifier(Modifier::BOLD),
            ))),
            hdr_area,
        );
        body_area
    };

    let has_scrollbar = active_file.lines.len() > diff_area.height as usize && diff_area.width > 8;
    let text_area = if has_scrollbar {
        Rect {
            width: diff_area.width - 1,
            ..diff_area
        }
    } else {
        diff_area
    };
    let max_scroll = active_file
        .lines
        .len()
        .saturating_sub(text_area.height as usize);
    let clamped_scroll = state.scroll.min(max_scroll);
    state.scroll = clamped_scroll;

    let rendered: Vec<Line<'static>> = active_file
        .lines
        .iter()
        .skip(clamped_scroll)
        .take(text_area.height as usize)
        .map(|l| {
            let color = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("index ") {
                theme.diff_header.color()
            } else if l.starts_with("@@") {
                theme.diff_hunk.color()
            } else if l.starts_with('+') {
                theme.diff_added.color()
            } else if l.starts_with('-') {
                theme.diff_removed.color()
            } else {
                theme.diff_context.color()
            };
            let padded = format!(" {l}");
            Line::from(Span::styled(
                truncate_chars(&padded, text_area.width as usize),
                fg_style(color),
            ))
        })
        .collect();
    frame.render_widget(Paragraph::new(rendered), text_area);

    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped_scroll);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, diff_area, &mut sb_state);
    }
}

fn render_permissions_picker_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    rules: &[crate::tui::app::PermissionRuleEntry],
    selected: usize,
    notice: Option<&str>,
) {
    let theme = &app.theme;
    let accent = theme.modal_permission.color();
    // Anchor directly above the divider row like every other devacp modal.
    let popup = popup_rect(app, (76, 56), area);
    let title = if rules.is_empty() {
        " MCP Permissions (Esc/q=close) "
    } else {
        " MCP Permissions (j/k=nav, d=revoke, R=reset session, Esc/q=close) "
    };
    let inner = render_panel(frame, popup, theme, title, accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let (list_area, notice_area) = if notice.is_some() && inner.height > 1 {
        (
            Rect {
                height: inner.height - 1,
                ..inner
            },
            Some(Rect {
                y: inner.y + inner.height - 1,
                height: 1,
                ..inner
            }),
        )
    } else {
        (inner, None)
    };

    if rules.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No active MCP permission rules (all mutating tools and sandbox commands require approval).",
                fg_style(theme.ui_muted.color()),
            ))),
            list_area,
        );
    } else {
        let clamped_sel = selected.min(rules.len().saturating_sub(1));
        let list_h = list_area.height as usize;
        let scroll = clamped_sel.saturating_sub(list_h.saturating_sub(1));
        let max_w = list_area.width as usize;
        let items: Vec<ListItem> = rules
            .iter()
            .enumerate()
            .skip(scroll)
            .take(list_h)
            .map(|(idx, entry)| {
                let is_sel = idx == clamped_sel;
                let (tag, label, tag_color) = match entry {
                    crate::tui::app::PermissionRuleEntry::Configured { label } => {
                        ("[cfg]".to_string(), label.as_str(), theme.ui_muted.color())
                    }
                    crate::tui::app::PermissionRuleEntry::Session {
                        one_based_index,
                        label,
                    } => (
                        format!("[{one_based_index}]"),
                        label.as_str(),
                        theme.status_ok.color(),
                    ),
                };
                let line_text = format!(" {tag} {label}");
                let display = truncate_chars(&line_text, max_w);
                if is_sel {
                    ListItem::new(Line::from(Span::styled(
                        display,
                        fg_style(theme.modal_selected_fg.color())
                            .bg(accent)
                            .add_modifier(Modifier::BOLD),
                    )))
                } else {
                    let prefix = format!(" {tag} ");
                    let prefix_w = display_width(&prefix);
                    let rest = truncate_chars(label, max_w.saturating_sub(prefix_w));
                    ListItem::new(Line::from(vec![
                        Span::styled(prefix, fg_style(tag_color).add_modifier(Modifier::BOLD)),
                        Span::styled(rest, fg_style(theme.ui_text.color())),
                    ]))
                }
            })
            .collect();
        frame.render_widget(List::new(items), list_area);
    }

    if let (Some(msg), Some(n_area)) = (notice, notice_area) {
        let line = truncate_chars(&sanitize_single_line(msg), n_area.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                line,
                fg_style(theme.status_warning.color()),
            ))),
            n_area,
        );
    }
}

fn render_context_viewer_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    scroll: usize,
) -> usize {
    let theme = &app.theme;
    let accent = theme.status_bar_ctx.color();
    // Anchor directly above the divider row like every other devacp modal.
    let popup = popup_rect(app, (76, 62), area);
    let title = if app.agent_supports_quota {
        " Context Breakdown (r=refresh, j/k/PgUp/PgDn=scroll, Esc/Enter/q=close) "
    } else {
        " Context Breakdown (j/k/PgUp/PgDn=scroll, Esc/Enter/q=close) "
    };
    let inner = render_panel(frame, popup, theme, title, accent);
    if inner.width == 0 || inner.height == 0 {
        return scroll;
    }

    let wrap_w = if inner.width > 12 {
        (inner.width - 1) as usize
    } else {
        inner.width as usize
    };
    let section_style = fg_style(theme.ui_accent.color()).add_modifier(Modifier::BOLD);
    let label_style = fg_style(theme.ui_muted.color());
    let value_style = fg_style(theme.ui_text.color());

    let mut lines: Vec<Line<'static>> = Vec::new();

    // Session metadata
    lines.push(Line::from(Span::styled("Session", section_style)));
    let agent = if app.agent_name.is_empty() {
        app.agent_label.as_str()
    } else {
        app.agent_name.as_str()
    };
    let model = if app.current_model.is_empty() {
        "default-model"
    } else {
        app.current_model.as_str()
    };
    let mode = if app.current_mode.is_empty() {
        "default"
    } else {
        app.current_mode.as_str()
    };
    push_wrapped_kv(
        &mut lines,
        "Agent",
        &sanitize_single_line(agent),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Model",
        &sanitize_single_line(model),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Mode",
        &sanitize_single_line(mode),
        wrap_w,
        label_style,
        value_style,
    );
    if let Some(sb) = app.sandbox_name.as_deref() {
        push_wrapped_kv(
            &mut lines,
            "Sandbox",
            &sanitize_single_line(sb),
            wrap_w,
            label_style,
            value_style,
        );
    }

    // Context window usage
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("Context Usage", section_style)));
    if app.usage_size > 0 {
        let pct = (app.usage_used as f64 / app.usage_size as f64) * 100.0;
        let bar = crate::status_bar::format_ctx_bar(app.usage_used, app.usage_size);
        let usage_style = crate::status_bar::ctx_usage_style(pct, theme);
        let text = format!(
            "{} / {} ({pct:.1}%) {bar}",
            crate::status_bar::format_compact_tokens(app.usage_used),
            crate::status_bar::format_compact_tokens(app.usage_size)
        );
        push_wrapped_kv(
            &mut lines,
            "Window",
            &text,
            wrap_w,
            label_style,
            usage_style,
        );
    } else if app.usage_used > 0 {
        let text = format!(
            "{} tokens (window size unknown)",
            crate::status_bar::format_compact_tokens(app.usage_used)
        );
        push_wrapped_kv(
            &mut lines,
            "Window",
            &text,
            wrap_w,
            label_style,
            value_style,
        );
    } else {
        lines.push(Line::from(Span::styled(
            "  No token usage reported yet.",
            label_style,
        )));
    }
    if let Some(cost) = app
        .usage_cost
        .as_ref()
        .map(crate::acp::types::UsageCost::format_compact)
    {
        push_wrapped_kv(&mut lines, "Cost", &cost, wrap_w, label_style, value_style);
    }

    push_quota_section(&mut lines, app, wrap_w);

    // Transcript breakdown
    let mut user_inc = 0usize;
    let mut user_exc = 0usize;
    let mut user_chars = 0usize;
    let mut asst_inc = 0usize;
    let mut asst_exc = 0usize;
    let mut asst_chars = 0usize;
    let mut thoughts = 0usize;
    let mut tools = 0usize;
    for item in &app.items {
        match item {
            ChatItem::UserMessage { excluded, text, .. } => {
                if *excluded {
                    user_exc += 1;
                } else {
                    user_inc += 1;
                    user_chars += text.chars().count();
                }
            }
            ChatItem::AssistantMessage { excluded, text, .. } => {
                if *excluded {
                    asst_exc += 1;
                } else {
                    asst_inc += 1;
                    asst_chars += text.chars().count();
                }
            }
            ChatItem::ThoughtBlock { .. } => thoughts += 1,
            ChatItem::ToolCallBlock { .. } => tools += 1,
            ChatItem::SystemNotice(_) => {}
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Transcript Breakdown",
        section_style,
    )));
    push_wrapped_kv(
        &mut lines,
        "User",
        &format!("{user_inc} included ({user_chars} chars), {user_exc} excluded"),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Assistant",
        &format!("{asst_inc} included ({asst_chars} chars), {asst_exc} excluded"),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Thoughts",
        &thoughts.to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Tool calls",
        &tools.to_string(),
        wrap_w,
        label_style,
        value_style,
    );

    // Staged & active context
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Staged & Active Context",
        section_style,
    )));
    push_wrapped_kv(
        &mut lines,
        "Attachments",
        &app.pending_attachments.len().to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Queued prompts",
        &app.queued_prompts.len().to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Pasted chips",
        &app.pasted_chunks.len().to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Reference repos",
        &app.refs_count.to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Skills",
        &app.skills.len().to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Checkpoints",
        &app.checkpoint_count.to_string(),
        wrap_w,
        label_style,
        value_style,
    );
    push_wrapped_kv(
        &mut lines,
        "Active plans",
        &app.active_plan_count().to_string(),
        wrap_w,
        label_style,
        value_style,
    );

    let has_scrollbar = lines.len() > inner.height as usize && inner.width > 12;
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let clamped = scroll.min(max_scroll);
    let text_area = if has_scrollbar {
        Rect {
            width: inner.width - 1,
            ..inner
        }
    } else {
        inner
    };
    frame.render_widget(
        Paragraph::new(lines).scroll((scroll_u16(clamped), 0)),
        text_area,
    );
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(clamped);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        frame.render_stateful_widget(scrollbar, inner, &mut sb_state);
    }
    clamped
}

fn compact_quota_window(raw: &str) -> String {
    let clean = sanitize_single_line(raw);
    let trimmed = clean.trim();
    match trimmed.to_ascii_uppercase().as_str() {
        "PT5H" => "5h".to_string(),
        "PT1H" => "1h".to_string(),
        "PT30M" => "30m".to_string(),
        "P1D" => "1d".to_string(),
        "P7D" => "7d".to_string(),
        "P30D" => "30d".to_string(),
        "P1M" => "1mo".to_string(),
        _ => trimmed.to_string(),
    }
}

fn format_quota_amount(value: f64, currency: Option<&str>, unit: Option<&str>) -> String {
    if let Some(cur) = currency.filter(|c| !c.trim().is_empty()) {
        return format_currency_amount(value, cur);
    }
    if unit.is_some_and(|u| u.eq_ignore_ascii_case("tokens")) && value < 1e15 {
        return crate::status_bar::format_compact_tokens(value.round().max(0.0) as u64);
    }
    if value.fract() == 0.0 && value < 1e15 {
        format!("{}", value as u64)
    } else {
        format!("{value:.2}")
    }
}

fn quota_status_style(status: Option<&str>, pct: Option<f64>, theme: &Theme) -> Style {
    let lower = status.map(|s| s.trim().to_ascii_lowercase());
    if matches!(
        lower.as_deref(),
        Some("exceeded" | "rejected" | "blocked" | "exhausted")
    ) {
        return fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD);
    }
    if matches!(lower.as_deref(), Some("warning" | "allowed_warning")) {
        return fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD);
    }
    if let Some(p) = pct {
        return crate::status_bar::ctx_usage_style(p, theme);
    }
    fg_style(theme.ui_text.color())
}

fn display_quota_unit(currency: Option<&str>, unit: Option<&str>) -> Option<String> {
    if currency.is_some_and(|c| !c.trim().is_empty()) {
        return None;
    }
    let u = unit?.trim();
    (!u.is_empty() && !u.eq_ignore_ascii_case("tokens")).then(|| sanitize_single_line(u))
}

fn format_quota_meter_value(meter: &QuotaMeter) -> (String, Option<f64>) {
    let pct = meter.effective_used_percent();
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = pct {
        parts.push(format!("{p:.0}% {}", crate::status_bar::format_pct_bar(p)));
    }
    let cur = meter.currency.as_deref();
    let unit = meter.unit.as_deref();
    let suffix_unit = display_quota_unit(cur, unit);
    if let (Some(used), Some(limit)) = (meter.used, meter.limit) {
        let mut amt = format!(
            "{} / {}",
            format_quota_amount(used, cur, unit),
            format_quota_amount(limit, cur, unit)
        );
        if let Some(ref u) = suffix_unit {
            amt.push(' ');
            amt.push_str(u);
        }
        parts.push(amt);
    } else if let Some(rem) = meter.remaining {
        let label = if cur.is_some() {
            format!("{} balance", format_quota_amount(rem, cur, unit))
        } else if let Some(ref u) = suffix_unit {
            format!("{} {u} left", format_quota_amount(rem, cur, unit))
        } else {
            format!("{} left", format_quota_amount(rem, cur, unit))
        };
        parts.push(label);
    } else if let Some(used) = meter.used {
        let mut amt = format!("{} used", format_quota_amount(used, cur, unit));
        if let Some(ref u) = suffix_unit {
            amt.push(' ');
            amt.push_str(u);
        }
        parts.push(amt);
    }
    if let Some(win) = meter.window.as_deref().filter(|w| !w.trim().is_empty()) {
        parts.push(format!("({})", compact_quota_window(win)));
    }
    if let Some(st) = meter.status.as_deref().map(str::trim).filter(|s| {
        !s.is_empty() && !s.eq_ignore_ascii_case("ok") && !s.eq_ignore_ascii_case("allowed")
    }) {
        parts.push(format!("[{}]", sanitize_single_line(st)));
    }
    if let Some(reset) = meter.resets_at.as_deref().filter(|r| !r.trim().is_empty()) {
        parts.push(format!("resets {}", sanitize_single_line(reset)));
    }
    if parts.is_empty() {
        parts.push("no data".to_string());
    }
    (parts.join(" "), pct)
}

fn rate_limit_label(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "five_hour" => "5-hour limit".to_string(),
        "seven_day" => "Weekly limit".to_string(),
        "seven_day_opus" => "Weekly Opus".to_string(),
        "seven_day_sonnet" => "Weekly Sonnet".to_string(),
        "overage" => "Overage".to_string(),
        _ => sanitize_single_line(kind),
    }
}

fn format_rate_limit_value(info: &RateLimitInfo) -> (String, Option<f64>) {
    let pct = info.utilization.map(|u| (u * 100.0).clamp(0.0, 100.0));
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = pct {
        parts.push(format!("{p:.0}% {}", crate::status_bar::format_pct_bar(p)));
    }
    if let Some(st) = info
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(sanitize_single_line(st));
    }
    if let Some(reset) = info.resets_at.as_deref().filter(|r| !r.trim().is_empty()) {
        parts.push(format!("resets {}", sanitize_single_line(reset)));
    }
    if info.using_overage == Some(true) {
        parts.push("(overage active)".to_string());
    } else if let Some(ov) = info
        .overage_status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("(overage: {})", sanitize_single_line(ov)));
    }
    if parts.is_empty() {
        parts.push("reported".to_string());
    }
    (parts.join(" "), pct)
}

fn push_quota_section(lines: &mut Vec<Line<'static>>, app: &AppState, wrap_w: usize) {
    let theme = &app.theme;
    let section_style = fg_style(theme.ui_accent.color()).add_modifier(Modifier::BOLD);
    let label_style = fg_style(theme.ui_muted.color());
    let value_style = fg_style(theme.ui_text.color());
    let header = if app.quota_loading {
        "Account Quotas & Limits (refreshing...)"
    } else {
        "Account Quotas & Limits"
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(header, section_style)));

    let mut has_content = false;

    if let Some(ex) = app.quota_exceeded.as_ref() {
        has_content = true;
        let mut detail = vec!["Quota exceeded".to_string()];
        if let Some(pool) = ex.pool_id.as_deref().filter(|s| !s.trim().is_empty()) {
            detail.push(format!("pool={}", sanitize_single_line(pool)));
        }
        if let Some(meter) = ex.meter_id.as_deref().filter(|s| !s.trim().is_empty()) {
            detail.push(format!("meter={}", sanitize_single_line(meter)));
        }
        if let Some(reset) = ex.resets_at.as_deref().filter(|s| !s.trim().is_empty()) {
            detail.push(format!("resets {}", sanitize_single_line(reset)));
        }
        if !ex.message.trim().is_empty() {
            detail.push(format!("- {}", sanitize_single_line(&ex.message)));
        }
        push_wrapped_kv(
            lines,
            "Status",
            &detail.join(" "),
            wrap_w,
            label_style,
            fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
        );
    }

    let has_pools = app
        .quota_snapshot
        .as_ref()
        .is_some_and(|s| !s.pools.is_empty());
    if let Some(snap) = app.quota_snapshot.as_ref().filter(|s| !s.pools.is_empty()) {
        has_content = true;
        for pool in &snap.pools {
            let pool_title = if pool.label.trim().is_empty() {
                pool.id.as_str()
            } else {
                pool.label.as_str()
            };
            lines.push(Line::from(Span::styled(
                format!("  {}", sanitize_single_line(pool_title)),
                value_style.add_modifier(Modifier::BOLD),
            )));
            for meter in &pool.meters {
                let m_label = if meter.label.trim().is_empty() {
                    meter.id.as_str()
                } else {
                    meter.label.as_str()
                };
                let (text, pct) = format_quota_meter_value(meter);
                let style = quota_status_style(meter.status.as_deref(), pct, theme);
                push_wrapped_kv(
                    lines,
                    &sanitize_single_line(m_label),
                    &text,
                    wrap_w,
                    label_style,
                    style,
                );
            }
        }
    }

    if !app.rate_limits.is_empty() {
        has_content = true;
        for rl in &app.rate_limits {
            let label = rate_limit_label(&rl.kind);
            let (text, pct) = format_rate_limit_value(rl);
            let style = quota_status_style(rl.status.as_deref(), pct, theme);
            push_wrapped_kv(lines, &label, &text, wrap_w, label_style, style);
        }
    }

    if let Some(notice) = app.quota_notice.as_ref() {
        has_content = true;
        let style = match notice.severity {
            NoticeSeverity::Warning => fg_style(theme.status_warning.color()),
            NoticeSeverity::Error => fg_style(theme.status_error.color()),
            NoticeSeverity::Info | NoticeSeverity::Other => value_style,
        };
        push_wrapped_kv(
            lines,
            "Notice",
            &sanitize_single_line(&notice.summary),
            wrap_w,
            label_style,
            style,
        );
    }

    if let Some(err) = app.quota_error.as_deref() {
        has_content = true;
        push_wrapped_kv(
            lines,
            "Refresh",
            &format!("failed: {}", sanitize_single_line(err)),
            wrap_w,
            label_style,
            fg_style(theme.status_warning.color()),
        );
    }

    if !has_content {
        let msg = if app.quota_loading {
            "  Fetching quota status from agent..."
        } else if app.agent_supports_quota {
            "  No quota pools reported (press r to refresh)."
        } else {
            "  Not exposed via ACP by this agent."
        };
        lines.push(Line::from(Span::styled(msg, label_style)));
    }

    if app.agent_advertises_usage_command() && !has_pools {
        lines.push(Line::from(Span::styled(
            "  Tip: run /usage in chat to inspect agent quota.",
            label_style,
        )));
    }
}

fn char_col_width(ch: char) -> usize {
    let mut buf = [0u8; 4];
    display_width(ch.encode_utf8(&mut buf))
}

struct HelpCellRenderSpec<'a> {
    orig_chars: &'a [char],
    wrapped_lines: &'a [(String, usize, usize)],
    skip_top: usize,
    take_len: usize,
    matches: &'a [(usize, usize)],
    base_style: Style,
    match_style: Style,
    marker_color: Option<Color>,
}

/// Build a multi-line help table cell with a one-column leading spacer (or `▶`
/// on the first line of the active search match) and inline match highlights.
/// With `column_spacing(0)` that leading column separates columns.
fn build_help_cell_text(spec: HelpCellRenderSpec<'_>) -> Text<'static> {
    let mut lines = Vec::with_capacity(spec.take_len);
    let end = spec
        .skip_top
        .saturating_add(spec.take_len)
        .min(spec.wrapped_lines.len());
    for (rel_idx, entry) in spec
        .wrapped_lines
        .get(spec.skip_top..end)
        .unwrap_or(&[])
        .iter()
        .enumerate()
    {
        let mut spans = Vec::new();
        if let Some(color) = spec.marker_color
            && spec.skip_top == 0
            && rel_idx == 0
        {
            spans.push(Span::styled(
                "▶",
                fg_style(color).add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::raw(" "));
        }
        append_highlighted_char_slice(
            &mut spans,
            spec.orig_chars,
            entry.1..entry.2,
            spec.matches,
            spec.base_style,
            spec.match_style,
        );
        lines.push(Line::from(spans));
    }
    Text::from(lines)
}

fn render_rewind_picker_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &crate::tui::app::RewindModalState,
) {
    let theme = &app.theme;
    let accent = theme.modal_permission.color();
    let popup = popup_rect(app, (76, 68), area);
    if state.options.is_empty() {
        let inner = render_panel(
            frame,
            popup,
            theme,
            " Checkpoint Rewind (Esc/Enter/q=close) ",
            accent,
        );
        frame.render_widget(
            Paragraph::new("No agent checkpoints recorded in this session yet.")
                .style(fg_style(theme.ui_muted.color())),
            inner,
        );
        return;
    }

    let inner = render_panel(frame, popup, theme, " Checkpoint Rewind ", accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let error_rows = u16::from(state.error.is_some());
    let [list_area, files_area, action_area, footer_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length((state.options.len() as u16).clamp(2, 8)),
            Constraint::Min(3),
            Constraint::Length(2u16.saturating_add(error_rows)),
            Constraint::Length(1),
        ])
        .areas(inner);

    let scroll = state
        .selected
        .saturating_sub(list_area.height.saturating_sub(1) as usize);
    let list_items: Vec<ListItem> = state
        .options
        .iter()
        .enumerate()
        .skip(scroll)
        .take(list_area.height as usize)
        .map(|(i, opt)| {
            let is_sel = i == state.selected;
            let prefix = if is_sel { "▶ " } else { "  " };
            let ts = format_unix_datetime(opt.created_ts);
            let label = truncate_chars(
                &opt.label,
                list_area.width.saturating_sub(42).max(12) as usize,
            );
            let line = format!(
                "{prefix}#{}  {ts}  {label}  (~{} mod, -{} new)",
                opt.checkpoint_id,
                opt.modified_files.len(),
                opt.added_files.len()
            );
            let style = if is_sel {
                fg_style(theme.modal_selected_fg.color())
                    .bg(accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color())
            };
            ListItem::new(line).style(style)
        })
        .collect();
    frame.render_widget(List::new(list_items), list_area);

    let mut file_lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        "Affected files:",
        fg_style(theme.ui_muted.color()).add_modifier(Modifier::BOLD),
    ))];
    if let Some(opt) = state.options.get(state.selected) {
        if opt.modified_files.is_empty() && opt.added_files.is_empty() {
            file_lines.push(Line::from(Span::styled(
                "  No working-tree changes since this checkpoint.",
                fg_style(theme.ui_muted.color()),
            )));
        } else {
            for p in &opt.modified_files {
                file_lines.push(Line::from(Span::styled(
                    format!("  ~ {p}"),
                    fg_style(theme.diff_hunk.color()),
                )));
            }
            for p in &opt.added_files {
                file_lines.push(Line::from(Span::styled(
                    format!("  - {p} (remove new file)"),
                    fg_style(theme.diff_removed.color()),
                )));
            }
        }
    }
    frame.render_widget(Paragraph::new(file_lines), files_area);

    let files_only_mark = if state.action == crate::tui::app::RewindAction::FilesOnly {
        "*"
    } else {
        " "
    };
    let both_mark = if state.action == crate::tui::app::RewindAction::FilesAndTruncateChat {
        "*"
    } else {
        " "
    };
    let mut action_lines = vec![
        Line::from(vec![
            Span::styled(
                format!("[{files_only_mark}] 1: Restore files only"),
                fg_style(
                    if state.action == crate::tui::app::RewindAction::FilesOnly {
                        theme.ui_text.color()
                    } else {
                        theme.ui_muted.color()
                    },
                ),
            ),
            Span::raw("    "),
            Span::styled(
                format!("[{both_mark}] 2: Restore files + exclude later turns"),
                fg_style(
                    if state.action == crate::tui::app::RewindAction::FilesAndTruncateChat {
                        theme.ui_text.color()
                    } else {
                        theme.ui_muted.color()
                    },
                ),
            ),
        ]),
        Line::from(Span::styled(
            format!(
                "[f] Force overwrite external edits: {}",
                if state.force { "on" } else { "off" }
            ),
            fg_style(if state.force {
                theme.status_warning.color()
            } else {
                theme.ui_muted.color()
            }),
        )),
    ];
    if let Some(err) = state.error.as_deref() {
        action_lines.push(Line::from(Span::styled(
            truncate_chars(&sanitize_single_line(err), action_area.width as usize),
            fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
        )));
    }
    frame.render_widget(Paragraph::new(action_lines), action_area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_chars(
                "Up/Down:select  Tab/1/2:mode  f:force  Enter:rewind  Esc:cancel",
                footer_area.width as usize,
            ),
            fg_style(theme.ui_muted.color()),
        ))),
        footer_area,
    );
}

fn render_help_modal(frame: &mut Frame, area: Rect, app: &mut AppState) -> Option<(u16, u16)> {
    // Full-screen help: cover the whole screen to present the complete
    // keybinding reference.
    let popup = area;
    let help_color = app.theme.modal_help.color();
    use crate::rc::commands::CommandId as cmd;

    let (active_ctx, sections) = app.build_help_sections();
    let help_key = app
        .keymap
        .primary_key_for(active_ctx, cmd::Help)
        .unwrap_or_else(|| "Enter".to_string());
    let cancel_key = app
        .keymap
        .primary_key_for(active_ctx, cmd::Cancel)
        .unwrap_or_else(|| "Esc".to_string());
    let has_active_query = app.help_search.has_active_query();
    let title = if app.help_search.editing {
        " devacp Keybindings & Help (Enter=apply, Up/Down=match, Esc=clear) ".to_string()
    } else if has_active_query {
        " devacp Keybindings & Help (n/N=match, /=search, Esc=clear, q=close) ".to_string()
    } else {
        format!(" devacp Keybindings & Help (/=search, {help_key} / {cancel_key} / q to close) ")
    };
    let inner = render_panel(frame, popup, &app.theme, &title, help_color);

    let bar_visible = app.help_search.is_bar_visible();
    let (content_area, divider_area, search_area) = if bar_visible {
        if inner.height >= 4 {
            let [content, div, search] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .areas(inner);
            (content, Some(div), Some(search))
        } else if inner.height >= 2 {
            let [content, search] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .areas(inner);
            (content, None, Some(search))
        } else if inner.height == 1 {
            (Rect::default(), None, Some(inner))
        } else {
            (Rect::default(), None, None)
        }
    } else {
        (inner, None, None)
    };

    use crate::tui::transcript_cache::{CachedHelpModal, WrappedHelpRow, WrappedHelpSection};

    let needle_query = app.help_search.query().to_string();
    let sections_hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for section in &sections {
            section.title.hash(&mut hasher);
            for (k, d) in &section.rows {
                k.hash(&mut hasher);
                d.hash(&mut hasher);
            }
        }
        hasher.finish()
    };
    let help_hit = app.ui_caches.help_modal.as_ref().is_some_and(|c| {
        c.ctx == active_ctx
            && c.width == content_area.width
            && c.query == needle_query
            && c.sections_hash == sections_hash
    });
    if !help_hit {
        let needle_folded = fold_search_needle(&needle_query);
        let mut next_match_index = 0usize;
        let mut sections_wrapped: Vec<WrappedHelpSection> = Vec::with_capacity(sections.len());
        for section in &sections {
            let title_chars: Vec<char> = section.title.chars().collect();
            let title_matches = find_case_insensitive_matches(&title_chars, &needle_folded);
            let title_match_index = if title_matches.is_empty() {
                None
            } else {
                let idx = next_match_index;
                next_match_index += 1;
                Some(idx)
            };
            let key_col_width = section
                .rows
                .iter()
                .map(|(key, _)| display_width(key))
                .max()
                .unwrap_or(0)
                .min(content_area.width.saturating_sub(12) as usize);
            let desc_col_width = content_area
                .width
                .saturating_sub(key_col_width as u16 + 4)
                .max(8) as usize;
            let wrapped_rows: Vec<WrappedHelpRow> = section
                .rows
                .iter()
                .map(|(key, desc)| {
                    let key_chars: Vec<char> = key.chars().collect();
                    let desc_chars: Vec<char> = desc.chars().collect();
                    let key_matches = find_case_insensitive_matches(&key_chars, &needle_folded);
                    let desc_matches = find_case_insensitive_matches(&desc_chars, &needle_folded);
                    let match_index = if key_matches.is_empty() && desc_matches.is_empty() {
                        None
                    } else {
                        let idx = next_match_index;
                        next_match_index += 1;
                        Some(idx)
                    };
                    WrappedHelpRow {
                        key_chars,
                        desc_chars,
                        key_lines: wrap_plain_lines_indexed(key, key_col_width.max(8)),
                        desc_lines: wrap_plain_lines_indexed(desc, desc_col_width),
                        key_matches,
                        desc_matches,
                        match_index,
                    }
                })
                .collect();
            let rendered_key_col = wrapped_rows
                .iter()
                .flat_map(|row| row.key_lines.iter())
                .map(|(line, _, _)| display_width(line))
                .max()
                .unwrap_or(0)
                .min(content_area.width.saturating_sub(12) as usize);
            sections_wrapped.push(WrappedHelpSection {
                title_chars,
                title_matches,
                title_match_index,
                key_col_width: rendered_key_col,
                rows: wrapped_rows,
            });
        }
        app.ui_caches.help_modal = Some(CachedHelpModal {
            ctx: active_ctx,
            width: content_area.width,
            query: needle_query,
            sections_hash,
            sections: sections_wrapped,
            total_matches: next_match_index,
        });
    }
    let cached_help = app.ui_caches.help_modal.as_ref()?;
    let sections_wrapped = &cached_help.sections;
    let total_matches = cached_help.total_matches;
    app.help_search.total_matches = total_matches;
    let active_match = if total_matches == 0 {
        app.help_search.current_match = 0;
        None
    } else {
        app.help_search.current_match = app.help_search.current_match.min(total_matches - 1);
        Some(app.help_search.current_match)
    };

    if content_area.height > 0 {
        let mut total_lines = 0usize;
        let mut active_match_range: Option<(usize, usize)> = None;
        for (idx, section) in sections_wrapped.iter().enumerate() {
            if idx > 0 {
                total_lines = total_lines.saturating_add(1);
            }
            let title_y = total_lines;
            if active_match.is_some() && section.title_match_index == active_match {
                active_match_range = Some((title_y, title_y.saturating_add(1)));
            }
            total_lines = total_lines.saturating_add(1);
            for row in &section.rows {
                let row_h = row.key_lines.len().max(row.desc_lines.len()).max(1);
                if active_match.is_some() && row.match_index == active_match {
                    active_match_range = Some((total_lines, total_lines.saturating_add(row_h)));
                }
                total_lines = total_lines.saturating_add(row_h);
            }
        }

        let view_h = content_area.height as usize;
        // Clamp the scroll offset to the rendered content height so the
        // End key (usize::MAX sentinel) lands on the last line.
        let max_scroll = total_lines.saturating_sub(view_h);
        if app.help_search.scroll_to_match {
            if let Some((m_start, m_end)) = active_match_range {
                let cur = app.help_scroll.offset.min(max_scroll);
                if m_start < cur || m_end > cur.saturating_add(view_h) {
                    app.help_scroll.offset = m_start.saturating_sub(view_h / 3).min(max_scroll);
                }
            }
            app.help_search.scroll_to_match = false;
        }
        let scroll_y = app.help_scroll.offset.min(max_scroll);
        app.help_scroll.offset = scroll_y;
        let view_end = scroll_y.saturating_add(view_h);

        // Reserve the rightmost column for the scrollbar when content overflows.
        let has_scrollbar = max_scroll > 0 && content_area.width > 3;
        let content_width = if has_scrollbar {
            content_area.width.saturating_sub(1)
        } else {
            content_area.width
        };

        let match_style = Style::default()
            .fg(app.theme.ui_search_match_fg.color())
            .bg(app.theme.ui_search_match.color())
            .add_modifier(Modifier::BOLD);
        let active_match_style = match_style.add_modifier(Modifier::UNDERLINED);
        let title_base_style = fg_style(help_color).add_modifier(Modifier::BOLD);

        // Render each section sequentially in document coordinates (`doc_y`),
        // clipping against `[scroll_y, view_end)` so scrolling moves across
        // sections as one continuous document.
        let mut doc_y = 0usize;
        for (idx, section) in sections_wrapped.iter().enumerate() {
            if idx > 0 {
                doc_y += 1;
            }

            if doc_y >= scroll_y && doc_y < view_end {
                let title_rect = Rect {
                    x: content_area.x,
                    y: content_area.y + (doc_y - scroll_y) as u16,
                    width: content_width,
                    height: 1,
                };
                let is_active_title =
                    active_match.is_some() && section.title_match_index == active_match;
                let mut spans = Vec::new();
                if is_active_title {
                    spans.push(Span::styled("▶ ", title_base_style));
                }
                append_highlighted_char_slice(
                    &mut spans,
                    &section.title_chars,
                    0..section.title_chars.len(),
                    &section.title_matches,
                    title_base_style,
                    if is_active_title {
                        active_match_style
                    } else {
                        match_style
                    },
                );
                frame.render_widget(Paragraph::new(Line::from(spans)), title_rect);
            }
            doc_y += 1;

            let mut table_start_y: Option<u16> = None;
            let mut table_height = 0u16;
            let mut table_rows: Vec<Row> = Vec::new();
            for row in &section.rows {
                let full_h = row.key_lines.len().max(row.desc_lines.len()).max(1);
                let row_start = doc_y;
                let row_end = doc_y + full_h;
                doc_y = row_end;

                let vis_start = row_start.max(scroll_y);
                let vis_end = row_end.min(view_end);
                if vis_start >= vis_end {
                    continue;
                }

                if table_start_y.is_none() {
                    table_start_y = Some(content_area.y + (vis_start - scroll_y) as u16);
                }
                let skip_top = vis_start - row_start;
                let take_len = vis_end - vis_start;
                let is_active_row = active_match.is_some() && row.match_index == active_match;
                let row_match_style = if is_active_row {
                    active_match_style
                } else {
                    match_style
                };
                let key_cell = build_help_cell_text(HelpCellRenderSpec {
                    orig_chars: &row.key_chars,
                    wrapped_lines: &row.key_lines,
                    skip_top,
                    take_len,
                    matches: &row.key_matches,
                    base_style: Style::default(),
                    match_style: row_match_style,
                    marker_color: is_active_row.then_some(help_color),
                });
                let desc_cell = build_help_cell_text(HelpCellRenderSpec {
                    orig_chars: &row.desc_chars,
                    wrapped_lines: &row.desc_lines,
                    skip_top,
                    take_len,
                    matches: &row.desc_matches,
                    base_style: Style::default(),
                    match_style: row_match_style,
                    marker_color: None,
                });
                let vis_h = take_len as u16;
                table_height += vis_h;
                table_rows.push(
                    Row::new(vec![Cell::from(key_cell), Cell::from(desc_cell)]).height(vis_h),
                );
            }

            if let Some(start_y) = table_start_y {
                let table_rect = Rect {
                    x: content_area.x,
                    y: start_y,
                    width: content_width,
                    height: table_height,
                };
                let table = Table::new(
                    table_rows,
                    [
                        Constraint::Length(section.key_col_width as u16 + 1),
                        Constraint::Min(0),
                    ],
                )
                .column_spacing(0);
                frame.render_widget(table, table_rect);
            }
        }

        if has_scrollbar {
            let mut sb_state = ScrollbarState::new(max_scroll).position(scroll_y);
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
            frame.render_stateful_widget(scrollbar, content_area, &mut sb_state);
        }
    }

    if let Some(div) = divider_area {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "─".repeat(div.width as usize),
                fg_style(app.theme.ui_divider.color()),
            ))),
            div,
        );
    }

    search_area.and_then(|bar| render_help_search_bar(frame, bar, app, total_matches))
}

fn render_help_search_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    total_matches: usize,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let theme = &app.theme;
    let help_color = theme.modal_help.color();
    let badge = if app.help_search.has_active_query() {
        if total_matches == 0 {
            Some((" no matches ".to_string(), theme.status_warning.color()))
        } else {
            Some((
                format!(" {}/{} ", app.help_search.current_match + 1, total_matches),
                help_color,
            ))
        }
    } else {
        None
    };

    let badge_w = badge
        .as_ref()
        .map(|(text, _)| display_width(text) as u16)
        .unwrap_or(0);
    let (query_area, badge_area) = if let Some(ref b) = badge
        && area.width > badge_w.saturating_add(4)
    {
        let [q_area, b_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(1), Constraint::Length(badge_w)])
            .areas(area);
        (q_area, Some((b_area, b)))
    } else {
        (area, None)
    };

    let bg = theme.modal_bg.color();
    let prefix = Span::styled("/", fg_style(help_color).add_modifier(Modifier::BOLD));
    let text_w = query_area.width.saturating_sub(1) as usize;

    let cursor = if text_w == 0 {
        frame.render_widget(
            Paragraph::new(Line::from(prefix)).style(Style::default().bg(bg)),
            query_area,
        );
        None
    } else if app.help_search.editing && app.help_search.input.text.is_empty() {
        let placeholder = truncate_chars("search help...", text_w);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                prefix,
                Span::styled(placeholder, fg_style(theme.ui_muted.color())),
            ]))
            .style(Style::default().bg(bg)),
            query_area,
        );
        Some((query_area.x.saturating_add(1), query_area.y))
    } else {
        let chars: Vec<char> = app.help_search.input.text.chars().collect();
        let cursor_idx = app.help_search.input.cursor_chars.min(chars.len());
        let mut start_idx = 0usize;
        let mut prefix_w = 0usize;
        for (i, ch) in chars.iter().enumerate().take(cursor_idx) {
            prefix_w += char_col_width(*ch);
            while prefix_w >= text_w && start_idx <= i {
                if let Some(sc) = chars.get(start_idx) {
                    prefix_w = prefix_w.saturating_sub(char_col_width(*sc));
                }
                start_idx += 1;
            }
        }
        let mut visible = String::new();
        let mut vis_w = 0usize;
        for ch in chars.iter().skip(start_idx) {
            let cw = char_col_width(*ch);
            if vis_w + cw > text_w && !visible.is_empty() {
                break;
            }
            visible.push(*ch);
            vis_w += cw;
        }
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                prefix,
                Span::styled(visible, fg_style(theme.ui_text.color())),
            ]))
            .style(Style::default().bg(bg)),
            query_area,
        );
        if app.help_search.editing {
            let cursor_col: usize = chars
                .iter()
                .skip(start_idx)
                .take(cursor_idx.saturating_sub(start_idx))
                .map(|ch| char_col_width(*ch))
                .sum();
            let cx = query_area
                .x
                .saturating_add(1)
                .saturating_add((cursor_col as u16).min(text_w.saturating_sub(1) as u16));
            Some((cx, query_area.y))
        } else {
            None
        }
    };

    if let Some((b_area, (badge_text, badge_color))) = badge_area {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                badge_text.clone(),
                fg_style(*badge_color).add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(bg)),
            b_area,
        );
    }

    cursor
}

fn render_memory_editor(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ed: &MemoryEditorState,
) -> Option<(u16, u16)> {
    let theme = &app.theme;
    // Full-width placement anchored above the divider row, matching every
    // other popup-style dialog (see `popup_rect`).
    let popup = popup_rect(app, (78, 82), area);

    let action = if ed.original_key.is_some() {
        "Edit"
    } else {
        "New"
    };
    let ext_key = app
        .keymap
        .primary_key_for(
            crate::keybindings::BindContext::Chat,
            crate::rc::commands::CommandId::ExternalEditor,
        )
        .unwrap_or_else(|| "Ctrl+x Ctrl+e".to_string());
    let title = format!(
        " {action} Memory — {} (Tab=field, Ctrl+S=save, {ext_key}=editor, Esc=cancel) ",
        sanitize_single_line(&ed.repo_name)
    );
    let inner = render_panel(frame, popup, theme, &title, theme.modal_model.color());
    if inner.width < 12 || inner.height < 6 {
        return None;
    }

    let err_h = u16::from(ed.error.is_some());
    let [
        key_area,
        title_area,
        tags_area,
        hdr_area,
        content_area,
        err_area,
    ] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(err_h),
        ])
        .areas(inner);

    let mut cursor_pos: Option<(u16, u16)> = None;
    let fields = [
        (
            key_area,
            "Key:   ",
            &ed.key,
            MemoryEditorField::Key,
            "e.g. build-quirks",
        ),
        (
            title_area,
            "Title: ",
            &ed.title,
            MemoryEditorField::Title,
            "short summary",
        ),
        (
            tags_area,
            "Tags:  ",
            &ed.tags,
            MemoryEditorField::Tags,
            "comma-separated",
        ),
    ];
    for (row_area, label, buf, field_id, placeholder) in fields {
        if let Some(pos) = render_editor_field_row(
            frame,
            row_area,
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
        fg_style(theme.ui_divider.color())
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("{hdr_prefix}{}", "─".repeat(sep_len)),
            hdr_style,
        ))),
        hdr_area,
    );
    let visible_height = content_area.height.max(1) as usize;
    let full_width = content_area.width.max(1) as usize;
    let initial_layout = wrap_editor_text(&ed.content.text, full_width);
    let has_scrollbar = initial_layout.lines.len() > visible_height && content_area.width > 2;
    let layout = if has_scrollbar {
        wrap_editor_text(
            &ed.content.text,
            content_area.width.saturating_sub(1).max(1) as usize,
        )
    } else {
        initial_layout
    };
    let text_area = if has_scrollbar {
        Rect {
            width: content_area.width.saturating_sub(1),
            ..content_area
        }
    } else {
        content_area
    };
    let (cx, cy) = layout.cursor_pos(ed.content.cursor_chars);
    let max_scroll = layout.lines.len().saturating_sub(visible_height);
    let scroll_y = cy
        .saturating_sub(visible_height.saturating_sub(1))
        .min(max_scroll);

    if ed.content.text.is_empty() && ed.focus != MemoryEditorField::Content {
        frame.render_widget(
            Paragraph::new("(Markdown note content)").style(fg_style(theme.ui_muted.color())),
            text_area,
        );
    } else {
        let content_style = fg_style(theme.ui_text.color());
        let visible_lines: Vec<Line<'_>> = layout
            .lines
            .iter()
            .skip(scroll_y)
            .take(visible_height)
            .map(|l| {
                Line::from(Span::styled(
                    render_editor_line_text(&l.text),
                    content_style,
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(visible_lines), text_area);
    }
    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(max_scroll).position(scroll_y);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            content_area,
            &mut sb_state,
        );
    }
    if ed.focus == MemoryEditorField::Content
        && text_area.width > 0
        && text_area.height > 0
        && cy >= scroll_y
        && cy < scroll_y + visible_height
    {
        let cur_x = text_area.x + (cx as u16).min(text_area.width.saturating_sub(1));
        let cur_y = text_area.y + (cy - scroll_y) as u16;
        cursor_pos = Some((cur_x, cur_y));
    }

    if let Some(ref err) = ed.error {
        let clean = truncate_chars(&sanitize_single_line(err), inner.width as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                clean,
                fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
            ))),
            err_area,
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
    let [label_area, val_area] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(label_w), Constraint::Min(1)])
        .areas(area);

    let label_style = if focused {
        fg_style(theme.modal_mode.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.ui_muted.color())
    };
    frame.render_widget(Paragraph::new(label).style(label_style), label_area);

    let val_w = val_area.width.max(1) as usize;
    let before_cursor: String = buf.text.chars().take(buf.cursor_chars).collect();
    let cursor_w = unicode_width::UnicodeWidthStr::width(before_cursor.as_str());
    let scroll_x = cursor_w.saturating_sub(val_w.saturating_sub(1));

    if buf.text.is_empty() && !focused {
        frame.render_widget(
            Paragraph::new(placeholder).style(fg_style(theme.ui_muted.color())),
            val_area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(buf.text.as_str())
                .style(fg_style(theme.ui_text.color()))
                .scroll((0, scroll_u16(scroll_x))),
            val_area,
        );
    }

    if focused && val_area.width > 0 {
        let cur_x = val_area.x
            + (cursor_w.saturating_sub(scroll_x) as u16).min(val_area.width.saturating_sub(1));
        Some((cur_x, val_area.y))
    } else {
        None
    }
}

/// Shared geometry for every popup-style dialog (pickers, permission and
/// elicitation modals, memory viewer/editor, auth, build and plan dialogs).
/// All views stack the same bottom bands:
/// content | divider(1) | input/minibuffer(>=1) | status bar(1).
/// The popup spans the full screen width with its bottom edge anchored
/// directly above the divider row (command-palette style), so the divider
/// stays visible between the popup and the input band. `size_pct.1` drives
/// the relative height; `size_pct.0` is only used by the centered fallback
/// for terminals too small to fit a popup above the divider.
fn popup_rect(app: &AppState, size_pct: (u16, u16), area: Rect) -> Rect {
    let input_height = if app.view == AppView::Chat {
        app.input_viewport.height.max(1)
    } else {
        app.minibuffer
            .as_ref()
            .map(|mb| {
                measure_input_box(
                    area.width,
                    area.height,
                    &mb.buf.text,
                    minibuffer_prefix(mb.kind),
                )
                .height
            })
            .unwrap_or(1)
    };
    // Rows available for the popup: everything above the divider row, which
    // sits between the input band and the status bar.
    let available = area.height.saturating_sub(2).saturating_sub(input_height);
    if available == 0 {
        return centered_rect(size_pct.0, size_pct.1, area);
    }
    let height = ((area.height as u32 * size_pct.1 as u32 / 100) as u16)
        .min(available)
        .max(1);
    Rect {
        x: area.x,
        y: area.y + available - height,
        width: area.width,
        height,
    }
}

struct PickerSpec<'a> {
    popup_rect: Rect,
    title: &'a str,
    accent: Color,
    selected: usize,
    /// Whether `/` filter mode is active; when true a small overlay window in
    /// the bottom-right corner shows the live query.
    filter_active: bool,
    filter_query: &'a str,
    /// Muted message rendered when the picker has no rows to display.
    empty_message: &'a str,
}

fn render_picker_empty(frame: &mut Frame, inner: Rect, spec: &PickerSpec<'_>, theme: &Theme) {
    let msg = if spec.filter_active && !spec.filter_query.is_empty() {
        "No matching items."
    } else {
        spec.empty_message
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            msg,
            fg_style(theme.ui_muted.color()),
        ))),
        inner,
    );
}

/// Render the picker's filter overlay: a small one-line window anchored to the
/// bottom-right corner of the picker panel, drawn on top of it. It is shown as
/// soon as `/` activates filter mode (even with an empty query) so the user
/// always gets feedback that keystrokes go to the filter instead of shortcuts.
fn render_filter_overlay(frame: &mut Frame, popup: Rect, spec: PickerSpec<'_>, theme: &Theme) {
    if !spec.filter_active || popup.width < 6 || popup.height < 2 {
        return;
    }
    // Warning marker column first, then the filter text.
    let text = format!(" Filter: {}", spec.filter_query);
    // One border column on each side plus the text and the marker column.
    let width = (text.chars().count() as u16 + 3).min(popup.width);
    let height = 1.min(popup.height);
    let overlay = Rect {
        x: popup.right().saturating_sub(width),
        y: popup.bottom().saturating_sub(height),
        width,
        height,
    };
    frame.render_widget(Clear, overlay);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ", Style::default().bg(theme.status_warning.color())),
            Span::styled(
                truncate_chars(&text, width.saturating_sub(1) as usize),
                fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(theme.modal_bg.color())),
        overlay,
    );
}

fn render_picker_modal(frame: &mut Frame, spec: PickerSpec<'_>, rows: Vec<String>, theme: &Theme) {
    let popup = spec.popup_rect;
    let inner = render_panel(frame, popup, theme, spec.title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if rows.is_empty() {
        render_picker_empty(frame, inner, &spec, theme);
        render_filter_overlay(frame, popup, spec, theme);
        return;
    }
    let scroll = spec
        .selected
        .saturating_sub(inner.height.saturating_sub(1) as usize);
    let visible: Vec<ListItem> = rows
        .into_iter()
        .skip(scroll)
        .take(inner.height as usize)
        .enumerate()
        .map(|(relative, row)| {
            let item = ListItem::new(Line::from(row));
            if relative + scroll == spec.selected {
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
    render_filter_overlay(frame, popup, spec, theme);
}

struct TaggedPickerRow<'a> {
    name: &'a str,
    active: bool,
    tag: &'a str,
    badge: Option<(&'a str, Color)>,
    detail: &'a str,
}

/// Render a table-backed picker whose rows carry a leading active-marker column
/// (`*`), a right-aligned name, an optional middle tag column (agent runtime,
/// sandbox driver, or distinct model id), an optional colored badge column
/// (agent availability or sandbox platform), and a left-aligned description
/// column.
fn render_tagged_picker_table(
    frame: &mut Frame,
    spec: PickerSpec<'_>,
    filter: &PickerFilter,
    items: &[TaggedPickerRow<'_>],
    theme: &Theme,
) {
    let popup = spec.popup_rect;
    // Content width inside the panel: two columns are consumed by the
    // accent bar and its spacer (see `render_panel`).
    let inner_width = popup.width.saturating_sub(2) as usize;
    let raw_name = items
        .iter()
        .map(|item| UnicodeWidthStr::width(item.name))
        .max()
        .unwrap_or(0);
    let raw_tag = items
        .iter()
        .map(|item| UnicodeWidthStr::width(item.tag))
        .max()
        .unwrap_or(0);
    let raw_badge = items
        .iter()
        .filter_map(|item| item.badge.map(|(s, _)| UnicodeWidthStr::width(s)))
        .max()
        .unwrap_or(0);
    let has_detail = items.iter().any(|item| !item.detail.is_empty());
    let detail_reserve = if has_detail { 10 } else { 0 };
    let sep_overhead = 2 + usize::from(raw_tag > 0) + usize::from(raw_badge > 0);
    let budget = inner_width.saturating_sub(sep_overhead + detail_reserve);
    let (name_col, tag_col, badge_col) = if raw_name + raw_tag + raw_badge <= budget {
        (raw_name, raw_tag, raw_badge)
    } else {
        let badge_col = if raw_badge > 0 {
            raw_badge.min(budget.min((budget / 4).max(1)))
        } else {
            0
        };
        let rem = budget.saturating_sub(badge_col);
        let (name_col, tag_col) = if raw_tag == 0 {
            (raw_name.min(rem), 0)
        } else if raw_name + raw_tag <= rem {
            (raw_name, raw_tag)
        } else {
            let name_col = raw_name.min(rem / 2).max(rem.saturating_sub(raw_tag));
            let tag_col = raw_tag.min(rem.saturating_sub(name_col));
            (name_col, tag_col)
        };
        (name_col, tag_col, badge_col)
    };

    fn fit_cell(s: &str, max_w: usize) -> std::borrow::Cow<'_, str> {
        if UnicodeWidthStr::width(s) > max_w {
            std::borrow::Cow::Owned(truncate_chars(s, max_w))
        } else {
            std::borrow::Cow::Borrowed(s)
        }
    }

    let inner = render_panel(frame, popup, theme, spec.title, spec.accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if filter.matches.is_empty() {
        render_picker_empty(frame, inner, &spec, theme);
        render_filter_overlay(frame, popup, spec, theme);
        return;
    }
    let scroll = spec
        .selected
        .saturating_sub(inner.height.saturating_sub(1) as usize);
    let rows: Vec<Row> = filter
        .matches
        .iter()
        .enumerate()
        .skip(scroll)
        .take(inner.height as usize)
        .filter_map(|(vis_i, &orig_i)| {
            let item = items.get(orig_i)?;
            // Cell styles are applied over the row style during rendering, so
            // the selected row must use the selection foreground for its cells
            // to stay readable on the accent background.
            let is_sel = vis_i == filter.selected;
            let name_style = if is_sel {
                fg_style(theme.modal_selected_fg.color())
                    .bg(spec.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD)
            };
            let tag_style = if is_sel {
                fg_style(theme.modal_selected_fg.color()).bg(spec.accent)
            } else {
                fg_style(spec.accent)
            };
            let desc_style = if is_sel {
                fg_style(theme.modal_selected_fg.color()).bg(spec.accent)
            } else {
                fg_style(theme.ui_muted.color())
            };
            let mark_style = if is_sel {
                fg_style(theme.modal_selected_fg.color())
                    .bg(spec.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                fg_style(spec.accent).add_modifier(Modifier::BOLD)
            };
            let mark = if item.active { "* " } else { "  " };
            let display_name = fit_cell(item.name, name_col);
            // The active marker occupies its own fixed-width first column so it
            // stays left-aligned; the name cell is right-aligned beside it, and
            // the left-aligned tag/badge/detail cells carry a leading space as
            // the one-space column separator.
            let name_line = Line::from(display_name.into_owned()).alignment(Alignment::Right);
            let mut cells = vec![
                Cell::from(mark).style(mark_style),
                Cell::from(name_line).style(name_style),
            ];
            if tag_col > 0 {
                let display_tag = fit_cell(item.tag, tag_col);
                cells.push(Cell::from(format!(" {display_tag}")).style(tag_style));
            }
            if badge_col > 0 {
                let (label, color) = item.badge.unwrap_or(("", theme.ui_muted.color()));
                let badge_style = if is_sel {
                    fg_style(theme.modal_selected_fg.color()).bg(spec.accent)
                } else {
                    fg_style(color)
                };
                let display_badge = fit_cell(label, badge_col);
                cells.push(Cell::from(format!(" {display_badge}")).style(badge_style));
            }
            // Always emit the trailing detail cell so the selection background
            // fills to the right edge even when no row carries a description.
            cells.push(Cell::from(format!(" {}", item.detail)).style(desc_style));
            let row = Row::new(cells);
            Some(if is_sel {
                row.style(fg_style(theme.modal_selected_fg.color()).bg(spec.accent))
            } else {
                row
            })
        })
        .collect();

    let mut widths = vec![Constraint::Length(2), Constraint::Length(name_col as u16)];
    if tag_col > 0 {
        widths.push(Constraint::Length(tag_col as u16 + 1));
    }
    if badge_col > 0 {
        widths.push(Constraint::Length(badge_col as u16 + 1));
    }
    widths.push(Constraint::Min(0));
    let table = Table::new(rows, widths).column_spacing(0);
    frame.render_widget(table, inner);
    render_filter_overlay(frame, popup, spec, theme);
}

fn render_agent_build_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &mut crate::tui::app::AgentBuildModalState,
) {
    use crate::tui::app::AgentBuildPhase;

    let theme = &app.theme;
    let popup = popup_rect(app, (82, 74), area);
    let action_label = if state.upgrade { "Upgrade" } else { "Build" };
    let (title, accent) = match &state.phase {
        AgentBuildPhase::Confirm => (
            format!(
                " {action_label} Agent Container: {} (Enter=start, Esc=cancel) ",
                state.preset_name
            ),
            theme.modal_mode.color(),
        ),
        AgentBuildPhase::Building => (
            format!(
                " {action_label}ing {}... (Esc/Ctrl+C=cancel, j/k=scroll) ",
                state.preset_name
            ),
            theme.status_running.color(),
        ),
        AgentBuildPhase::Failed(_) => (
            format!(
                " Build Failed: {} (r=retry, Esc/q=back) ",
                state.preset_name
            ),
            theme.status_error.color(),
        ),
    };
    let inner = render_panel(frame, popup, theme, &title, accent);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'_>> = vec![
        Line::from(vec![
            Span::styled("Image:         ", fg_style(theme.ui_muted.color())),
            Span::styled(
                state.image.clone(),
                fg_style(theme.ui_text.color()).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("Containerfile: ", fg_style(theme.ui_muted.color())),
            Span::styled(
                state.containerfile_source.clone(),
                fg_style(theme.ui_text.color()),
            ),
        ]),
        Line::from(vec![
            Span::styled("Build log:     ", fg_style(theme.ui_muted.color())),
            Span::styled(
                state.log_path.display().to_string(),
                fg_style(theme.ui_muted.color()),
            ),
        ]),
        Line::from(""),
    ];

    match &state.phase {
        AgentBuildPhase::Confirm => {
            lines.push(Line::from(Span::styled(
                if state.upgrade {
                    "This will run `podman build --pull=always --no-cache`, save the preset, and launch the agent."
                } else {
                    "This will run `podman build`, create agent dirs under $HOME, save the preset, and launch the agent."
                },
                fg_style(theme.ui_text.color()),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Press Enter to begin, or Esc to return to Agent Picker.",
                fg_style(accent).add_modifier(Modifier::BOLD),
            )));
        }
        AgentBuildPhase::Building => {
            let spin = spinner_frame(app.tick);
            lines.push(Line::from(Span::styled(
                format!("{spin} Running podman build..."),
                fg_style(theme.status_running.color()).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(""));
            for out in &state.output_lines {
                lines.push(Line::from(Span::styled(
                    out.clone(),
                    fg_style(theme.ui_muted.color()),
                )));
            }
        }
        AgentBuildPhase::Failed(err) => {
            lines.push(Line::from(Span::styled(
                format!("Error: {err}"),
                fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(""));
            for out in &state.output_lines {
                lines.push(Line::from(Span::styled(
                    out.clone(),
                    fg_style(theme.ui_muted.color()),
                )));
            }
        }
    }

    let total = lines.len();
    let visible_h = inner.height as usize;
    let max_scroll = total.saturating_sub(visible_h);
    let scroll = if matches!(state.phase, AgentBuildPhase::Building) && state.scroll == 0 {
        max_scroll
    } else {
        let clamped = state.scroll.min(max_scroll);
        state.scroll = clamped;
        clamped
    };
    let widget = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll_u16(scroll), 0));
    frame.render_widget(widget, inner);
}
