// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn default_config_resolves_agy() {
    let cfg = AppConfig::default();
    let (name, preset) = cfg.resolve_agent(None, None).unwrap();
    assert_eq!(name, "agy");
    assert_eq!(preset.command, "agy");
    assert_eq!(preset.args, vec!["acp"]);
}

#[test]
fn resolve_agent_cmd_with_quotes() {
    let cfg = AppConfig::default();
    let (name, preset) = cfg
        .resolve_agent(None, Some(r#"my-agent --flag "hello world" 'x y'"#))
        .unwrap();
    assert_eq!(name, "my-agent");
    assert_eq!(preset.command, "my-agent");
    assert_eq!(preset.args, vec!["--flag", "hello world", "x y"]);
}

#[test]
fn parse_toml_and_merge_defaults() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
default_agent = "custom"

[mcp]
enabled = false
transport = "http"
bind = "0.0.0.0:9090"
advertise_url = "http://host.containers.internal:{port}/mcp"
max_search_matches = 25

[agents.custom]
command = "custom-acp"
args = ["--stdio"]
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(tmp.path()).unwrap();
    assert_eq!(cfg.default_agent, "custom");
    assert!(!cfg.mcp.enabled);
    assert_eq!(cfg.mcp.transport, McpTransportMode::Http);
    assert_eq!(cfg.mcp.bind, "0.0.0.0:9090");
    assert_eq!(
        cfg.mcp.advertise_url.as_deref(),
        Some("http://host.containers.internal:{port}/mcp")
    );
    assert_eq!(cfg.mcp.max_search_matches, 25);
    assert_eq!(cfg.mcp.max_tree_entries, 200);
    assert!(cfg.agents.contains_key("agy"));
    let (_, preset) = cfg.resolve_agent(None, None).unwrap();
    assert_eq!(preset.command, "custom-acp");
    assert_eq!(preset.args, vec!["--stdio"]);
}
