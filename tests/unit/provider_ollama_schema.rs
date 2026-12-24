// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use serde_json::json;

#[test]
fn normalize_inlines_defs_and_strips_noise() {
    let raw = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "RepoSearchArgs",
        "type": "object",
        "$defs": {
            "Mode": {
                "title": "Mode",
                "type": "string",
                "enum": ["literal", "regex"]
            }
        },
        "properties": {
            "pattern": { "type": "string", "title": "Pattern" },
            "mode": {
                "$ref": "#/$defs/Mode",
                "description": "Search mode"
            }
        },
        "required": ["pattern"]
    });

    let norm = normalize_tool_schema(&raw);
    assert!(norm.get("$schema").is_none());
    assert!(norm.get("$defs").is_none());
    assert!(norm.get("title").is_none());
    assert_eq!(norm["type"], "object");
    assert_eq!(norm["properties"]["mode"]["type"], "string");
    assert_eq!(
        norm["properties"]["mode"]["enum"],
        json!(["literal", "regex"])
    );
    assert_eq!(norm["properties"]["mode"]["description"], "Search mode");
    assert!(norm["properties"]["pattern"].get("title").is_none());
}

#[test]
fn normalize_handles_cyclic_refs_without_stack_overflow() {
    let raw = json!({
        "type": "object",
        "definitions": {
            "Node": {
                "type": "object",
                "properties": {
                    "next": { "$ref": "#/definitions/Node" }
                }
            }
        },
        "properties": {
            "root": { "$ref": "#/definitions/Node" }
        }
    });

    let norm = normalize_tool_schema(&raw);
    assert_eq!(norm["properties"]["root"]["type"], "object");
    assert!(norm.get("definitions").is_none());
}

#[test]
fn normalize_non_object_defaults_to_empty_object_schema() {
    let norm = normalize_tool_schema(&json!("invalid"));
    assert_eq!(norm, json!({ "type": "object", "properties": {} }));
}
