// SPDX-License-Identifier: GPL-2.0-or-later

use crate::status_bar::fg_style;
use crate::theme::Theme;
use ratatui::style::{Modifier, Style};
use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};
use syntect::util::LinesWithEndings;

pub(crate) const MAX_HIGHLIGHT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_HIGHLIGHT_LINE_BYTES: usize = 4 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Plain,
    Comment,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Constant,
    Operator,
    Attribute,
    DiffAdded,
    DiffRemoved,
    DiffHunk,
    DiffHeader,
}

pub(crate) type HighlightedLines = Vec<Vec<(String, TokenKind)>>;

pub(crate) fn style_for_token(kind: TokenKind, theme: &Theme) -> Style {
    match kind {
        TokenKind::Plain | TokenKind::Operator => fg_style(theme.syntax_plain.color()),
        TokenKind::Comment => fg_style(theme.syntax_comment.color()).add_modifier(Modifier::ITALIC),
        TokenKind::Keyword => fg_style(theme.syntax_keyword.color()).add_modifier(Modifier::BOLD),
        TokenKind::Type => fg_style(theme.syntax_type.color()),
        TokenKind::Function => fg_style(theme.syntax_function.color()),
        TokenKind::String => fg_style(theme.syntax_string.color()),
        TokenKind::Number | TokenKind::Attribute => fg_style(theme.syntax_number.color()),
        TokenKind::Constant => fg_style(theme.syntax_constant.color()),
        TokenKind::DiffAdded => fg_style(theme.diff_added.color()),
        TokenKind::DiffRemoved => fg_style(theme.diff_removed.color()),
        TokenKind::DiffHunk => fg_style(theme.diff_hunk.color()).add_modifier(Modifier::BOLD),
        TokenKind::DiffHeader => fg_style(theme.diff_header.color()).add_modifier(Modifier::BOLD),
    }
}

struct ScopeRules {
    diff_inserted: Scope,
    diff_deleted: Scope,
    diff_range: Scope,
    diff_header: Scope,
    diff_index: Scope,
    comment: Scope,
    string: Scope,
    numeric: Scope,
    const_lang: Scope,
    const_char: Scope,
    const_other: Scope,
    kw_operator: Scope,
    keyword: Scope,
    storage_type: Scope,
    storage_modifier: Scope,
    fn_entity: Scope,
    fn_support: Scope,
    fn_var: Scope,
    type_prefixes: Vec<Scope>,
    attr_prefixes: Vec<Scope>,
    heading: Scope,
}

fn scope(s: &'static str) -> Scope {
    #[expect(
        clippy::expect_used,
        reason = "callers pass statically known TextMate scope-name literals"
    )]
    Scope::from_str(s).expect("valid static TextMate scope")
}

impl ScopeRules {
    fn new() -> Self {
        Self {
            diff_inserted: scope("markup.inserted"),
            diff_deleted: scope("markup.deleted"),
            diff_range: scope("meta.diff.range"),
            diff_header: scope("meta.diff.header"),
            diff_index: scope("meta.diff.index"),
            comment: scope("comment"),
            string: scope("string"),
            numeric: scope("constant.numeric"),
            const_lang: scope("constant.language"),
            const_char: scope("constant.character"),
            const_other: scope("constant.other"),
            kw_operator: scope("keyword.operator"),
            keyword: scope("keyword"),
            storage_type: scope("storage.type"),
            storage_modifier: scope("storage.modifier"),
            fn_entity: scope("entity.name.function"),
            fn_support: scope("support.function"),
            fn_var: scope("variable.function"),
            type_prefixes: vec![
                scope("entity.name.type"),
                scope("entity.name.struct"),
                scope("entity.name.enum"),
                scope("entity.name.trait"),
                scope("entity.name.class"),
                scope("entity.name.interface"),
                scope("support.type"),
                scope("support.class"),
            ],
            attr_prefixes: vec![
                scope("entity.other.attribute-name"),
                scope("meta.annotation"),
                scope("meta.attribute"),
            ],
            heading: scope("markup.heading"),
        }
    }

    fn classify(&self, stack: &ScopeStack) -> TokenKind {
        let scopes = stack.as_slice();
        for &sc in scopes.iter().rev() {
            if self.diff_inserted.is_prefix_of(sc) {
                return TokenKind::DiffAdded;
            }
            if self.diff_deleted.is_prefix_of(sc) {
                return TokenKind::DiffRemoved;
            }
            if self.diff_range.is_prefix_of(sc) {
                return TokenKind::DiffHunk;
            }
            if self.diff_header.is_prefix_of(sc) || self.diff_index.is_prefix_of(sc) {
                return TokenKind::DiffHeader;
            }
        }

        for &sc in scopes.iter().rev() {
            if self.comment.is_prefix_of(sc) {
                return TokenKind::Comment;
            }
            if self.string.is_prefix_of(sc) {
                return TokenKind::String;
            }
            if self.numeric.is_prefix_of(sc) {
                return TokenKind::Number;
            }
            if self.const_lang.is_prefix_of(sc)
                || self.const_char.is_prefix_of(sc)
                || self.const_other.is_prefix_of(sc)
            {
                return TokenKind::Constant;
            }
            if self.kw_operator.is_prefix_of(sc) {
                return TokenKind::Operator;
            }
            if self.keyword.is_prefix_of(sc)
                || self.storage_type.is_prefix_of(sc)
                || self.storage_modifier.is_prefix_of(sc)
            {
                return TokenKind::Keyword;
            }
            if self.fn_entity.is_prefix_of(sc)
                || self.fn_support.is_prefix_of(sc)
                || self.fn_var.is_prefix_of(sc)
            {
                return TokenKind::Function;
            }
            if self.type_prefixes.iter().any(|p| p.is_prefix_of(sc)) {
                return TokenKind::Type;
            }
            if self.attr_prefixes.iter().any(|p| p.is_prefix_of(sc)) {
                return TokenKind::Attribute;
            }
            if self.heading.is_prefix_of(sc) {
                return TokenKind::DiffHunk;
            }
        }

        TokenKind::Plain
    }
}

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static SCOPE_RULES: OnceLock<ScopeRules> = OnceLock::new();

#[derive(Default)]
struct HighlightCache {
    entries: VecDeque<(String, String, HighlightedLines)>,
}

impl HighlightCache {
    fn get(&mut self, lang: &str, code: &str) -> Option<HighlightedLines> {
        let pos = self
            .entries
            .iter()
            .position(|(l, c, _)| l == lang && c == code)?;
        let item = self.entries.remove(pos)?;
        let out = item.2.clone();
        self.entries.push_back(item);
        Some(out)
    }

    fn insert(&mut self, lang: String, code: String, lines: HighlightedLines) {
        if self.entries.len() >= MAX_CACHE_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((lang, code, lines));
    }
}

static HIGHLIGHT_CACHE: OnceLock<Mutex<HighlightCache>> = OnceLock::new();

fn normalize_lang_token(raw: &str) -> Option<String> {
    let first = raw
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()?
        .trim();
    if first.is_empty() {
        return None;
    }
    let lower = first.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "patch" | "udiff" | "diff" => "diff",
        "sh" | "shell" | "zsh" | "bash" => "bash",
        "rs" | "rust" => "rs",
        "py" | "python" => "py",
        "c++" | "cxx" | "hpp" | "cc" => "cpp",
        "ts" | "tsx" | "jsx" | "js" | "javascript" | "typescript" => "js",
        "yml" | "yaml" | "toml" | "ini" | "cfg" | "conf" => "yaml",
        "jsonc" | "json" => "json",
        "md" | "markdown" => "md",
        _ => return Some(lower),
    };
    Some(mapped.to_string())
}

fn push_merged_token(out: &mut Vec<(String, TokenKind)>, text: &str, kind: TokenKind) {
    if text.is_empty() {
        return;
    }
    if let Some((last_text, last_kind)) = out.last_mut()
        && *last_kind == kind
    {
        last_text.push_str(text);
    } else {
        out.push((text.to_string(), kind));
    }
}

/// Highlight a fenced code block into styled token spans per source line.
/// Returns `None` if `lang` is empty/unsupported or `code` exceeds [`MAX_HIGHLIGHT_BYTES`].
pub(crate) fn highlight_code_block(lang: &str, code: &str) -> Option<HighlightedLines> {
    if code.len() > MAX_HIGHLIGHT_BYTES {
        return None;
    }
    let norm = normalize_lang_token(lang)?;

    let cache_mutex = HIGHLIGHT_CACHE.get_or_init(|| Mutex::new(HighlightCache::default()));
    if let Ok(mut cache) = cache_mutex.lock()
        && let Some(hit) = cache.get(&norm, code)
    {
        return Some(hit);
    }

    let ss = SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines);
    let syntax = ss
        .find_syntax_by_token(&norm)
        .or_else(|| ss.find_syntax_by_name(&norm))?;
    let rules = SCOPE_RULES.get_or_init(ScopeRules::new);
    let is_diff = norm == "diff" || syntax.name.eq_ignore_ascii_case("Diff");

    if code.is_empty() {
        return Some(vec![Vec::new()]);
    }

    let mut parse_state = ParseState::new(syntax);
    let mut scope_stack = ScopeStack::new();
    let mut out_lines = Vec::new();

    for line in LinesWithEndings::from(code) {
        let display_len = line.trim_end_matches(['\r', '\n']).len();
        if line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            let mut tokens = Vec::new();
            push_merged_token(&mut tokens, &line[..display_len], TokenKind::Plain);
            out_lines.push(tokens);
            continue;
        }

        let ops = match parse_state.parse_line(line, ss) {
            Ok(v) => v,
            Err(_) => {
                let mut tokens = Vec::new();
                push_merged_token(&mut tokens, &line[..display_len], TokenKind::Plain);
                out_lines.push(tokens);
                continue;
            }
        };

        let mut tokens: Vec<(String, TokenKind)> = Vec::new();
        let mut cursor = 0usize;
        for (idx, op) in ops {
            let end = idx.min(display_len);
            if end > cursor && line.is_char_boundary(cursor) && line.is_char_boundary(end) {
                let kind = rules.classify(&scope_stack);
                push_merged_token(&mut tokens, &line[cursor..end], kind);
                cursor = end;
            }
            let _ = scope_stack.apply(&op);
        }
        if display_len > cursor
            && line.is_char_boundary(cursor)
            && line.is_char_boundary(display_len)
        {
            let kind = rules.classify(&scope_stack);
            push_merged_token(&mut tokens, &line[cursor..display_len], kind);
        }

        let line_str = &line[..display_len];
        if is_diff
            && (line_str.starts_with("commit ")
                || line_str.starts_with("diff --git ")
                || line_str.starts_with("index "))
            && tokens.iter().all(|(_, k)| *k == TokenKind::Plain)
        {
            tokens = vec![(line_str.to_string(), TokenKind::DiffHeader)];
        }

        out_lines.push(tokens);
    }

    if let Ok(mut cache) = cache_mutex.lock() {
        cache.insert(norm, code.to_string(), out_lines.clone());
    }

    Some(out_lines)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_syntax.rs"]
mod tests;
