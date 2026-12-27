// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared JSON Schema compaction and bounded text output formatting helpers
//! for embedded `devacp-repo` MCP tools.

use schemars::{JsonSchema, schema_for};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fmt::Write as _;

pub(super) const MAX_TOOL_OUTPUT_BYTES: usize = 48 * 1024;
pub(super) const MAX_OUTPUT_LINE_CHARS: usize = 500;
pub(super) const EMPTY_OUTPUT: &str = "(none)";
const MAX_SCHEMA_REF_DEPTH: usize = 16;

pub(super) fn format_section_header(title: &str) -> String {
    format!("--- {title} ---")
}

pub(super) fn format_truncation_footer(fields: &[(&str, String)]) -> String {
    let joined: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("[truncated: {}]", joined.join(" "))
}

pub(super) fn truncate_long_line(line: &str, max_chars: usize) -> String {
    let char_count = line.chars().count();
    if char_count <= max_chars {
        return line.to_string();
    }
    let omitted = char_count - max_chars;
    let prefix: String = line.chars().take(max_chars).collect();
    format!("{prefix}… [truncated {omitted} chars]")
}

pub(super) fn truncate_output_with_flag(
    output: String,
    max_lines: usize,
    max_bytes: usize,
) -> (String, bool) {
    let all_lines: Vec<&str> = output.lines().collect();
    let total_lines = all_lines.len();
    let mut out = String::new();
    let mut kept_lines = 0usize;
    let mut truncated_by_bytes = false;
    let mut truncated_by_lines = false;
    let mut line_chars_trimmed = false;

    for raw in &all_lines {
        if kept_lines >= max_lines {
            truncated_by_lines = true;
            break;
        }
        let line = truncate_long_line(raw, MAX_OUTPUT_LINE_CHARS);
        if line.len() != raw.len() {
            line_chars_trimmed = true;
        }
        let needed = line.len() + usize::from(!out.is_empty());
        if kept_lines > 0 && out.len() + needed > max_bytes {
            truncated_by_bytes = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
        kept_lines += 1;
    }

    if truncated_by_lines || truncated_by_bytes {
        let reason = if truncated_by_bytes { "bytes" } else { "lines" };
        let footer = format_truncation_footer(&[
            ("shown", kept_lines.to_string()),
            ("total", total_lines.to_string()),
            ("reason", reason.to_string()),
        ]);
        let _ = writeln!(out, "\n\n{footer}");
        (out, true)
    } else if line_chars_trimmed {
        (out, false)
    } else {
        (output, false)
    }
}

pub(super) fn truncate_output_lines(output: String, max_lines: usize) -> String {
    truncate_output_with_flag(output, max_lines, MAX_TOOL_OUTPUT_BYTES).0
}

pub(super) fn compact_schema_json<T: JsonSchema>(include_repo: bool) -> Value {
    let raw = serde_json::to_value(schema_for!(T)).unwrap_or_else(|_| json!({ "type": "object" }));
    compact_schema_value(&raw, include_repo)
}

pub(super) fn compact_schema_value(schema: &Value, include_repo: bool) -> Value {
    let mut defs = Map::new();
    if let Some(obj) = schema.as_object() {
        for key in ["$defs", "definitions"] {
            if let Some(Value::Object(map)) = obj.get(key) {
                for (name, val) in map {
                    defs.insert(name.clone(), val.clone());
                }
            }
        }
    }

    let mut visited = HashSet::new();
    let mut compacted = compact_node(schema, &defs, &mut visited, 0, include_repo);

    if let Value::Object(ref mut obj) = compacted {
        obj.entry("type".to_string())
            .or_insert_with(|| json!("object"));
        obj.entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    } else {
        compacted = json!({
            "type": "object",
            "properties": {}
        });
    }

    compacted
}

fn extract_local_def_name(ref_str: &str) -> Option<&str> {
    ref_str
        .strip_prefix("#/$defs/")
        .or_else(|| ref_str.strip_prefix("#/definitions/"))
}

fn simplify_nullable_type(val: &Value) -> Value {
    if let Value::Array(items) = val
        && items.len() == 2
        && let (Some(a), Some(b)) = (items.first(), items.get(1))
    {
        if a.as_str() == Some("null") && b.is_string() {
            return b.clone();
        }
        if b.as_str() == Some("null") && a.is_string() {
            return a.clone();
        }
    }
    val.clone()
}

fn compact_node(
    node: &Value,
    defs: &Map<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
    include_repo: bool,
) -> Value {
    match node {
        Value::Object(obj) => {
            if depth < MAX_SCHEMA_REF_DEPTH
                && let Some(ref_str) = obj.get("$ref").and_then(Value::as_str)
                && let Some(def_name) = extract_local_def_name(ref_str)
                && let Some(target) = defs.get(def_name)
                && visited.insert(def_name.to_string())
            {
                let mut resolved = compact_node(target, defs, visited, depth + 1, include_repo);
                visited.remove(def_name);

                if let Value::Object(ref mut res_obj) = resolved {
                    for (k, v) in obj {
                        if should_strip_schema_key(k, v) || k == "$ref" {
                            continue;
                        }
                        let val = if k == "type" {
                            simplify_nullable_type(v)
                        } else if k == "properties" {
                            compact_properties(v, defs, visited, depth + 1, include_repo)
                        } else {
                            compact_node(v, defs, visited, depth + 1, include_repo)
                        };
                        res_obj.insert(k.clone(), val);
                    }
                }
                return resolved;
            }

            let mut out = Map::new();
            for (k, v) in obj {
                if should_strip_schema_key(k, v) {
                    continue;
                }
                let val = if k == "type" {
                    simplify_nullable_type(v)
                } else if k == "properties" {
                    compact_properties(v, defs, visited, depth + 1, include_repo)
                } else {
                    compact_node(v, defs, visited, depth + 1, include_repo)
                };
                out.insert(k.clone(), val);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| compact_node(item, defs, visited, depth + 1, include_repo))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn compact_properties(
    props: &Value,
    defs: &Map<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
    include_repo: bool,
) -> Value {
    let Some(map) = props.as_object() else {
        return compact_node(props, defs, visited, depth, include_repo);
    };
    let mut out = Map::new();
    for (k, v) in map {
        if !include_repo && k == "repo" {
            continue;
        }
        out.insert(
            k.clone(),
            compact_node(v, defs, visited, depth + 1, include_repo),
        );
    }
    Value::Object(out)
}

fn should_strip_schema_key(key: &str, val: &Value) -> bool {
    if matches!(
        key,
        "$schema" | "$defs" | "definitions" | "title" | "format"
    ) {
        return true;
    }
    if key == "default" && val.is_null() {
        return true;
    }
    if key == "minimum" && val.as_u64() == Some(0) {
        return true;
    }
    false
}
