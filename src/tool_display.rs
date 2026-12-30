// SPDX-License-Identifier: GPL-2.0-or-later

//! Structured tool-call display payloads emitted directly by `ToolRegistry` and
//! rendered uniformly by the TUI without reverse-parsing LLM text.

use crate::loop_guard::canonicalize_json;
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::{sha256_hex, truncate_chars};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const MAX_DISPLAY_DIFF_LINES: usize = 200;
pub(crate) const MAX_DISPLAY_ROWS: usize = 50;
pub(crate) const MAX_DISPLAY_STREAM_LINES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum DiffPreviewLine {
    Added(String),
    Removed(String),
    Context(String),
    Hunk(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DisplayTone {
    Muted,
    Accent,
    Text,
    Ok,
    Warning,
    Error,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolBadge {
    pub text: String,
    pub tone: DisplayTone,
}

impl ToolBadge {
    pub(crate) fn new(text: impl Into<String>, tone: DisplayTone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolDisplaySpan {
    pub text: String,
    pub tone: DisplayTone,
}

impl ToolDisplaySpan {
    pub(crate) fn new(text: impl Into<String>, tone: DisplayTone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ToolDisplayBody {
    None,
    Lines {
        rows: Vec<Vec<ToolDisplaySpan>>,
        total: usize,
        unit: String,
        #[serde(default)]
        use_search_cap: bool,
    },
    Diff {
        #[serde(default)]
        header_row: Option<Vec<ToolDisplaySpan>>,
        lines: Vec<DiffPreviewLine>,
        #[serde(default)]
        footer: Option<String>,
    },
    Command {
        command: String,
        #[serde(default)]
        elapsed: Option<String>,
        #[serde(default)]
        stdout_lines: Vec<String>,
        #[serde(default)]
        stderr_lines: Vec<String>,
        #[serde(default)]
        footer: Vec<ToolDisplaySpan>,
        #[serde(default)]
        error: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolDisplay {
    pub tool: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub stats: Option<String>,
    #[serde(default)]
    pub badge: Option<ToolBadge>,
    pub body: ToolDisplayBody,
}

impl ToolDisplay {
    pub(crate) fn minimal(tool: &str) -> Self {
        Self {
            tool: sanitize_single_line(tool),
            summary: None,
            stats: None,
            badge: None,
            body: ToolDisplayBody::None,
        }
    }

    pub(crate) fn with_summary(tool: &str, summary: Option<String>) -> Self {
        Self {
            summary,
            ..Self::minimal(tool)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpToolEvent {
    pub status_override: Option<String>,
    pub args_hash: String,
    pub output_hash: Option<String>,
    pub job_id: Option<String>,
    pub is_job_status_poll: bool,
    pub display: ToolDisplay,
}

pub(crate) fn fingerprint_json_args(args: &Value) -> String {
    let owned;
    let normalized = match args {
        Value::Null => {
            owned = json!({});
            &owned
        }
        Value::String(raw) => {
            if let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(raw) {
                owned = parsed;
                &owned
            } else {
                args
            }
        }
        _ => args,
    };
    let canonical = canonicalize_json(normalized);
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    sha256_hex(serialized.as_bytes())
}

pub(crate) fn fingerprint_output_prefix(output: &str) -> String {
    let clean = sanitize_terminal_text(output);
    let prefix: String = clean.trim().chars().take(256).collect();
    sha256_hex(prefix.as_bytes())
}

fn str_field<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn clean_str_field(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let clean = sanitize_single_line(str_field(map, key)?);
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Parsed human-readable representation of an ACP `kind: "search"` tool call
/// derived strictly from its JSON input (`query`, plus optional `domain` /
/// `site`), shared across chat transcript rendering, clipboard copy/search
/// text, detail viewer, permission prompts, and live turn-phase status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchCallDisplay {
    pub subject: String,
    pub fields: Vec<(&'static str, String)>,
    pub has_extra_fields: bool,
}

pub(crate) fn parse_search_call_display_from_obj(
    kind: Option<&str>,
    input_obj: Option<&serde_json::Map<String, Value>>,
) -> Option<SearchCallDisplay> {
    if kind != Some("search") {
        return None;
    }
    let obj = input_obj?;
    let query = clean_str_field(obj, "query")?;
    let domain = clean_str_field(obj, "domain");
    let site = clean_str_field(obj, "site");

    let target = domain.as_deref().or(site.as_deref());
    let subject = match target {
        Some(t) => format!("Search on '{t}'"),
        None => "Web search".to_string(),
    };

    let mut fields = Vec::new();
    if let Some(d) = domain {
        fields.push(("Domain", d));
    }
    if let Some(s) = site {
        fields.push(("Site", s));
    }
    fields.push(("Query", query));

    const KNOWN_KEYS: &[&str] = &["domain", "site", "query"];
    let has_extra_fields = obj
        .iter()
        .any(|(k, v)| !v.is_null() && !KNOWN_KEYS.contains(&k.as_str()));

    Some(SearchCallDisplay {
        subject,
        fields,
        has_extra_fields,
    })
}

pub(crate) fn parse_search_call_display(
    kind: Option<&str>,
    input_preview: Option<&str>,
) -> Option<SearchCallDisplay> {
    let parsed = input_preview.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let obj = parsed.as_ref().and_then(Value::as_object);
    parse_search_call_display_from_obj(kind, obj)
}

pub(crate) fn format_generic_json_summary(map: &serde_json::Map<String, Value>) -> Option<String> {
    if map.is_empty() {
        return None;
    }
    const PRIORITY_KEYS: &[&str] = &[
        "path", "file", "command", "cmd", "query", "pattern", "url", "key", "name",
    ];
    let mut keys: Vec<&str> = Vec::new();
    for &k in PRIORITY_KEYS {
        if map.contains_key(k) {
            keys.push(k);
        }
    }
    for k in map.keys() {
        if !PRIORITY_KEYS.contains(&k.as_str()) {
            keys.push(k.as_str());
        }
    }

    let mut parts = Vec::new();
    for k in keys.into_iter().take(3) {
        let Some(val) = map.get(k) else {
            continue;
        };
        let rendered = match val {
            Value::String(s) => truncate_chars(&sanitize_single_line(s), 64),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => continue,
            _ => truncate_chars(&sanitize_single_line(&val.to_string()), 48),
        };
        if !rendered.is_empty() {
            parts.push(format!("{k}={rendered}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub(crate) fn format_mcp_arg_summary(tool: &str, args: &Value) -> Option<String> {
    let Value::Object(map) = args else {
        return None;
    };

    let summary = match tool {
        "sandbox_exec" => {
            let argv: Vec<&str> = map
                .get("argv")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if argv.is_empty() {
                return None;
            }
            let cmd = match argv.as_slice() {
                [
                    "sh" | "/bin/sh" | "bash" | "/bin/bash",
                    "-c" | "-lc" | "-ec" | "-euc" | "-ce",
                    script,
                    ..,
                ] => script.trim().to_string(),
                _ => argv.join(" "),
            };
            let cmd_with_cwd = match str_field(map, "cwd") {
                Some(cwd) => format!("{cmd} ({cwd})"),
                None => cmd,
            };
            if str_field(map, "run_as") == Some("root") {
                format!("[root] {cmd_with_cwd}")
            } else {
                cmd_with_cwd
            }
        }
        "repo_read" => {
            let items = map.get("items").and_then(Value::as_array)?;
            if items.len() == 1
                && let Some(item) = items.first().and_then(Value::as_object)
            {
                let path = str_field(item, "path")?;
                let mut out = match str_field(item, "repo") {
                    Some(repo) => format!("{repo}:{path}"),
                    None => path.to_string(),
                };
                if let Some(rev) = str_field(item, "rev") {
                    out.push_str(&format!("@{rev}"));
                }
                let start = item.get("start_line").and_then(Value::as_u64);
                let end = item.get("end_line").and_then(Value::as_u64);
                match (start, end) {
                    (Some(s), Some(e)) => out.push_str(&format!(":{s}-{e}")),
                    (Some(s), None) => out.push_str(&format!(":{s}")),
                    _ => {
                        if let Some(sym) = str_field(item, "symbol") {
                            out.push_str(&format!("::{sym}"));
                        }
                    }
                }
                out
            } else {
                let count = items.len();
                let word = if count == 1 { "item" } else { "items" };
                format!("{count} {word}")
            }
        }
        "repo_inspect" => match str_field(map, "op") {
            Some("overview") => format!("repo={}", str_field(map, "repo")?),
            Some("tree") => {
                let path = str_field(map, "path").unwrap_or(".");
                let mut out = match str_field(map, "repo") {
                    Some(repo) => format!("{repo}:{path}"),
                    None => path.to_string(),
                };
                if let Some(depth) = map.get("max_depth").and_then(Value::as_u64) {
                    out.push_str(&format!(" depth={depth}"));
                }
                out
            }
            Some("related") => {
                let path = str_field(map, "path")?;
                match str_field(map, "repo") {
                    Some(repo) => format!("{repo}:{path}"),
                    None => path.to_string(),
                }
            }
            _ => format_generic_json_summary(map)?,
        },
        "skill" => match str_field(map, "name") {
            Some(name) => match str_field(map, "path") {
                Some(path) => format!("{name}:{path}"),
                None => name.to_string(),
            },
            None => "skills".to_string(),
        },
        "repo_search" => {
            let query = str_field(map, "query")?;
            let is_regex = map.get("is_regex").and_then(Value::as_bool) == Some(true);
            let case_sensitive = map.get("case_sensitive").and_then(Value::as_bool) == Some(true);
            let files_only = map.get("files_only").and_then(Value::as_bool) == Some(true);
            let mut filters = Vec::new();
            if let Some(repo) = str_field(map, "repo") {
                filters.push(format!("repo:{repo}"));
            }
            if let Some(path) = str_field(map, "path") {
                filters.push(path.to_string());
            }
            if let Some(glob) = str_field(map, "glob") {
                filters.push(glob.to_string());
            }
            if let Some(excl) = str_field(map, "exclude_glob") {
                filters.push(format!("!{excl}"));
            }
            if map.get("whole_word").and_then(Value::as_bool) == Some(true) {
                filters.push("word".to_string());
            }
            if case_sensitive {
                filters.push("case".to_string());
            }
            if files_only {
                filters.push("files".to_string());
            }
            let rendered_q = if is_regex {
                format!("/{query}/")
            } else {
                format!("\"{query}\"")
            };
            if filters.is_empty() {
                rendered_q
            } else {
                format!("{rendered_q} ({})", filters.join(" "))
            }
        }
        "repo_symbols" => {
            let path = str_field(map, "path")?;
            match str_field(map, "repo") {
                Some(repo) => format!("{repo}:{path}"),
                None => path.to_string(),
            }
        }
        "repo_edit" => {
            let path = str_field(map, "path")?;
            match str_field(map, "op").unwrap_or("edit") {
                "move" => {
                    let to = str_field(map, "to")?;
                    format!("{path} -> {to}")
                }
                "write" | "delete" => path.to_string(),
                _ => match map.get("edits").and_then(Value::as_array) {
                    Some(edits) if edits.len() > 1 => format!("{path} ({} edits)", edits.len()),
                    _ => path.to_string(),
                },
            }
        }
        "repo_git" => match str_field(map, "op") {
            Some("status") | Some("refs") => format!("repo={}", str_field(map, "repo")?),
            Some("diff") => {
                let mut parts = Vec::new();
                if map.get("staged").and_then(Value::as_bool) == Some(true) {
                    parts.push("--staged".to_string());
                }
                if map.get("stat_only").and_then(Value::as_bool) == Some(true) {
                    parts.push("--stat".to_string());
                }
                if map.get("ignore_whitespace").and_then(Value::as_bool) == Some(true) {
                    parts.push("-w".to_string());
                }
                if let Some(repo) = str_field(map, "repo") {
                    parts.push(format!("repo:{repo}"));
                }
                if let Some(rev) = str_field(map, "rev") {
                    parts.push(rev.to_string());
                }
                if let Some(path) = str_field(map, "path") {
                    parts.push(path.to_string());
                }
                if parts.is_empty() {
                    return None;
                }
                parts.join(" ")
            }
            Some("show") => {
                let mut parts = Vec::new();
                if let Some(repo) = str_field(map, "repo") {
                    parts.push(format!("repo:{repo}"));
                }
                parts.push(str_field(map, "rev").unwrap_or("HEAD").to_string());
                if let Some(path) = str_field(map, "path") {
                    parts.push(path.to_string());
                }
                if map.get("stat_only").and_then(Value::as_bool) == Some(true) {
                    parts.push("--stat".to_string());
                }
                parts.join(" ")
            }
            Some("log") => {
                let mut parts = Vec::new();
                if let Some(repo) = str_field(map, "repo") {
                    parts.push(format!("repo:{repo}"));
                }
                if let Some(path) = str_field(map, "path") {
                    parts.push(path.to_string());
                }
                if let Some(grep) = str_field(map, "grep") {
                    parts.push(format!("grep=\"{grep}\""));
                }
                if let Some(limit) = map.get("limit").and_then(Value::as_u64) {
                    parts.push(format!("-n{limit}"));
                }
                if map.get("stat").and_then(Value::as_bool) == Some(true) {
                    parts.push("--stat".to_string());
                }
                if parts.is_empty() {
                    return None;
                }
                parts.join(" ")
            }
            Some("blame") => {
                let path = str_field(map, "path")?;
                let mut out = match str_field(map, "repo") {
                    Some(repo) => format!("{repo}:{path}"),
                    None => path.to_string(),
                };
                if let Some(rev) = str_field(map, "rev") {
                    out.push_str(&format!("@{rev}"));
                }
                if let Some(s) = map.get("start_line").and_then(Value::as_u64) {
                    match map.get("end_line").and_then(Value::as_u64) {
                        Some(e) => out.push_str(&format!(":{s}-{e}")),
                        None => out.push_str(&format!(":{s}")),
                    }
                }
                out
            }
            _ => format_generic_json_summary(map)?,
        },
        "git_commit" => {
            let mut parts = Vec::new();
            for (key, flag) in [
                ("amend", "--amend"),
                ("signoff", "--signoff"),
                ("all", "--all"),
                ("no_edit", "--no-edit"),
                ("allow_empty", "--allow-empty"),
            ] {
                if map.get(key).and_then(Value::as_bool) == Some(true) {
                    parts.push(flag.to_string());
                }
            }
            if let Some(msg) = str_field(map, "message")
                && let Some(first) = msg.lines().map(str::trim).find(|l| !l.is_empty())
            {
                parts.push(format!("\"{}\"", truncate_chars(first, 64)));
            }
            if let Some(paths) = map.get("paths").and_then(Value::as_array)
                && !paths.is_empty()
            {
                parts.push(format!("({} path(s))", paths.len()));
            }
            if parts.is_empty() {
                return None;
            }
            parts.join(" ")
        }
        "session" => match str_field(map, "op") {
            Some("read") => str_field(map, "session_id")?.to_string(),
            Some("search") => {
                let mut parts = Vec::new();
                if let Some(q) = str_field(map, "query") {
                    parts.push(format!("\"{q}\""));
                }
                if let Some(t) = str_field(map, "tag") {
                    parts.push(format!("tag={t}"));
                }
                if parts.is_empty() {
                    return None;
                }
                parts.join(" ")
            }
            _ => format_generic_json_summary(map)?,
        },
        "memory" => match str_field(map, "op") {
            Some("list") => format!("tag={}", str_field(map, "tag")?),
            Some("search") => {
                let mut parts = Vec::new();
                if let Some(q) = str_field(map, "query") {
                    parts.push(format!("\"{q}\""));
                }
                if let Some(t) = str_field(map, "tag") {
                    parts.push(format!("tag={t}"));
                }
                if parts.is_empty() {
                    return None;
                }
                parts.join(" ")
            }
            Some("get" | "save" | "delete") => str_field(map, "key")?.to_string(),
            _ => format_generic_json_summary(map)?,
        },
        "sandbox_job" => match str_field(map, "op") {
            Some("info") => return None,
            Some("cancel" | "status") => str_field(map, "id")?.to_string(),
            Some("output") => {
                let mut parts = vec![str_field(map, "id")?.to_string()];
                if let Some(stream) = str_field(map, "stream") {
                    parts.push(stream.to_string());
                }
                if let Some(q) = str_field(map, "query") {
                    parts.push(format!("q={q}"));
                }
                parts.join(" ")
            }
            _ => format_generic_json_summary(map)?,
        },
        _ => format_generic_json_summary(map)?,
    };

    Some(truncate_chars(&sanitize_single_line(&summary), 180))
}

enum MidDiffOp<'a> {
    Equal(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

fn diff_mid_lines<'a>(old_mid: &[&'a str], new_mid: &[&'a str]) -> Vec<MidDiffOp<'a>> {
    let m = old_mid.len();
    let n = new_mid.len();
    if m == 0 {
        return new_mid.iter().copied().map(MidDiffOp::Add).collect();
    }
    if n == 0 {
        return old_mid.iter().copied().map(MidDiffOp::Remove).collect();
    }
    if m.saturating_mul(n) > 20_000 {
        let mut ops: Vec<MidDiffOp<'a>> = old_mid.iter().copied().map(MidDiffOp::Remove).collect();
        ops.extend(new_mid.iter().copied().map(MidDiffOp::Add));
        return ops;
    }

    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];
    #[expect(
        clippy::indexing_slicing,
        reason = "i < m and j < n over an (m + 1) x (n + 1) LCS table"
    )]
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    let mut ops = Vec::with_capacity(m + n);
    let (mut i, mut j) = (0usize, 0usize);
    #[expect(
        clippy::indexing_slicing,
        reason = "loop guard enforces i < m and j < n over the (m + 1) x (n + 1) LCS table"
    )]
    while i < m && j < n {
        if old_mid[i] == new_mid[j] {
            ops.push(MidDiffOp::Equal(old_mid[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            ops.push(MidDiffOp::Remove(old_mid[i]));
            i += 1;
        } else {
            ops.push(MidDiffOp::Add(new_mid[j]));
            j += 1;
        }
    }
    if let Some(rest) = old_mid.get(i..) {
        ops.extend(rest.iter().copied().map(MidDiffOp::Remove));
    }
    if let Some(rest) = new_mid.get(j..) {
        ops.extend(rest.iter().copied().map(MidDiffOp::Add));
    }
    ops
}

fn min_common_space_indent<'a, I>(lines: I) -> usize
where
    I: IntoIterator<Item = &'a str>,
{
    lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ').count())
        .min()
        .unwrap_or(0)
}

fn dedent_by(line: &str, indent: usize) -> String {
    if line.trim().is_empty() {
        String::new()
    } else {
        line.get(indent..).unwrap_or_default().to_string()
    }
}

fn push_truncated_diff_footer(lines: &mut Vec<DiffPreviewLine>, hidden: usize) {
    if hidden > 0 {
        lines.push(DiffPreviewLine::Hunk(format!(
            "… (+{hidden} more lines truncated)"
        )));
    }
}

pub(crate) fn build_lcs_edit_diff(
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> (String, Vec<DiffPreviewLine>) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let max_suffix = (old_lines.len() - prefix).min(new_lines.len() - prefix);
    let suffix = old_lines
        .iter()
        .rev()
        .zip(new_lines.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();

    let mid_ops = diff_mid_lines(
        old_lines
            .get(prefix..old_lines.len() - suffix)
            .unwrap_or_default(),
        new_lines
            .get(prefix..new_lines.len() - suffix)
            .unwrap_or_default(),
    );

    enum RawEntry {
        Removed(String),
        Added(String),
        Context(String),
        Gap(usize),
    }

    let mut entries: Vec<RawEntry> = Vec::new();
    let mut hidden_entries = 0usize;
    let mut removed_count = 0usize;
    let mut added_count = 0usize;
    let mut eq_run: Vec<&str> = Vec::new();
    let flush_eq = |eq_run: &mut Vec<&str>, entries: &mut Vec<RawEntry>, hidden: &mut usize| {
        if let [only] = eq_run.as_slice() {
            if entries.len() < MAX_DISPLAY_DIFF_LINES {
                entries.push(RawEntry::Context(sanitize_terminal_text(only)));
            } else {
                *hidden += 1;
            }
        } else if eq_run.len() > 1 {
            if entries.len() < MAX_DISPLAY_DIFF_LINES {
                entries.push(RawEntry::Gap(eq_run.len()));
            } else {
                *hidden += 1;
            }
        }
        eq_run.clear();
    };
    for op in mid_ops {
        match op {
            MidDiffOp::Equal(s) => eq_run.push(s),
            MidDiffOp::Remove(s) => {
                flush_eq(&mut eq_run, &mut entries, &mut hidden_entries);
                removed_count += 1;
                if entries.len() < MAX_DISPLAY_DIFF_LINES {
                    entries.push(RawEntry::Removed(sanitize_terminal_text(s)));
                } else {
                    hidden_entries += 1;
                }
            }
            MidDiffOp::Add(s) => {
                flush_eq(&mut eq_run, &mut entries, &mut hidden_entries);
                added_count += 1;
                if entries.len() < MAX_DISPLAY_DIFF_LINES {
                    entries.push(RawEntry::Added(sanitize_terminal_text(s)));
                } else {
                    hidden_entries += 1;
                }
            }
        }
    }

    let min_indent = min_common_space_indent(entries.iter().filter_map(|e| match e {
        RawEntry::Removed(s) | RawEntry::Added(s) | RawEntry::Context(s) => Some(s.as_str()),
        RawEntry::Gap(_) => None,
    }));

    let stats = if replace_all {
        format!("(+{added_count}/-{removed_count}, replace_all)")
    } else {
        format!("(+{added_count}/-{removed_count})")
    };
    let mut lines: Vec<DiffPreviewLine> = entries
        .into_iter()
        .map(|e| match e {
            RawEntry::Removed(s) => DiffPreviewLine::Removed(dedent_by(&s, min_indent)),
            RawEntry::Added(s) => DiffPreviewLine::Added(dedent_by(&s, min_indent)),
            RawEntry::Context(s) => DiffPreviewLine::Context(dedent_by(&s, min_indent)),
            RawEntry::Gap(n) => DiffPreviewLine::Hunk(format!("@@ ... ({n} unchanged lines)")),
        })
        .collect();
    push_truncated_diff_footer(&mut lines, hidden_entries);
    (stats, lines)
}

pub(crate) fn build_write_file_diff(content: &str) -> (String, Vec<DiffPreviewLine>) {
    let mut lines: Vec<DiffPreviewLine> = Vec::new();
    let mut total_lines = 0usize;
    for l in content.lines() {
        total_lines += 1;
        if lines.len() < MAX_DISPLAY_DIFF_LINES {
            lines.push(DiffPreviewLine::Added(sanitize_terminal_text(l)));
        }
    }
    let hidden = total_lines.saturating_sub(lines.len());
    push_truncated_diff_footer(&mut lines, hidden);
    let stats = format!("(+{total_lines} lines, {} bytes)", content.len());
    (stats, lines)
}

fn push_unique_file(files: &mut std::collections::HashSet<String>, raw_name: &str) {
    let name = sanitize_single_line(raw_name.trim());
    if !name.is_empty() && name != "/dev/null" {
        files.insert(name);
    }
}

fn extract_diff_git_dest(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("diff --git ")?;
    let (_, dst) = rest.rsplit_once(" b/")?;
    let trimmed = dst.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_hunk_counts(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let (header, _) = rest.split_once(" @@")?;
    let mut parts = header.split_ascii_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let parse_count = |spec: &str| -> Option<usize> {
        match spec.split_once(',') {
            Some((_, cnt)) => cnt.parse::<usize>().ok(),
            None => Some(1),
        }
    };
    Some((parse_count(old_part)?, parse_count(new_part)?))
}

pub(crate) fn build_unified_diff(raw: &str) -> (usize, usize, usize, Vec<DiffPreviewLine>) {
    let mut files: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut stanza_dst: Option<&str> = None;
    let mut stanza_recorded = false;
    let mut pending_old: Option<&str> = None;
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut in_hunk = false;
    let mut remaining_old = 0usize;
    let mut remaining_new = 0usize;

    for line in raw.lines() {
        if in_hunk {
            if line.starts_with("diff --git ") {
                if let Some(dst) = stanza_dst
                    && !stanza_recorded
                {
                    push_unique_file(&mut files, dst);
                }
                stanza_dst = extract_diff_git_dest(line);
                stanza_recorded = false;
                pending_old = None;
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                continue;
            }
            if line.starts_with("@@") {
                (remaining_old, remaining_new) =
                    parse_hunk_counts(line).unwrap_or((usize::MAX, usize::MAX));
                continue;
            }
            if line.starts_with("Binary files ")
                || (line.starts_with("... (") && line.contains("truncated at "))
            {
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                continue;
            }
            if line.starts_with('+') {
                added += 1;
                remaining_new = remaining_new.saturating_sub(1);
            } else if line.starts_with('-') {
                removed += 1;
                remaining_old = remaining_old.saturating_sub(1);
            } else if line.starts_with(' ') || line.is_empty() {
                remaining_old = remaining_old.saturating_sub(1);
                remaining_new = remaining_new.saturating_sub(1);
            }
            if remaining_old == 0 && remaining_new == 0 {
                in_hunk = false;
            }
            continue;
        }
        if line.starts_with("diff --git ") {
            if let Some(dst) = stanza_dst
                && !stanza_recorded
            {
                push_unique_file(&mut files, dst);
            }
            stanza_dst = extract_diff_git_dest(line);
            stanza_recorded = false;
            pending_old = None;
            continue;
        }
        if line.starts_with("@@") {
            in_hunk = true;
            (remaining_old, remaining_new) =
                parse_hunk_counts(line).unwrap_or((usize::MAX, usize::MAX));
            if remaining_old == 0 && remaining_new == 0 {
                in_hunk = false;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            let trimmed = rest.trim();
            pending_old =
                (trimmed != "/dev/null").then(|| trimmed.strip_prefix("a/").unwrap_or(trimmed));
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                if let Some(old) = pending_old.take() {
                    push_unique_file(&mut files, old);
                    stanza_recorded = true;
                }
            } else {
                push_unique_file(&mut files, trimmed.strip_prefix("b/").unwrap_or(trimmed));
                stanza_recorded = true;
                pending_old = None;
            }
            continue;
        }
    }
    if let Some(dst) = stanza_dst
        && !stanza_recorded
    {
        push_unique_file(&mut files, dst);
    }

    let file_count = files.len();
    let multi_file = file_count > 1;
    let mut diff_lines = Vec::new();
    let mut hidden_lines = 0usize;
    let mut push_diff = |make: &dyn Fn() -> DiffPreviewLine| {
        if diff_lines.len() < MAX_DISPLAY_DIFF_LINES {
            diff_lines.push(make());
        } else {
            hidden_lines += 1;
        }
    };
    in_hunk = false;
    remaining_old = 0;
    remaining_new = 0;

    for line in raw.lines() {
        if in_hunk {
            if line.starts_with("diff --git ") {
                if multi_file && let Some(dst) = extract_diff_git_dest(line) {
                    push_diff(&|| {
                        DiffPreviewLine::Hunk(format!("── {} ──", sanitize_single_line(dst)))
                    });
                }
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                continue;
            }
            if line.starts_with("@@") {
                (remaining_old, remaining_new) =
                    parse_hunk_counts(line).unwrap_or((usize::MAX, usize::MAX));
                push_diff(&|| DiffPreviewLine::Hunk(sanitize_terminal_text(line)));
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
                continue;
            }
            if line.starts_with("Binary files ") {
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                push_diff(&|| DiffPreviewLine::Hunk(sanitize_terminal_text(line)));
                continue;
            }
            if line.starts_with("... (") && line.contains("truncated at ") {
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                let clean = line.trim_start_matches("... ");
                push_diff(&|| {
                    DiffPreviewLine::Hunk(format!("… {}", sanitize_terminal_text(clean)))
                });
                continue;
            }
            if let Some(rest) = line.strip_prefix('+') {
                remaining_new = remaining_new.saturating_sub(1);
                push_diff(&|| DiffPreviewLine::Added(sanitize_terminal_text(rest)));
            } else if let Some(rest) = line.strip_prefix('-') {
                remaining_old = remaining_old.saturating_sub(1);
                push_diff(&|| DiffPreviewLine::Removed(sanitize_terminal_text(rest)));
            } else {
                if line.starts_with(' ') || line.is_empty() {
                    remaining_old = remaining_old.saturating_sub(1);
                    remaining_new = remaining_new.saturating_sub(1);
                }
                let clean = line.strip_prefix(' ').unwrap_or(line);
                push_diff(&|| DiffPreviewLine::Context(sanitize_terminal_text(clean)));
            }
            if remaining_old == 0 && remaining_new == 0 {
                in_hunk = false;
            }
            continue;
        }

        if line.starts_with("diff --git ") {
            if multi_file && let Some(dst) = extract_diff_git_dest(line) {
                push_diff(&|| {
                    DiffPreviewLine::Hunk(format!("── {} ──", sanitize_single_line(dst)))
                });
            }
            continue;
        }
        if [
            "index ",
            "old mode ",
            "new mode ",
            "deleted file mode ",
            "new file mode ",
            "similarity index ",
            "dissimilarity index ",
            "rename from ",
            "rename to ",
            "copy from ",
            "copy to ",
            "--- ",
            "+++ ",
        ]
        .iter()
        .any(|p| line.starts_with(p))
        {
            continue;
        }

        if line.starts_with("Binary files ") {
            push_diff(&|| DiffPreviewLine::Hunk(sanitize_terminal_text(line)));
        } else if line.starts_with("@@") {
            in_hunk = true;
            (remaining_old, remaining_new) =
                parse_hunk_counts(line).unwrap_or((usize::MAX, usize::MAX));
            if remaining_old == 0 && remaining_new == 0 {
                in_hunk = false;
            }
            push_diff(&|| DiffPreviewLine::Hunk(sanitize_terminal_text(line)));
        } else if line.starts_with("... (") && line.contains("truncated at ") {
            let clean = line.trim_start_matches("... ");
            push_diff(&|| DiffPreviewLine::Hunk(format!("… {}", sanitize_terminal_text(clean))));
        } else if let Some(rest) = line.strip_prefix('+') {
            push_diff(&|| DiffPreviewLine::Added(sanitize_terminal_text(rest)));
        } else if let Some(rest) = line.strip_prefix('-') {
            push_diff(&|| DiffPreviewLine::Removed(sanitize_terminal_text(rest)));
        } else {
            let clean = line.strip_prefix(' ').unwrap_or(line);
            push_diff(&|| DiffPreviewLine::Context(sanitize_terminal_text(clean)));
        }
    }

    push_truncated_diff_footer(&mut diff_lines, hidden_lines);
    (file_count, added, removed, diff_lines)
}

pub(crate) fn build_git_stat_row(path: &str, summary: &str) -> Vec<ToolDisplaySpan> {
    let mut spans = vec![
        ToolDisplaySpan {
            text: format!("{} ", sanitize_single_line(path)),
            tone: DisplayTone::Accent,
        },
        ToolDisplaySpan {
            text: "| ".to_string(),
            tone: DisplayTone::Muted,
        },
    ];
    let mut run = String::new();
    let mut run_kind = 0u8; // 0 = other, 1 = '+', 2 = '-'
    let flush = |spans: &mut Vec<ToolDisplaySpan>, run: &mut String, kind: u8| {
        if run.is_empty() {
            return;
        }
        let tone = match kind {
            1 => DisplayTone::Added,
            2 => DisplayTone::Removed,
            _ => DisplayTone::Muted,
        };
        spans.push(ToolDisplaySpan {
            text: std::mem::take(run),
            tone,
        });
    };
    for ch in sanitize_single_line(summary).chars() {
        let kind = match ch {
            '+' => 1,
            '-' => 2,
            _ => 0,
        };
        if kind != run_kind {
            flush(&mut spans, &mut run, run_kind);
            run_kind = kind;
        }
        run.push(ch);
    }
    flush(&mut spans, &mut run, run_kind);
    spans
}
