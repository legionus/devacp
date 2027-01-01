// SPDX-License-Identifier: GPL-2.0-or-later

//! JSON Schema compaction helpers for embedded `devacp-repo` MCP tool descriptors.

use schemars::{JsonSchema, schema_for};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const MAX_SCHEMA_REF_DEPTH: usize = 16;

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
