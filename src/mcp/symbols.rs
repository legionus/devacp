// SPDX-License-Identifier: GPL-2.0-or-later

use crate::mcp::constant_re;
use crate::util::truncate_chars;
use regex::Regex;
use std::cell::RefCell;
use std::path::Path;
use std::sync::LazyLock;
use tree_sitter::{Language, Node, Parser};

thread_local! {
    static TS_PARSER: RefCell<Parser> = RefCell::new(Parser::new());
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolInfo {
    pub name: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    pub children: Vec<SymbolInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangKind {
    Rust,
    Python,
    Go,
    JavaScript,
    TypeScript,
    Tsx,
    C,
    Cpp,
    Markdown,
    Toml,
    Yaml,
    Shell,
    JavaLike,
    Ruby,
}

fn detect_language(path: &Path) -> Option<LangKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(LangKind::Rust),
        "py" | "pyi" => Some(LangKind::Python),
        "go" => Some(LangKind::Go),
        "js" | "jsx" | "mjs" | "cjs" => Some(LangKind::JavaScript),
        "ts" | "mts" | "cts" => Some(LangKind::TypeScript),
        "tsx" => Some(LangKind::Tsx),
        "c" | "h" => Some(LangKind::C),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Some(LangKind::Cpp),
        "md" | "markdown" => Some(LangKind::Markdown),
        "toml" => Some(LangKind::Toml),
        "yaml" | "yml" => Some(LangKind::Yaml),
        "sh" | "bash" | "zsh" => Some(LangKind::Shell),
        "java" | "kt" | "kts" => Some(LangKind::JavaLike),
        "rb" => Some(LangKind::Ruby),
        _ => None,
    }
}

fn ts_language(lang: LangKind) -> Option<Language> {
    match lang {
        LangKind::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        LangKind::Python => Some(tree_sitter_python::LANGUAGE.into()),
        LangKind::Go => Some(tree_sitter_go::LANGUAGE.into()),
        LangKind::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
        LangKind::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        LangKind::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        LangKind::C => Some(tree_sitter_c::LANGUAGE.into()),
        LangKind::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
        _ => None,
    }
}

pub(crate) fn is_supported_symbol_file(path: &Path) -> bool {
    detect_language(path).is_some()
}

/// Extract structural symbols from a source/documentation file.
pub(crate) fn extract_file_symbols(path: &Path, content: &str) -> Vec<SymbolInfo> {
    let Some(lang) = detect_language(path) else {
        return Vec::new();
    };
    if let Some(ts_lang) = ts_language(lang) {
        return extract_with_tree_sitter(lang, ts_lang, content);
    }
    extract_with_regex(lang, content)
}

/// Find all symbols matching a query (exact matches if any exist, otherwise
/// case-insensitive matches), returning `(qualified_name, SymbolInfo)`.
pub(crate) fn find_symbols_in_extracted(
    symbols: &[SymbolInfo],
    symbol: &str,
) -> Vec<(String, SymbolInfo)> {
    let query = symbol.trim();
    if query.is_empty() {
        return Vec::new();
    }

    // 1. Exact matches (including qualified parent::child or Parent.child)
    let mut exact = Vec::new();
    collect_matching_symbols(symbols, query, "", "", true, &mut exact);
    if !exact.is_empty() {
        return exact;
    }
    // 2. Case-insensitive matches
    let mut fuzzy = Vec::new();
    collect_matching_symbols(symbols, &query.to_lowercase(), "", "", false, &mut fuzzy);
    fuzzy
}

#[cfg(test)]
pub(crate) fn find_symbols_in_file(
    path: &Path,
    content: &str,
    symbol: &str,
) -> Vec<(String, SymbolInfo)> {
    let symbols = extract_file_symbols(path, content);
    find_symbols_in_extracted(&symbols, symbol)
}

/// Find a symbol by exact or partial (case-insensitive) name match.
#[cfg(test)]
pub(crate) fn find_symbol_in_file(path: &Path, content: &str, symbol: &str) -> Option<SymbolInfo> {
    find_symbols_in_file(path, content, symbol)
        .into_iter()
        .next()
        .map(|(_, sym)| sym)
}

fn collect_matching_symbols(
    symbols: &[SymbolInfo],
    query: &str,
    prefix: &str,
    dot_prefix: &str,
    exact: bool,
    out: &mut Vec<(String, SymbolInfo)>,
) {
    for sym in symbols {
        let qualified = if prefix.is_empty() {
            sym.name.clone()
        } else {
            format!("{prefix}::{}", sym.name)
        };
        let dot_qualified = if dot_prefix.is_empty() {
            sym.name.clone()
        } else {
            format!("{dot_prefix}.{}", sym.name)
        };

        let matched = if exact {
            sym.name == query || qualified == query || dot_qualified == query
        } else {
            let n = sym.name.to_lowercase();
            let q = qualified.to_lowercase();
            let dq = dot_qualified.to_lowercase();
            n == query
                || q == query
                || dq == query
                || n.contains(query)
                || q.contains(query)
                || dq.contains(query)
        };
        if matched {
            out.push((qualified.clone(), sym.clone()));
        }
        collect_matching_symbols(&sym.children, query, &qualified, &dot_qualified, exact, out);
    }
}

fn parse_with_parser(
    parser: &mut Parser,
    lang: LangKind,
    ts_lang: Language,
    content: &str,
) -> Vec<SymbolInfo> {
    if parser.set_language(&ts_lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(content, None) else {
        return Vec::new();
    };
    let bytes = content.as_bytes();
    let root = tree.root_node();
    collect_ts_children(lang, root, bytes)
}

fn extract_with_tree_sitter(lang: LangKind, ts_lang: Language, content: &str) -> Vec<SymbolInfo> {
    TS_PARSER.with(|cell| {
        if let Ok(mut parser) = cell.try_borrow_mut() {
            parse_with_parser(&mut parser, lang, ts_lang, content)
        } else {
            let mut parser = Parser::new();
            parse_with_parser(&mut parser, lang, ts_lang, content)
        }
    })
}

fn collect_ts_children(lang: LangKind, parent: Node<'_>, bytes: &[u8]) -> Vec<SymbolInfo> {
    let mut out = Vec::new();
    let mut cursor = parent.walk();
    for child in parent.named_children(&mut cursor) {
        collect_ts_node(lang, child, bytes, &mut out);
    }
    out
}

fn collect_ts_node(lang: LangKind, node: Node<'_>, bytes: &[u8], out: &mut Vec<SymbolInfo>) {
    let kind = node.kind();
    match lang {
        LangKind::Rust => match kind {
            "function_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "fn", bytes, Vec::new()));
                }
            }
            "struct_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "struct", bytes, Vec::new()));
                }
            }
            "enum_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "enum", bytes, Vec::new()));
                }
            }
            "trait_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, "trait", bytes, children));
                }
            }
            "impl_item" => {
                let type_name = field_text(node, "type", bytes).unwrap_or_else(|| "?".into());
                let trait_name = field_text(node, "trait", bytes);
                let name = match trait_name {
                    Some(t) => format!("{t} for {type_name}"),
                    None => type_name,
                };
                let children = node
                    .child_by_field_name("body")
                    .map(|b| collect_ts_children(lang, b, bytes))
                    .unwrap_or_default();
                out.push(make_symbol(lang, node, name, "impl", bytes, children));
            }
            "mod_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, "mod", bytes, children));
                }
            }
            "type_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "type", bytes, Vec::new()));
                }
            }
            "const_item" | "static_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let k = if kind == "const_item" {
                        "const"
                    } else {
                        "static"
                    };
                    out.push(make_symbol(lang, node, name, k, bytes, Vec::new()));
                }
            }
            "function_signature_item" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "fn", bytes, Vec::new()));
                }
            }
            "macro_definition" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "macro", bytes, Vec::new()));
                }
            }
            _ => {}
        },
        LangKind::Python => match kind {
            "function_definition" | "async_function_definition" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, "def", bytes, children));
                }
            }
            "class_definition" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, "class", bytes, children));
                }
            }
            "decorated_definition" => {
                if let Some(inner) = node.child_by_field_name("definition") {
                    let mut inner_syms = Vec::new();
                    collect_ts_node(lang, inner, bytes, &mut inner_syms);
                    for mut sym in inner_syms {
                        sym.start_line = node.start_position().row + 1;
                        out.push(sym);
                    }
                }
            }
            _ => {}
        },
        LangKind::Go => match kind {
            "function_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "func", bytes, Vec::new()));
                }
            }
            "method_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let recv = field_text(node, "receiver", bytes).unwrap_or_default();
                    let label = if recv.is_empty() {
                        name
                    } else {
                        format!("{recv}.{name}")
                    };
                    out.push(make_symbol(lang, node, label, "method", bytes, Vec::new()));
                }
            }
            "type_declaration" => {
                let mut cursor = node.walk();
                for spec in node.named_children(&mut cursor) {
                    if spec.kind() == "type_spec"
                        && let Some(name) = field_text(spec, "name", bytes)
                    {
                        let type_kind = spec
                            .child_by_field_name("type")
                            .map(|t| match t.kind() {
                                "struct_type" => "struct",
                                "interface_type" => "interface",
                                _ => "type",
                            })
                            .unwrap_or("type");
                        out.push(make_symbol(lang, spec, name, type_kind, bytes, Vec::new()));
                    }
                }
            }
            _ => {}
        },
        LangKind::JavaScript | LangKind::TypeScript | LangKind::Tsx => match kind {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "function", bytes, Vec::new()));
                }
            }
            "class_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, "class", bytes, children));
                }
            }
            "method_definition" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "method", bytes, Vec::new()));
                }
            }
            "interface_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(
                        lang,
                        node,
                        name,
                        "interface",
                        bytes,
                        Vec::new(),
                    ));
                }
            }
            "type_alias_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "type", bytes, Vec::new()));
                }
            }
            "enum_declaration" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "enum", bytes, Vec::new()));
                }
            }
            "export_statement" => {
                if let Some(decl) = node.child_by_field_name("declaration") {
                    collect_ts_node(lang, decl, bytes, out);
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut cursor = node.walk();
                for decl in node.named_children(&mut cursor) {
                    if decl.kind() == "variable_declarator"
                        && let Some(val) = decl.child_by_field_name("value")
                        && matches!(val.kind(), "arrow_function" | "function_expression")
                        && let Some(name) = field_text(decl, "name", bytes)
                    {
                        out.push(make_symbol(lang, node, name, "const fn", bytes, Vec::new()));
                    }
                }
            }
            _ => {}
        },
        LangKind::C | LangKind::Cpp => match kind {
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator")
                    && let Some(name) = extract_c_declarator_name(decl, bytes)
                {
                    out.push(make_symbol(lang, node, name, "fn", bytes, Vec::new()));
                }
            }
            "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier" => {
                if node.child_by_field_name("body").is_some()
                    && let Some(name) = field_text(node, "name", bytes)
                {
                    let k = match kind {
                        "struct_specifier" => "struct",
                        "union_specifier" => "union",
                        "class_specifier" => "class",
                        _ => "enum",
                    };
                    let children = node
                        .child_by_field_name("body")
                        .map(|b| collect_ts_children(lang, b, bytes))
                        .unwrap_or_default();
                    out.push(make_symbol(lang, node, name, k, bytes, children));
                }
            }
            "type_definition" => {
                let children = node
                    .child_by_field_name("type")
                    .filter(|t| {
                        matches!(
                            t.kind(),
                            "struct_specifier" | "union_specifier" | "enum_specifier"
                        ) && t.child_by_field_name("body").is_some()
                    })
                    .and_then(|t| t.child_by_field_name("body"))
                    .map(|b| collect_ts_children(lang, b, bytes))
                    .unwrap_or_default();
                if let Some(decl) = node.child_by_field_name("declarator")
                    && let Some(name) = extract_c_declarator_name(decl, bytes)
                {
                    out.push(make_symbol(lang, node, name, "typedef", bytes, children));
                }
            }
            "preproc_def" | "preproc_function_def" => {
                if let Some(name) = field_text(node, "name", bytes) {
                    out.push(make_symbol(lang, node, name, "macro", bytes, Vec::new()));
                }
            }
            "namespace_definition" => {
                let name = field_text(node, "name", bytes).unwrap_or_else(|| "anonymous".into());
                let children = node
                    .child_by_field_name("body")
                    .map(|b| collect_ts_children(lang, b, bytes))
                    .unwrap_or_default();
                out.push(make_symbol(lang, node, name, "namespace", bytes, children));
            }
            "declaration" => {
                let mut cursor = node.walk();
                let mut found_nested = false;
                for child in node.named_children(&mut cursor) {
                    if matches!(
                        child.kind(),
                        "struct_specifier"
                            | "union_specifier"
                            | "class_specifier"
                            | "enum_specifier"
                    ) && child.child_by_field_name("body").is_some()
                    {
                        collect_ts_node(lang, child, bytes, out);
                        found_nested = true;
                    }
                }
                if !found_nested
                    && let Some(decl) = node.child_by_field_name("declarator")
                    && contains_function_declarator(decl)
                    && let Some(name) = extract_c_declarator_name(decl, bytes)
                {
                    out.push(make_symbol(lang, node, name, "decl", bytes, Vec::new()));
                }
            }
            "field_declaration" => {
                if let Some(decl) = node.child_by_field_name("declarator")
                    && decl.kind() == "function_declarator"
                    && let Some(name) = extract_c_declarator_name(decl, bytes)
                {
                    out.push(make_symbol(lang, node, name, "method", bytes, Vec::new()));
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn extract_c_declarator_name(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier"
        | "type_identifier"
        | "field_identifier"
        | "qualified_identifier"
        | "destructor_name"
        | "operator_name" => node
            .utf8_text(bytes)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => {
            if let Some(inner) = node.child_by_field_name("declarator")
                && let Some(n) = extract_c_declarator_name(inner, bytes)
            {
                return Some(n);
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(n) = extract_c_declarator_name(child, bytes) {
                    return Some(n);
                }
            }
            None
        }
    }
}

fn field_text(node: Node<'_>, field: &str, bytes: &[u8]) -> Option<String> {
    node.child_by_field_name(field)?
        .utf8_text(bytes)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn contains_function_declarator(node: Node<'_>) -> bool {
    if node.kind() == "function_declarator" {
        return true;
    }
    if matches!(
        node.kind(),
        "pointer_declarator" | "reference_declarator" | "parenthesized_declarator"
    ) && let Some(inner) = node.child_by_field_name("declarator")
    {
        return contains_function_declarator(inner);
    }
    false
}

fn python_header_slice(trimmed: &str) -> &str {
    let bytes = trimmed.as_bytes();
    let mut paren: usize = 0;
    let mut bracket: usize = 0;
    let mut brace: usize = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b':' if paren == 0 && bracket == 0 && brace == 0 => {
                return trimmed.get(..i).unwrap_or(trimmed);
            }
            _ => {}
        }
        i += 1;
    }
    trimmed.lines().next().unwrap_or("")
}

fn format_symbol_signature(lang: LangKind, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('#') {
        let first_line = trimmed.lines().next().unwrap_or("").trim();
        return truncate_chars(first_line, 160);
    }
    let header = if lang == LangKind::Python {
        python_header_slice(trimmed)
    } else {
        match trimmed.split_once(['{', ';']) {
            Some((head, _)) => head,
            None => trimmed.lines().next().unwrap_or(""),
        }
    };
    let collapsed = header.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, 160)
}

fn make_symbol(
    lang: LangKind,
    node: Node<'_>,
    name: String,
    kind: &str,
    bytes: &[u8],
    children: Vec<SymbolInfo>,
) -> SymbolInfo {
    let start_line = node.start_position().row + 1;
    let end_line = node.end_position().row + 1;
    let raw = node.utf8_text(bytes).unwrap_or("");
    let signature = format_symbol_signature(lang, raw);
    SymbolInfo {
        name,
        kind: kind.to_string(),
        start_line,
        end_line,
        signature,
        children,
    }
}

fn extract_with_regex(lang: LangKind, content: &str) -> Vec<SymbolInfo> {
    let mut out = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    match lang {
        LangKind::Markdown => {
            static RE: LazyLock<Regex> = LazyLock::new(|| constant_re(r"^(#{1,6})\s+(.+?)\s*$"));
            let mut in_fence = false;
            for (idx, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("```") {
                    in_fence = !in_fence;
                    continue;
                }
                if in_fence {
                    continue;
                }
                if let Some(caps) = RE.captures(line) {
                    let level = caps[1].len();
                    let title = caps[2].to_string();
                    out.push(SymbolInfo {
                        name: title,
                        kind: format!("h{level}"),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        LangKind::Toml => {
            static RE: LazyLock<Regex> = LazyLock::new(|| constant_re(r"^\[+([^\[\]]+)\]+"));
            for (idx, line) in lines.iter().enumerate() {
                if let Some(caps) = RE.captures(line.trim()) {
                    out.push(SymbolInfo {
                        name: caps[1].trim().to_string(),
                        kind: "section".to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        LangKind::Yaml => {
            static RE: LazyLock<Regex> =
                LazyLock::new(|| constant_re(r"^([A-Za-z0-9_.-]+):(?:\s|$)"));
            for (idx, line) in lines.iter().enumerate() {
                if let Some(caps) = RE.captures(line) {
                    out.push(SymbolInfo {
                        name: caps[1].to_string(),
                        kind: "key".to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        LangKind::Shell => {
            static RE: LazyLock<Regex> = LazyLock::new(|| {
                constant_re(r"^(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)")
            });
            for (idx, line) in lines.iter().enumerate() {
                if let Some(caps) = RE.captures(line.trim()) {
                    out.push(SymbolInfo {
                        name: caps[1].to_string(),
                        kind: "fn".to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        LangKind::JavaLike => {
            static RE: LazyLock<Regex> = LazyLock::new(|| {
                constant_re(
                    r"^\s*(?:public|private|protected|internal|abstract|final|open|data|sealed|static|\s)*\b(class|interface|enum|object|record)\s+([A-Za-z_][A-Za-z0-9_]*)",
                )
            });
            static FN_RE: LazyLock<Regex> = LazyLock::new(|| {
                constant_re(
                    r"^\s*(?:public|private|protected|internal|override|suspend|static|final|\s)*\bfun\s+([A-Za-z_][A-Za-z0-9_]*)",
                )
            });
            for (idx, line) in lines.iter().enumerate() {
                if let Some(caps) = RE.captures(line) {
                    out.push(SymbolInfo {
                        name: caps[2].to_string(),
                        kind: caps[1].to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                } else if let Some(caps) = FN_RE.captures(line) {
                    out.push(SymbolInfo {
                        name: caps[1].to_string(),
                        kind: "fun".to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        LangKind::Ruby => {
            static RE: LazyLock<Regex> =
                LazyLock::new(|| constant_re(r"^\s*(class|module|def)\s+([A-Za-z0-9_:!?=.]+)"));
            for (idx, line) in lines.iter().enumerate() {
                if let Some(caps) = RE.captures(line) {
                    out.push(SymbolInfo {
                        name: caps[2].to_string(),
                        kind: caps[1].to_string(),
                        start_line: idx + 1,
                        end_line: idx + 1,
                        signature: truncate_chars(line.trim(), 120),
                        children: Vec::new(),
                    });
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_symbols.rs"]
mod tests;
