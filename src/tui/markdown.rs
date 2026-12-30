// SPDX-License-Identifier: GPL-2.0-or-later

use crate::status_bar::fg_style;
use crate::theme::Theme;
use crate::tui::syntax::{highlight_code_block_opt, style_for_token};
use crate::tui::text_width::{
    display_width, grapheme_width, is_whitespace_grapheme, wrap_plain_lines,
};
use crate::tui::ui::gutter_line;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Render GFM Markdown `text` into left-guttered terminal `Line`s wrapped to `width`.
pub(crate) fn render_markdown_lines(
    text: &str,
    width: usize,
    theme: &Theme,
    out: &mut Vec<Line<'static>>,
) {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(text, options);
    let mut r = MdRenderer::new(theme, width.max(10));
    r.process(text, parser);
    r.finish(out);
}

struct TableState {
    alignments: Vec<Alignment>,
    head: Vec<Vec<Vec<Span<'static>>>>,
    body: Vec<Vec<Vec<Span<'static>>>>,
    in_head: bool,
    current_row: Vec<Vec<Span<'static>>>,
    current_cell: Vec<Span<'static>>,
    in_cell: bool,
}

struct MdRenderer<'a> {
    theme: &'a Theme,
    gutter: Color,
    width: usize,
    lines: Vec<Line<'static>>,
    style_stack: Vec<Style>,
    pending_spans: Vec<Span<'static>>,
    need_blank_line: bool,
    in_code_block: bool,
    code_block_closed: bool,
    code_lang: Option<String>,
    code_buf: String,
    list_stack: Vec<Option<u64>>,
    pending_list_marker: Option<Span<'static>>,
    pending_task_prefix: Option<Span<'static>>,
    blockquote_depth: usize,
    link_stack: Vec<(String, String)>,
    table: Option<TableState>,
}

impl<'a> MdRenderer<'a> {
    fn new(theme: &'a Theme, width: usize) -> Self {
        let base_style = fg_style(theme.chat_agent_text.color());
        Self {
            theme,
            gutter: theme.chat_agent_gutter.color(),
            width,
            lines: Vec::new(),
            style_stack: vec![base_style],
            pending_spans: Vec::new(),
            need_blank_line: false,
            in_code_block: false,
            code_block_closed: true,
            code_lang: None,
            code_buf: String::new(),
            list_stack: Vec::new(),
            pending_list_marker: None,
            pending_task_prefix: None,
            blockquote_depth: 0,
            link_stack: Vec::new(),
            table: None,
        }
    }

    fn current_style(&self) -> Style {
        self.style_stack.last().copied().unwrap_or_default()
    }

    fn push_text_span(&mut self, content: String, style: Style) {
        if content.is_empty() {
            return;
        }
        if let Some(tbl) = self.table.as_mut()
            && tbl.in_cell
        {
            append_merged_span(&mut tbl.current_cell, Span::styled(content, style));
            return;
        }
        append_merged_span(&mut self.pending_spans, Span::styled(content, style));
    }

    fn ensure_block_sep(&mut self) {
        if self.need_blank_line && !self.lines.is_empty() {
            self.lines.push(gutter_line(Some(self.gutter), Vec::new()));
        }
        self.need_blank_line = false;
    }

    fn flush_pending_spans(&mut self) {
        let has_marker = self.pending_list_marker.is_some() || self.pending_task_prefix.is_some();
        if self.pending_spans.is_empty() && !has_marker {
            return;
        }

        let spans = std::mem::take(&mut self.pending_spans);
        let quote_prefix = if self.blockquote_depth > 0 {
            Some("▎ ".repeat(self.blockquote_depth))
        } else {
            None
        };
        let quote_w = quote_prefix
            .as_deref()
            .map(UnicodeWidthStr::width)
            .unwrap_or(0);

        let indent_levels = self.list_stack.len().saturating_sub(1);
        let base_list_indent = "  ".repeat(indent_levels);
        let base_list_w = UnicodeWidthStr::width(base_list_indent.as_str());

        let marker = self.pending_list_marker.take();
        let task = self.pending_task_prefix.take();
        let marker_w = marker
            .as_ref()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .unwrap_or(0)
            + task
                .as_ref()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .unwrap_or(0);
        let cont_indent_w = if has_marker {
            marker_w
        } else if !self.list_stack.is_empty() {
            2
        } else {
            0
        };

        let prefix_w = quote_w + base_list_w + cont_indent_w;
        let wrap_w = self.width.saturating_sub(prefix_w).max(8);

        let base_style = fg_style(self.theme.chat_agent_text.color());
        let wrapped = if spans.is_empty() {
            vec![Vec::new()]
        } else {
            wrap_styled_spans(&spans, wrap_w, base_style)
        };

        for (line_idx, mut line_spans) in wrapped.into_iter().enumerate() {
            let mut prefix_spans: Vec<Span<'static>> = Vec::new();
            if let Some(ref qp) = quote_prefix {
                prefix_spans.push(Span::styled(
                    qp.clone(),
                    fg_style(self.theme.markdown_fence.color()),
                ));
            }
            if !base_list_indent.is_empty() {
                prefix_spans.push(Span::raw(base_list_indent.clone()));
            }
            if line_idx == 0 && has_marker {
                if let Some(m) = marker.clone() {
                    prefix_spans.push(m);
                }
                if let Some(t) = task.clone() {
                    prefix_spans.push(t);
                }
            } else if cont_indent_w > 0 {
                prefix_spans.push(Span::raw(" ".repeat(cont_indent_w)));
            }
            prefix_spans.append(&mut line_spans);
            self.lines
                .push(gutter_line(Some(self.gutter), prefix_spans));
        }
    }

    fn process<'b>(&mut self, src: &str, parser: Parser<'b>) {
        for (event, range) in parser.into_offset_iter() {
            match event {
                Event::Start(tag) => self.on_start(tag, src, range),
                Event::End(tag_end) => self.on_end(tag_end),
                Event::Text(text) => {
                    if self.in_code_block {
                        self.code_buf.push_str(&text);
                    } else {
                        if let Some((_, label)) = self.link_stack.last_mut() {
                            label.push_str(&text);
                        }
                        self.push_text_span(text.into_string(), self.current_style());
                    }
                }
                Event::Code(code) => {
                    if let Some((_, label)) = self.link_stack.last_mut() {
                        label.push_str(&code);
                    }
                    let style = fg_style(self.theme.markdown_code.color());
                    self.push_text_span(code.into_string(), style);
                }
                Event::SoftBreak => {
                    if let Some((_, label)) = self.link_stack.last_mut() {
                        label.push(' ');
                    }
                    self.push_text_span(" ".to_string(), self.current_style());
                }
                Event::HardBreak => {
                    self.flush_pending_spans();
                }
                Event::Rule => {
                    self.flush_pending_spans();
                    self.ensure_block_sep();
                    self.lines.push(gutter_line(
                        Some(self.gutter),
                        vec![Span::styled(
                            "─".repeat(self.width),
                            fg_style(self.theme.markdown_fence.color()),
                        )],
                    ));
                    self.need_blank_line = true;
                }
                Event::Html(html) | Event::InlineHtml(html) => {
                    let clean = html.replace('\t', " ");
                    self.push_text_span(clean, fg_style(self.theme.markdown_muted.color()));
                }
                Event::TaskListMarker(checked) => {
                    let (label, color) = if checked {
                        ("[x] ", self.theme.markdown_check.color())
                    } else {
                        ("[ ] ", self.theme.markdown_muted.color())
                    };
                    self.pending_task_prefix = Some(Span::styled(
                        label,
                        fg_style(color).add_modifier(Modifier::BOLD),
                    ));
                }
                Event::FootnoteReference(name) => {
                    self.push_text_span(
                        format!("[^{name}]"),
                        fg_style(self.theme.markdown_muted.color()),
                    );
                }
                Event::InlineMath(math) | Event::DisplayMath(math) => {
                    self.push_text_span(
                        math.into_string(),
                        fg_style(self.theme.markdown_code.color()),
                    );
                }
            }
        }
    }

    fn on_start(&mut self, tag: Tag<'_>, src: &str, range: std::ops::Range<usize>) {
        match tag {
            Tag::Paragraph => {
                if self.list_stack.is_empty() && self.blockquote_depth == 0 {
                    self.ensure_block_sep();
                }
            }
            Tag::Heading { level, .. } => {
                self.flush_pending_spans();
                self.ensure_block_sep();
                let mut mods = Modifier::BOLD;
                if level == HeadingLevel::H1 {
                    mods |= Modifier::UNDERLINED;
                }
                self.style_stack
                    .push(fg_style(self.theme.markdown_heading.color()).add_modifier(mods));
            }
            Tag::BlockQuote(_) => {
                self.flush_pending_spans();
                if self.blockquote_depth == 0 {
                    self.ensure_block_sep();
                }
                self.blockquote_depth += 1;
                self.style_stack
                    .push(self.current_style().add_modifier(Modifier::ITALIC));
            }
            Tag::CodeBlock(kind) => {
                self.flush_pending_spans();
                self.ensure_block_sep();
                match kind {
                    CodeBlockKind::Fenced(lang) => {
                        self.code_block_closed = is_fenced_code_block_closed(src, range);
                        let trimmed = lang.trim();
                        self.code_lang = (!trimmed.is_empty()).then(|| trimmed.to_string());
                        let header = if trimmed.is_empty() {
                            "```".to_string()
                        } else {
                            format!("```{trimmed}")
                        };
                        self.lines.push(gutter_line(
                            Some(self.gutter),
                            vec![Span::styled(
                                header,
                                fg_style(self.theme.markdown_fence.color()),
                            )],
                        ));
                    }
                    CodeBlockKind::Indented => {
                        self.code_block_closed = true;
                        self.code_lang = None;
                    }
                }
                self.in_code_block = true;
                self.code_buf.clear();
            }
            Tag::List(start_num) => {
                self.flush_pending_spans();
                if self.list_stack.is_empty() {
                    self.ensure_block_sep();
                }
                self.list_stack.push(start_num);
            }
            Tag::Item => {
                let marker_str = match self.list_stack.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{n}. ");
                        *n += 1;
                        s
                    }
                    _ => match self.list_stack.len() {
                        0 | 1 => "• ".to_string(),
                        2 => "◦ ".to_string(),
                        _ => "▪ ".to_string(),
                    },
                };
                self.pending_list_marker = Some(Span::styled(
                    marker_str,
                    fg_style(self.theme.markdown_heading.color()).add_modifier(Modifier::BOLD),
                ));
                self.pending_task_prefix = None;
            }
            Tag::Emphasis => {
                self.style_stack
                    .push(self.current_style().add_modifier(Modifier::ITALIC));
            }
            Tag::Strong => {
                self.style_stack
                    .push(self.current_style().add_modifier(Modifier::BOLD));
            }
            Tag::Strikethrough => {
                self.style_stack
                    .push(self.current_style().add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { dest_url, .. } => {
                self.link_stack
                    .push((dest_url.into_string(), String::new()));
                self.style_stack.push(
                    fg_style(self.theme.markdown_link.color()).add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Image { dest_url, .. } => {
                self.link_stack
                    .push((dest_url.into_string(), String::new()));
                self.style_stack
                    .push(fg_style(self.theme.markdown_link.color()));
            }
            Tag::Table(alignments) => {
                self.flush_pending_spans();
                self.ensure_block_sep();
                self.table = Some(TableState {
                    alignments,
                    head: Vec::new(),
                    body: Vec::new(),
                    in_head: false,
                    current_row: Vec::new(),
                    current_cell: Vec::new(),
                    in_cell: false,
                });
            }
            Tag::TableHead => {
                if let Some(tbl) = self.table.as_mut() {
                    tbl.in_head = true;
                    tbl.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(tbl) = self.table.as_mut() {
                    tbl.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(tbl) = self.table.as_mut() {
                    tbl.in_cell = true;
                    tbl.current_cell.clear();
                    if tbl.in_head {
                        self.style_stack.push(
                            fg_style(self.theme.markdown_heading.color())
                                .add_modifier(Modifier::BOLD),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn on_end(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => {
                self.flush_pending_spans();
                if self.list_stack.is_empty() && self.blockquote_depth == 0 {
                    self.need_blank_line = true;
                }
            }
            TagEnd::Heading(_) => {
                self.flush_pending_spans();
                self.pop_style();
                self.need_blank_line = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_pending_spans();
                self.pop_style();
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                if self.blockquote_depth == 0 {
                    self.need_blank_line = true;
                }
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                let lang = self.code_lang.take();
                let code_text = std::mem::take(&mut self.code_buf);
                let trimmed_eof = code_text.strip_suffix('\n').unwrap_or(&code_text);
                let code_w = self.width.saturating_sub(2).max(8);
                let pipe_span = Span::styled("│ ", fg_style(self.theme.markdown_fence.color()));

                if let Some(ref lang_str) = lang
                    && let Some(highlighted) =
                        highlight_code_block_opt(lang_str, trimmed_eof, self.code_block_closed)
                {
                    for line_tokens in highlighted.iter() {
                        let styled: Vec<(String, Style)> = line_tokens
                            .iter()
                            .map(|(txt, kind)| (txt.clone(), style_for_token(*kind, self.theme)))
                            .collect();
                        for wrapped in wrap_styled_code_line(&styled, code_w) {
                            let mut spans = Vec::with_capacity(1 + wrapped.len());
                            spans.push(pipe_span.clone());
                            spans.extend(wrapped);
                            self.lines.push(gutter_line(Some(self.gutter), spans));
                        }
                    }
                } else {
                    let style = fg_style(self.theme.markdown_code.color());
                    for raw_line in trimmed_eof.split('\n') {
                        for wrapped in wrap_plain_lines(raw_line, code_w) {
                            self.lines.push(gutter_line(
                                Some(self.gutter),
                                vec![pipe_span.clone(), Span::styled(wrapped, style)],
                            ));
                        }
                    }
                }
                self.need_blank_line = true;
            }
            TagEnd::List(_) => {
                self.flush_pending_spans();
                self.list_stack.pop();
                if self.list_stack.is_empty() {
                    self.need_blank_line = true;
                }
            }
            TagEnd::Item => {
                self.flush_pending_spans();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.pop_style();
            }
            TagEnd::Link | TagEnd::Image => {
                self.pop_style();
                if let Some((url, label)) = self.link_stack.pop()
                    && !url.is_empty()
                    && url != label.trim()
                {
                    self.push_text_span(
                        format!(" ({url})"),
                        fg_style(self.theme.markdown_muted.color()),
                    );
                }
            }
            TagEnd::TableCell => {
                let in_head = if let Some(tbl) = self.table.as_mut() {
                    tbl.in_cell = false;
                    let cell = std::mem::take(&mut tbl.current_cell);
                    tbl.current_row.push(cell);
                    tbl.in_head
                } else {
                    false
                };
                if in_head {
                    self.pop_style();
                }
            }
            TagEnd::TableRow => {
                if let Some(tbl) = self.table.as_mut() {
                    let row = std::mem::take(&mut tbl.current_row);
                    if tbl.in_head {
                        tbl.head.push(row);
                    } else {
                        tbl.body.push(row);
                    }
                }
            }
            TagEnd::TableHead => {
                if let Some(tbl) = self.table.as_mut() {
                    if !tbl.current_row.is_empty() {
                        let row = std::mem::take(&mut tbl.current_row);
                        tbl.head.push(row);
                    }
                    tbl.in_head = false;
                }
            }
            TagEnd::Table => {
                if let Some(tbl) = self.table.take() {
                    self.render_table(tbl);
                    self.need_blank_line = true;
                }
            }
            _ => {}
        }
    }

    fn pop_style(&mut self) {
        if self.style_stack.len() > 1 {
            self.style_stack.pop();
        }
    }

    fn render_table(&mut self, tbl: TableState) {
        let ncols = tbl
            .head
            .iter()
            .chain(tbl.body.iter())
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        if ncols == 0 {
            return;
        }

        let mut col_widths = vec![3usize; ncols];
        for row in tbl.head.iter().chain(tbl.body.iter()) {
            for (c, cell) in row.iter().enumerate() {
                if let Some(slot) = col_widths.get_mut(c) {
                    *slot = (*slot).max(spans_display_width(cell));
                }
            }
        }

        let sep_overhead = 3 * ncols.saturating_sub(1);
        let max_total = self.width.saturating_sub(sep_overhead).max(ncols);
        shrink_table_widths(&mut col_widths, max_total);

        for row in &tbl.head {
            self.push_table_row(row, &col_widths, &tbl.alignments);
        }
        if !tbl.head.is_empty() {
            let mut sep_spans = Vec::with_capacity(ncols * 2);
            let sep_style = fg_style(self.theme.markdown_fence.color());
            for (c, &w) in col_widths.iter().enumerate() {
                if c > 0 {
                    sep_spans.push(Span::styled("─┼─", sep_style));
                }
                sep_spans.push(Span::styled("─".repeat(w), sep_style));
            }
            self.lines.push(gutter_line(Some(self.gutter), sep_spans));
        }
        for row in &tbl.body {
            self.push_table_row(row, &col_widths, &tbl.alignments);
        }
    }

    fn push_table_row(
        &mut self,
        row: &[Vec<Span<'static>>],
        col_widths: &[usize],
        alignments: &[Alignment],
    ) {
        let base_style = fg_style(self.theme.chat_agent_text.color());
        let wrapped_cols: Vec<Vec<Vec<Span<'static>>>> = col_widths
            .iter()
            .enumerate()
            .map(|(c, &w)| match row.get(c) {
                Some(cell) if !cell.is_empty() => wrap_styled_spans(cell, w.max(1), base_style),
                _ => vec![Vec::new()],
            })
            .collect();
        let row_height = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1);
        let div_style = fg_style(self.theme.markdown_fence.color());

        for line_i in 0..row_height {
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (c, &col_w) in col_widths.iter().enumerate() {
                if c > 0 {
                    spans.push(Span::styled(" │ ", div_style));
                }
                let cell_line = wrapped_cols
                    .get(c)
                    .and_then(|col| col.get(line_i))
                    .cloned()
                    .unwrap_or_default();
                let cell_w = spans_display_width(&cell_line);
                let pad = col_w.saturating_sub(cell_w);
                let align = alignments.get(c).copied().unwrap_or(Alignment::None);
                let (left_pad, right_pad) = match align {
                    Alignment::Right => (pad, 0),
                    Alignment::Center => (pad / 2, pad - pad / 2),
                    Alignment::None | Alignment::Left => (0, pad),
                };
                if left_pad > 0 {
                    spans.push(Span::raw(" ".repeat(left_pad)));
                }
                spans.extend(cell_line);
                if right_pad > 0 {
                    spans.push(Span::raw(" ".repeat(right_pad)));
                }
            }
            self.lines.push(gutter_line(Some(self.gutter), spans));
        }
    }

    fn finish(mut self, out: &mut Vec<Line<'static>>) {
        self.flush_pending_spans();
        while let Some(last) = self.lines.last() {
            let content_empty = last.spans.iter().skip(2).all(|s| s.content.is_empty());
            if content_empty {
                self.lines.pop();
            } else {
                break;
            }
        }
        out.append(&mut self.lines);
    }
}

fn spans_display_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|s| display_width(s.content.as_ref()))
        .sum()
}

fn append_merged_span(target: &mut Vec<Span<'static>>, span: Span<'static>) {
    if span.content.is_empty() {
        return;
    }
    if let Some(last) = target.last_mut()
        && last.style == span.style
    {
        last.content.to_mut().push_str(&span.content);
        return;
    }
    target.push(span);
}

fn append_merged_str(target: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = target.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    target.push(Span::styled(text.to_string(), style));
}

pub(crate) fn shrink_table_widths(col_widths: &mut [usize], max_total: usize) {
    let total: usize = col_widths.iter().sum();
    if total <= max_total || col_widths.is_empty() {
        return;
    }
    let mut order: Vec<(usize, usize)> = col_widths.iter().copied().enumerate().collect();
    order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut excess = total - max_total;
    for k in 0..order.len() {
        let Some(&(_, cur)) = order.get(k) else {
            break;
        };
        let next = order.get(k + 1).map_or(1, |&(_, w)| w).max(1);
        let gap = cur.saturating_sub(next);
        let count = k + 1;
        let step = gap.saturating_mul(count);
        if excess >= step {
            excess -= step;
            continue;
        }
        let drop_each = excess / count;
        let rem = excess % count;
        let target = cur.saturating_sub(drop_each).max(1);
        for (j, &(col_idx, _)) in order.iter().take(count).enumerate() {
            if let Some(slot) = col_widths.get_mut(col_idx) {
                *slot = target.saturating_sub(usize::from(j < rem)).max(1);
            }
        }
        return;
    }
    for slot in col_widths.iter_mut() {
        *slot = 1;
    }
}

#[derive(Clone)]
enum WrapToken {
    Space(Style),
    Word(Vec<(String, Style)>, usize),
}

fn tokenize_for_wrap(spans: &[Span<'static>]) -> Vec<WrapToken> {
    let mut tokens: Vec<WrapToken> = Vec::new();
    let mut cur_word: Vec<(String, Style)> = Vec::new();
    let mut cur_word_w = 0usize;

    let flush_word = |tokens: &mut Vec<WrapToken>,
                      cur_word: &mut Vec<(String, Style)>,
                      cur_word_w: &mut usize| {
        if !cur_word.is_empty() {
            tokens.push(WrapToken::Word(std::mem::take(cur_word), *cur_word_w));
            *cur_word_w = 0;
        }
    };

    for span in spans {
        let mut piece = String::new();
        let mut piece_w = 0usize;
        for g in span.content.graphemes(true) {
            if is_whitespace_grapheme(g) {
                if !piece.is_empty() {
                    cur_word.push((std::mem::take(&mut piece), span.style));
                    cur_word_w += piece_w;
                    piece_w = 0;
                }
                flush_word(&mut tokens, &mut cur_word, &mut cur_word_w);
                if !matches!(tokens.last(), Some(WrapToken::Space(_))) {
                    tokens.push(WrapToken::Space(span.style));
                }
            } else {
                piece.push_str(g);
                piece_w += grapheme_width(g);
            }
        }
        if !piece.is_empty() {
            cur_word.push((piece, span.style));
            cur_word_w += piece_w;
        }
    }
    flush_word(&mut tokens, &mut cur_word, &mut cur_word_w);
    tokens
}

fn wrap_styled_spans(
    spans: &[Span<'static>],
    width: usize,
    space_style: Style,
) -> Vec<Vec<Span<'static>>> {
    let max_w = width.max(1);
    let tokens = tokenize_for_wrap(spans);
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;
    let mut pending_space: Option<Style> = None;

    for token in tokens {
        match token {
            WrapToken::Space(st) => {
                if cur_w > 0 {
                    pending_space = Some(st);
                }
            }
            WrapToken::Word(pieces, word_w) => {
                let space_w = usize::from(pending_space.is_some() && cur_w > 0);
                if cur_w > 0 && cur_w + space_w + word_w <= max_w {
                    if let Some(sp_style) = pending_space {
                        append_merged_str(&mut current, " ", space_style.patch(sp_style));
                        cur_w += 1;
                    }
                    for (txt, st) in pieces {
                        append_merged_span(&mut current, Span::styled(txt, st));
                    }
                    cur_w += word_w;
                } else if word_w <= max_w {
                    if cur_w > 0 {
                        lines.push(std::mem::take(&mut current));
                    }
                    for (txt, st) in pieces {
                        append_merged_span(&mut current, Span::styled(txt, st));
                    }
                    cur_w = word_w;
                } else {
                    if cur_w > 0 {
                        lines.push(std::mem::take(&mut current));
                        cur_w = 0;
                    }
                    for (txt, st) in pieces {
                        for g in txt.graphemes(true) {
                            let gw = grapheme_width(g);
                            if cur_w + gw > max_w && cur_w > 0 {
                                lines.push(std::mem::take(&mut current));
                                cur_w = 0;
                            }
                            append_merged_str(&mut current, g, st);
                            cur_w += gw;
                        }
                    }
                }
                pending_space = None;
            }
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn wrap_styled_code_line(segments: &[(String, Style)], width: usize) -> Vec<Vec<Span<'static>>> {
    let max_w = width.max(1);
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;

    for (text, style) in segments {
        for g in text.graphemes(true) {
            if g == "\t" {
                for _ in 0..4 {
                    if cur_w + 1 > max_w && cur_w > 0 {
                        lines.push(std::mem::take(&mut current));
                        cur_w = 0;
                    }
                    append_merged_str(&mut current, " ", *style);
                    cur_w += 1;
                }
                continue;
            }
            let gw = grapheme_width(g);
            if cur_w + gw > max_w && cur_w > 0 {
                lines.push(std::mem::take(&mut current));
                cur_w = 0;
            }
            append_merged_str(&mut current, g, *style);
            cur_w += gw;
        }
    }

    lines.push(current);
    lines
}

/// Extract the last non-empty fenced or indented code block from Markdown text.
pub(crate) fn extract_last_code_block(md: &str) -> Option<String> {
    let parser = Parser::new_ext(
        md,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );
    let mut in_code = false;
    let mut current = String::new();
    let mut last_non_empty: Option<String> = None;

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code = true;
                current.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                let trimmed = current.strip_suffix('\n').unwrap_or(&current);
                if !trimmed.is_empty() {
                    last_non_empty = Some(trimmed.to_string());
                }
                current.clear();
            }
            Event::Text(t) if in_code => {
                current.push_str(&t);
            }
            _ => {}
        }
    }
    if in_code {
        let trimmed = current.strip_suffix('\n').unwrap_or(&current);
        if !trimmed.is_empty() {
            last_non_empty = Some(trimmed.to_string());
        }
    }
    last_non_empty
}

fn strip_up_to_three_spaces(mut s: &str) -> &str {
    for _ in 0..3 {
        if let Some(rest) = s.strip_prefix(' ') {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn strip_blockquote_and_indent(mut line: &str) -> &str {
    loop {
        let after_spaces = strip_up_to_three_spaces(line);
        if let Some(after_gt) = after_spaces.strip_prefix('>') {
            line = after_gt.strip_prefix(' ').unwrap_or(after_gt);
        } else {
            return after_spaces;
        }
    }
}

fn is_fenced_code_block_closed(src: &str, range: std::ops::Range<usize>) -> bool {
    let Some(block) = src.get(range) else {
        return true;
    };
    let trimmed = block.trim_end_matches(['\r', '\n']);
    let mut lines = trimmed.split('\n');
    let Some(first) = lines.next() else {
        return false;
    };
    let Some(last) = lines.next_back() else {
        return false;
    };
    let open = strip_blockquote_and_indent(first);
    let Some(fence_byte) = open.bytes().next().filter(|&b| b == b'`' || b == b'~') else {
        return true;
    };
    let fence_len = open.bytes().take_while(|&b| b == fence_byte).count();
    if fence_len < 3 {
        return true;
    }
    let close = strip_blockquote_and_indent(last.strip_suffix('\r').unwrap_or(last));
    let close_len = close.bytes().take_while(|&b| b == fence_byte).count();
    let rest = close.get(close_len..).unwrap_or_default();
    close_len >= fence_len && rest.bytes().all(|b| b == b' ' || b == b'\t')
}

#[cfg(test)]
#[path = "../../tests/unit/tui_markdown.rs"]
mod tests;
