// SPDX-License-Identifier: GPL-2.0-or-later

//! JSON Schema normalizer for compact tool definitions passed to Ollama.

use serde_json::{Map, Value, json};
use std::collections::HashSet;

const MAX_REF_DEPTH: usize = 16;

/// Inline local `$ref` (`#/$defs/...`, `#/definitions/...`), strip noisy
/// metadata (`$schema`, `$defs`, `definitions`, `title`), and ensure the top
/// level is a JSON object schema with a `properties` map.
pub(crate) fn normalize_tool_schema(schema: &Value) -> Value {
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
    let mut normalized = resolve_node(schema, &defs, &mut visited, 0);

    if let Value::Object(ref mut obj) = normalized {
        obj.remove("$schema");
        obj.remove("$defs");
        obj.remove("definitions");
        obj.remove("title");
        obj.entry("type".to_string())
            .or_insert_with(|| json!("object"));
        obj.entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    } else {
        normalized = json!({
            "type": "object",
            "properties": {}
        });
    }

    normalized
}

fn extract_local_def_name(ref_str: &str) -> Option<&str> {
    ref_str
        .strip_prefix("#/$defs/")
        .or_else(|| ref_str.strip_prefix("#/definitions/"))
}

fn resolve_node(
    node: &Value,
    defs: &Map<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) -> Value {
    match node {
        Value::Object(obj) => {
            if depth < MAX_REF_DEPTH
                && let Some(ref_str) = obj.get("$ref").and_then(Value::as_str)
                && let Some(def_name) = extract_local_def_name(ref_str)
                && let Some(target) = defs.get(def_name)
                && visited.insert(def_name.to_string())
            {
                let mut resolved = resolve_node(target, defs, visited, depth + 1);
                visited.remove(def_name);

                // Preserve sibling keywords like `description` on the referencing node.
                if let Value::Object(ref mut res_obj) = resolved {
                    for (k, v) in obj {
                        if k == "$ref" || k == "title" {
                            continue;
                        }
                        res_obj.insert(k.clone(), resolve_node(v, defs, visited, depth + 1));
                    }
                }
                return resolved;
            }

            let mut out = Map::new();
            for (k, v) in obj {
                if k == "$schema" || k == "$defs" || k == "definitions" || k == "title" {
                    continue;
                }
                out.insert(k.clone(), resolve_node(v, defs, visited, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_node(item, defs, visited, depth + 1))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_schema.rs"]
mod tests;
