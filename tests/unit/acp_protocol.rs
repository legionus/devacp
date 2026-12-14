// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn parses_real_agy_initialize_and_session_new() {
    let init_json = r#"{
        "protocolVersion": 1,
        "agentCapabilities": {"loadSession": true},
        "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
        "authMethods": [{"id": "oauth-personal", "name": "Log in with Google", "description": "Log in"}]
    }"#;
    let init: InitializeResult = serde_json::from_str(init_json).unwrap();
    assert_eq!(init.protocol_version, 1);
    assert_eq!(init.agent_info.unwrap().name, "Antigravity ACP Server");

    let sess_json = r#"{
        "sessionId": "abc-123",
        "models": {
            "availableModels": [{"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"}],
            "currentModelId": "gemini-4-neon-high"
        },
        "modes": {
            "currentModeId": "default",
            "availableModes": [{"id": "default", "name": "Default", "description": "Ask"}]
        },
        "configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "gemini-4-neon", "options": [{"value": "gemini-4-neon", "name": "Gemini 4 Neon"}]}
        ]
    }"#;
    let sess: SessionNewResult = serde_json::from_str(sess_json).unwrap();
    assert_eq!(sess.session_id, "abc-123");
    assert_eq!(
        sess.models.unwrap().current_model_id.as_deref(),
        Some("gemini-4-neon-high")
    );
    assert_eq!(
        sess.modes.unwrap().current_mode_id.as_deref(),
        Some("default")
    );
}

#[test]
fn parses_session_updates_and_permission_request() {
    let msg = serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "OK"}
    });
    match SessionUpdate::parse(&msg) {
        SessionUpdate::AgentMessageChunk(t) => assert_eq!(t, "OK"),
        other => panic!("Unexpected update: {other:?}"),
    }

    let usage = serde_json::json!({
        "sessionUpdate": "usage_update",
        "used": 9299,
        "size": 1048576
    });
    match SessionUpdate::parse(&usage) {
        SessionUpdate::UsageUpdate { used, size } => {
            assert_eq!(used, 9299);
            assert_eq!(size, 1048576);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let perm_json = r#"{
        "sessionId": "s1",
        "toolCall": {"toolCallId": "tc1", "title": "Run shell command", "kind": "execute", "rawInput": {"command": "ls"}},
        "options": [{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}]
    }"#;
    let perm: PermissionRequestParams = serde_json::from_str(perm_json).unwrap();
    assert_eq!(perm.tool_call.title.as_deref(), Some("Run shell command"));
    assert_eq!(perm.tool_call.kind.as_deref(), Some("execute"));
    assert_eq!(perm.options[0].option_id, "allow-once");
}

#[test]
fn resolves_models_and_modes_from_config_options_like_opencode() {
    let sess_json = r#"{
        "sessionId": "ses_opencode_1",
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "opencode/big-pickle",
                "options": [
                    {"value": "opencode/big-pickle", "name": "OpenCode / Big Pickle"},
                    {"value": "opencode/deepseek-v4.1-flash-free", "name": "OpenCode / DeepSeek V4.1 Flash Free"}
                ]
            },
            {
                "id": "mode",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "build",
                "options": [
                    {"value": "build", "name": "Build", "description": "Default build mode"},
                    {"value": "plan", "name": "Plan", "description": "Planning mode"}
                ]
            }
        ]
    }"#;
    let sess: SessionNewResult = serde_json::from_str(sess_json).unwrap();
    assert!(sess.models.is_none());
    assert!(sess.modes.is_none());

    let (cur_mode, modes) = sess.resolved_modes();
    assert_eq!(cur_mode, "build");
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[1].id, "plan");

    let (cur_model, models) = sess.resolved_models();
    assert_eq!(cur_model, "opencode/big-pickle");
    assert_eq!(models.len(), 2);
    assert_eq!(models[1].model_id, "opencode/deepseek-v4.1-flash-free");
}

#[test]
fn detects_http_mcp_capability_and_serializes_http_server() {
    let init_with_http: InitializeResult = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {"mcpCapabilities": {"http": true, "sse": false}}
        }"#,
    )
    .unwrap();
    assert!(init_with_http.supports_http_mcp());

    let init_without_http: InitializeResult = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": true}
        }"#,
    )
    .unwrap();
    assert!(!init_without_http.supports_http_mcp());

    let cfg = McpServerConfig::Http(McpServerHttp {
        transport_type: "http".into(),
        name: "devacp-repo".into(),
        url: "http://127.0.0.1:12345/mcp".into(),
        headers: vec![McpHttpHeader {
            name: "Authorization".into(),
            value: "Bearer tok".into(),
        }],
    });
    let val = serde_json::to_value(cfg).unwrap();
    assert_eq!(val["type"], "http");
    assert_eq!(val["url"], "http://127.0.0.1:12345/mcp");
    assert_eq!(val["headers"][0]["name"], "Authorization");
}

#[test]
fn detects_load_session_and_session_delete_capabilities() {
    let opencode_init: InitializeResult = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {
                    "list": {},
                    "delete": {},
                    "resume": {}
                }
            }
        }"#,
    )
    .unwrap();
    assert!(opencode_init.supports_load_session());
    assert!(opencode_init.supports_session_delete());

    let agy_init: InitializeResult = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": true}
        }"#,
    )
    .unwrap();
    assert!(agy_init.supports_load_session());
    assert!(!agy_init.supports_session_delete());

    let disabled_delete: InitializeResult = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": false,
                "sessionCapabilities": {"delete": false}
            }
        }"#,
    )
    .unwrap();
    assert!(!disabled_delete.supports_load_session());
    assert!(!disabled_delete.supports_session_delete());
}
