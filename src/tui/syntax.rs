// SPDX-License-Identifier: GPL-2.0-or-later

use crate::status_bar::fg_style;
use crate::theme::Theme;
use crate::util::Sha256;
use ratatui::style::{Modifier, Style};
use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};
use syntect::util::LinesWithEndings;

pub(crate) const MAX_HIGHLIGHT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_HIGHLIGHT_LINE_BYTES: usize = 4 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_CACHE_BYTES: usize = 2 * 1024 * 1024;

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    lang: String,
    code_len: usize,
    hash: [u8; 32],
}

impl CacheKey {
    fn new(lang: String, code: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(code.as_bytes());
        Self {
            lang,
            code_len: code.len(),
            hash: hasher.finalize_bytes(),
        }
    }
}

struct CacheEntry {
    key: CacheKey,
    lines: Arc<HighlightedLines>,
    approx_bytes: usize,
}

fn estimate_highlighted_bytes(lines: &HighlightedLines) -> usize {
    let mut total = lines.capacity() * std::mem::size_of::<Vec<(String, TokenKind)>>();
    for line in lines {
        total = total.saturating_add(line.capacity() * std::mem::size_of::<(String, TokenKind)>());
        for (text, _) in line {
            total = total.saturating_add(text.capacity());
        }
    }
    total
}

#[derive(Default)]
struct HighlightCache {
    entries: VecDeque<CacheEntry>,
    total_bytes: usize,
}

impl HighlightCache {
    fn get(&mut self, key: &CacheKey) -> Option<Arc<HighlightedLines>> {
        let pos = self.entries.iter().position(|e| &e.key == key)?;
        let item = self.entries.remove(pos)?;
        let out = Arc::clone(&item.lines);
        self.entries.push_back(item);
        Some(out)
    }

    fn insert(&mut self, key: CacheKey, lines: Arc<HighlightedLines>) {
        let approx_bytes = estimate_highlighted_bytes(&lines);
        if approx_bytes > MAX_CACHE_BYTES / 2 {
            return;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_bytes.saturating_add(approx_bytes) > MAX_CACHE_BYTES)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        self.entries.push_back(CacheEntry {
            key,
            lines,
            approx_bytes,
        });
    }

    #[cfg(test)]
    fn contains(&self, key: &CacheKey) -> bool {
        self.entries.iter().any(|e| &e.key == key)
    }
}

static HIGHLIGHT_CACHE: OnceLock<Mutex<HighlightCache>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn highlight_cache_contains(lang: &str, code: &str) -> bool {
    let Some(norm) = normalize_lang_token(lang) else {
        return false;
    };
    let key = CacheKey::new(norm, code);
    HIGHLIGHT_CACHE
        .get()
        .and_then(|m| m.lock().ok())
        .is_some_and(|cache| cache.contains(&key))
}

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

/// Highlight a fenced code block into shared styled token spans per source line.
/// Returns `None` if `lang` is empty/unsupported or `code` exceeds [`MAX_HIGHLIGHT_BYTES`].
#[cfg(test)]
pub(crate) fn highlight_code_block(lang: &str, code: &str) -> Option<Arc<HighlightedLines>> {
    highlight_code_block_opt(lang, code, true)
}

/// Highlight a fenced code block into shared styled token spans per source line,
/// optionally bypassing the shared LRU cache (e.g. for unclosed streaming blocks).
pub(crate) fn highlight_code_block_opt(
    lang: &str,
    code: &str,
    cache_result: bool,
) -> Option<Arc<HighlightedLines>> {
    if code.len() > MAX_HIGHLIGHT_BYTES {
        return None;
    }
    let norm = normalize_lang_token(lang)?;

    let cache_key = cache_result.then(|| CacheKey::new(norm.clone(), code));
    let cache_mutex =
        cache_result.then(|| HIGHLIGHT_CACHE.get_or_init(|| Mutex::new(HighlightCache::default())));
    if let (Some(mutex), Some(key)) = (cache_mutex, cache_key.as_ref())
        && let Ok(mut cache) = mutex.lock()
        && let Some(hit) = cache.get(key)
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
        return Some(Arc::new(vec![Vec::new()]));
    }

    let mut parse_state = ParseState::new(syntax);
    let mut scope_stack = ScopeStack::new();
    let mut out_lines = Vec::new();

    for line in LinesWithEndings::from(code) {
        let line_str = line.trim_end_matches(['\r', '\n']);
        let display_len = line_str.len();
        if line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            let mut tokens = Vec::new();
            push_merged_token(&mut tokens, line_str, TokenKind::Plain);
            out_lines.push(tokens);
            continue;
        }

        let Ok(ops) = parse_state.parse_line(line, ss) else {
            let mut tokens = Vec::new();
            push_merged_token(&mut tokens, line_str, TokenKind::Plain);
            out_lines.push(tokens);
            continue;
        };

        let mut tokens: Vec<(String, TokenKind)> = Vec::new();
        let mut cursor = 0usize;
        for (idx, op) in ops {
            let end = idx.min(display_len);
            if end > cursor
                && let Some(segment) = line.get(cursor..end)
            {
                let kind = rules.classify(&scope_stack);
                push_merged_token(&mut tokens, segment, kind);
                cursor = end;
            }
            let _ = scope_stack.apply(&op);
        }
        if display_len > cursor
            && let Some(segment) = line.get(cursor..display_len)
        {
            let kind = rules.classify(&scope_stack);
            push_merged_token(&mut tokens, segment, kind);
        }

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

    let out_arc = Arc::new(out_lines);
    if let (Some(mutex), Some(key)) = (cache_mutex, cache_key)
        && let Ok(mut cache) = mutex.lock()
    {
        cache.insert(key, Arc::clone(&out_arc));
    }

    Some(out_arc)
}

#[cfg(test)]
#[path = "../../tests/unit/tui_syntax.rs"]
mod tests;
