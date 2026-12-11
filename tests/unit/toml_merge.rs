// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn merges_nested_tables_and_preserves_untouched_keys() {
    let mut base: toml::Table = toml::from_str(
        r#"
default_agent = "agy"

[mcp]
enabled = true
max_search_matches = 50
max_tree_entries = 200

[agents.agy]
command = "agy"
args = ["acp"]
"#,
    )
    .unwrap();

    let overlay: toml::Table = toml::from_str(
        r#"
default_agent = "opencode"

[mcp]
max_search_matches = 25

[agents.custom]
command = "custom-acp"
args = ["--stdio"]
"#,
    )
    .unwrap();

    merge_toml_tables(&mut base, overlay);

    assert_eq!(base["default_agent"].as_str(), Some("opencode"));
    let mcp = base["mcp"].as_table().unwrap();
    assert_eq!(mcp["enabled"].as_bool(), Some(true));
    assert_eq!(mcp["max_search_matches"].as_integer(), Some(25));
    assert_eq!(mcp["max_tree_entries"].as_integer(), Some(200));

    let agents = base["agents"].as_table().unwrap();
    assert!(agents.contains_key("agy"));
    assert!(agents.contains_key("custom"));
}

#[test]
fn overwrites_arrays_and_mismatched_types() {
    let mut base: toml::Table = toml::from_str(
        r#"
items = ["a", "b"]

[section]
key = "val"
"#,
    )
    .unwrap();

    let overlay: toml::Table = toml::from_str(
        r#"
items = ["c"]
section = "scalar"
"#,
    )
    .unwrap();

    merge_toml_tables(&mut base, overlay);

    let items = base["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_str(), Some("c"));
    assert_eq!(base["section"].as_str(), Some("scalar"));
}

#[test]
fn handles_empty_base_and_empty_overlay() {
    let mut empty = toml::Table::new();
    let overlay: toml::Table = toml::from_str("a = 1\n").unwrap();
    merge_toml_tables(&mut empty, overlay);
    assert_eq!(empty["a"].as_integer(), Some(1));

    let mut non_empty: toml::Table = toml::from_str("b = 2\n").unwrap();
    merge_toml_tables(&mut non_empty, toml::Table::new());
    assert_eq!(non_empty["b"].as_integer(), Some(2));
}
