// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::*;
use serde_json::json;

#[test]
fn parses_real_agy_initialize_and_session_new() {
    let init_val: Value = serde_json::from_str(
        r#"{
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": true},
            "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
            "authMethods": [{"id": "oauth-personal", "name": "Log in with Google", "description": "Log in"}]
        }"#,
    )
    .unwrap();
    let (ver, init) = decode_initialize(init_val).unwrap();
    assert_eq!(ver, AcpVersion::V1);
    assert_eq!(init.protocol_version, 1);
    assert_eq!(
        init.agent_info.as_ref().unwrap().name,
        "Antigravity ACP Server"
    );
    assert_eq!(init.auth_methods.len(), 1);
    assert_eq!(init.auth_methods[0].id, "oauth-personal");
    assert_eq!(init.auth_methods[0].name, "Log in with Google");
    assert_eq!(init.auth_methods[0].description.as_deref(), Some("Log in"));
    assert!(init.supports_load_session());

    let sess_val: Value = serde_json::from_str(
        r#"{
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
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(sess.session_id, "abc-123");
    assert_eq!(sess.current_model, "gemini-4-neon-high");
    assert_eq!(sess.current_mode, "default");
}

#[test]
fn parses_session_updates_and_permission_request() {
    let msg = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "OK"}
    });
    match parse_session_update(&msg) {
        SessionUpdate::AgentMessageChunk(t) => assert_eq!(t, "OK"),
        other => panic!("Unexpected update: {other:?}"),
    }

    let usage = json!({
        "sessionUpdate": "usage_update",
        "used": 9299,
        "size": 1048576
    });
    match parse_session_update(&usage) {
        SessionUpdate::UsageUpdate {
            used, size, cost, ..
        } => {
            assert_eq!(used, Some(9299));
            assert_eq!(size, Some(1048576));
            assert_eq!(cost, None);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let perm_json = r#"{
        "sessionId": "s1",
        "toolCall": {"toolCallId": "tc1", "title": "Run shell command", "kind": "execute", "rawInput": {"command": "ls"}},
        "options": [{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}]
    }"#;
    let perm: PermissionRequestParams = serde_json::from_str(perm_json).unwrap();
    assert_eq!(perm.session_id.as_deref(), Some("s1"));
    assert_eq!(perm.tool_call.title.as_deref(), Some("Run shell command"));
    assert_eq!(perm.tool_call.kind.as_deref(), Some("execute"));
    assert_eq!(perm.options[0].option_id, "allow-once");

    let perm_no_sid: PermissionRequestParams =
        serde_json::from_str(r#"{"toolCall": {"title": "Read"}, "options": []}"#).unwrap();
    assert_eq!(perm_no_sid.session_id, None);
}

#[test]
fn resolves_models_and_modes_from_config_options_like_opencode() {
    let sess_val: Value = serde_json::from_str(
        r#"{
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
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(sess.current_mode, "build");
    assert_eq!(sess.available_modes.len(), 2);
    assert_eq!(sess.available_modes[1].id, "plan");

    assert_eq!(sess.current_model, "opencode/big-pickle");
    assert_eq!(sess.available_models.len(), 2);
    assert_eq!(
        sess.available_models[1].model_id,
        "opencode/deepseek-v4.1-flash-free"
    );
}

#[test]
fn detects_http_mcp_capability_and_serializes_mcp_servers() {
    let (_, init_with_http) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {"mcpCapabilities": {"http": true, "sse": false}}
    }))
    .unwrap();
    assert!(init_with_http.supports_http_mcp());
    assert!(!init_with_http.agent_capabilities.mcp.sse);

    let (_, init_without_http) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {"loadSession": true}
    }))
    .unwrap();
    assert!(!init_without_http.supports_http_mcp());

    let http_val = serde_json::to_value(encode_mcp_server(McpServerSpec::Http {
        name: "devacp-repo".into(),
        url: "http://127.0.0.1:12345/mcp".into(),
        headers: vec![McpHttpHeader {
            name: "Authorization".into(),
            value: "Bearer tok".into(),
        }],
    }))
    .unwrap();
    assert_eq!(http_val["type"], "http");
    assert_eq!(http_val["url"], "http://127.0.0.1:12345/mcp");
    assert_eq!(http_val["headers"][0]["name"], "Authorization");

    let stdio_val = serde_json::to_value(encode_mcp_server(McpServerSpec::Stdio {
        name: "devacp-repo".into(),
        command: "/usr/bin/devacp".into(),
        args: vec!["mcp-serve".into()],
    }))
    .unwrap();
    assert!(stdio_val.get("type").is_none());
    assert_eq!(stdio_val["command"], "/usr/bin/devacp");
    assert_eq!(stdio_val["env"], json!([]));
}

#[test]
fn parses_typed_agent_capabilities_and_summary_labels() {
    let (_, opencode_init) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "mcpCapabilities": {"http": true, "sse": true},
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "sessionCapabilities": {
                "list": {},
                "fork": true,
                "resume": {},
                "close": null,
                "delete": {},
                "title": false
            }
        }
    }))
    .unwrap();
    assert!(opencode_init.supports_load_session());
    assert!(opencode_init.supports_http_mcp());
    assert!(opencode_init.supports_session_delete());
    assert_eq!(
        opencode_init.agent_capabilities,
        AgentCapabilities {
            load_session: true,
            mcp: McpCapabilities {
                http: true,
                sse: true,
            },
            prompt: PromptCapabilities {
                image: true,
                audio: false,
                embedded_context: true,
            },
            session: SessionCapabilities {
                list: true,
                fork: true,
                resume: true,
                close: false,
                delete: true,
                title: false,
            },
            quota: false,
        }
    );
    assert_eq!(
        opencode_init.agent_capabilities.summary_labels(),
        vec![
            "loadSession",
            "mcp.http",
            "mcp.sse",
            "prompt.image",
            "prompt.embeddedContext",
            "session.list",
            "session.fork",
            "session.resume",
            "session.delete",
        ]
    );

    let (_, agy_init) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {"loadSession": true}
    }))
    .unwrap();
    assert!(agy_init.supports_load_session());
    assert!(!agy_init.supports_session_delete());

    let (_, disabled) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": false,
            "sessionCapabilities": {"delete": false}
        }
    }))
    .unwrap();
    assert!(!disabled.supports_load_session());
    assert!(!disabled.supports_session_delete());
    assert!(disabled.agent_capabilities.summary_labels().is_empty());
}

#[test]
fn parses_tolerant_usage_updates_and_prompt_result_usage() {
    let float_usage = json!({
        "sessionUpdate": "usage_update",
        "used": 14388.0,
        "size": 65536.0
    });
    match parse_session_update(&float_usage) {
        SessionUpdate::UsageUpdate { used, size, .. } => {
            assert_eq!(used, Some(14388));
            assert_eq!(size, Some(65536));
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let partial_usage = json!({
        "sessionUpdate": "usage_update",
        "used": 2048
    });
    match parse_session_update(&partial_usage) {
        SessionUpdate::UsageUpdate { used, size, .. } => {
            assert_eq!(used, Some(2048));
            assert_eq!(size, None);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let invalid_usage = json!({
        "sessionUpdate": "usage_update",
        "used": -5,
        "size": "unknown"
    });
    match parse_session_update(&invalid_usage) {
        SessionUpdate::UsageUpdate { used, size, .. } => {
            assert_eq!(used, None);
            assert_eq!(size, None);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let with_total = decode_prompt_result(json!({
        "stopReason": "end_turn",
        "usage": {
            "totalTokens": 53000,
            "inputTokens": 35000,
            "outputTokens": 2000,
            "cachedReadTokens": 15000,
            "thoughtTokens": 1000
        }
    }))
    .unwrap();
    assert_eq!(
        with_total
            .usage
            .as_ref()
            .and_then(PromptUsage::fallback_used_tokens),
        Some(53000)
    );

    let without_total = decode_prompt_result(json!({
        "stopReason": "end_turn",
        "usage": {
            "totalTokens": null,
            "inputTokens": 1000.0,
            "cachedReadTokens": 500,
            "cachedWriteTokens": 200,
            "outputTokens": 300,
            "thoughtTokens": -1
        }
    }))
    .unwrap();
    assert_eq!(
        without_total
            .usage
            .as_ref()
            .and_then(PromptUsage::fallback_used_tokens),
        Some(2000)
    );

    let legacy = decode_prompt_result(json!({"stopReason": "end_turn"})).unwrap();
    assert_eq!(legacy.stop_reason, "end_turn");
    assert!(legacy.usage.is_none());
}

#[test]
fn parses_auth_methods_serializes_authenticate_and_detects_auth_required() {
    let method: AuthMethod =
        serde_json::from_str(r#"{"methodId": "api_key", "name": "API Key"}"#).unwrap();
    assert_eq!(method.id, "api_key");
    assert_eq!(method.name, "API Key");
    assert_eq!(method.description, None);

    let (auth_method, req) = encode_authenticate("oauth-personal".into());
    assert_eq!(auth_method, "authenticate");
    assert_eq!(req, json!({"methodId": "oauth-personal"}));

    let auth_err = anyhow::Error::new(AcpRpcError {
        method: "session/new".into(),
        error: JsonRpcError {
            code: -32000,
            message: "Authentication required".into(),
            data: None,
        },
    });
    assert!(is_auth_required_error(&auth_err));

    let other_err = anyhow::Error::new(AcpRpcError {
        method: "session/new".into(),
        error: JsonRpcError {
            code: -32000,
            message: "ACP agent closed connection".into(),
            data: None,
        },
    });
    assert!(!is_auth_required_error(&other_err));
}

#[test]
fn resolves_mcp_tool_title_from_name_meta_or_wrapped_title() {
    let by_name = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-1",
        "title": "Editing src/main.rs",
        "name": "mcp__devacp-repo__repo_edit",
        "kind": "edit",
        "status": "in_progress"
    });
    match parse_session_update(&by_name) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_edit"),
        other => panic!("Unexpected update: {other:?}"),
    }

    let by_meta = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-2",
        "title": "Searching repo",
        "_meta": { "claudeCode": { "toolName": "devacp-repo_repo_search" } }
    });
    match parse_session_update(&by_meta) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_search"),
        other => panic!("Unexpected update: {other:?}"),
    }

    let update_meta = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tc-3",
        "status": "completed",
        "_meta": { "toolName": "MCP Tool sandbox_exec" }
    });
    match parse_session_update(&update_meta) {
        SessionUpdate::ToolCallUpdate { title, .. } => {
            assert_eq!(title.as_deref(), Some("sandbox_exec"));
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let wrapped_title = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-4",
        "title": "MCP Tool repo_read"
    });
    match parse_session_update(&wrapped_title) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_read"),
        other => panic!("Unexpected update: {other:?}"),
    }

    let non_mcp = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-5",
        "title": "Run cargo test",
        "name": "bash",
        "_meta": { "claudeCode": { "toolName": "Bash" } }
    });
    match parse_session_update(&non_mcp) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "Run cargo test"),
        other => panic!("Unexpected update: {other:?}"),
    }
}

#[test]
fn parses_tool_call_locations_diff_content_and_mime_types() {
    let call = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-diff",
        "title": "Edit src/lib.rs",
        "kind": "edit",
        "status": "completed",
        "locations": [
            { "path": "src/lib.rs", "line": 42 },
            { "path": "src/main.rs" }
        ],
        "content": [
            {
                "type": "diff",
                "path": "src/lib.rs",
                "oldText": "let x = 1;\n",
                "newText": "let x = 2;\n"
            },
            {
                "type": "image",
                "mimeType": "image/png",
                "data": "AAA="
            },
            {
                "type": "resource_link",
                "uri": "file:///tmp/out.json",
                "mimeType": "application/json"
            }
        ]
    });

    match parse_session_update(&call) {
        SessionUpdate::ToolCall {
            text_content,
            locations,
            diffs,
            mime_types,
            ..
        } => {
            assert_eq!(
                locations,
                vec![
                    ToolCallLocation {
                        path: "src/lib.rs".into(),
                        line: Some(42),
                    },
                    ToolCallLocation {
                        path: "src/main.rs".into(),
                        line: None,
                    },
                ]
            );
            assert_eq!(
                diffs,
                vec![AcpDiffContent {
                    path: "src/lib.rs".into(),
                    old_text: Some("let x = 1;\n".into()),
                    new_text: "let x = 2;\n".into(),
                }]
            );
            assert!(
                text_content
                    .as_deref()
                    .is_some_and(|t| t.contains("[diff: src/lib.rs]"))
            );
            assert_eq!(
                mime_types,
                vec!["image/png".to_string(), "application/json".to_string()]
            );
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tc-diff",
        "status": "completed",
        "locations": [{ "path": "diagram.svg" }],
        "content": [
            { "type": "content", "content": { "type": "text", "text": "rendered chart" } },
            { "type": "resource", "resource": { "uri": "file:///diagram.svg", "mimeType": "image/svg+xml" } },
            { "type": "audio", "mimeType": "audio/wav" }
        ]
    });

    match parse_session_update(&update) {
        SessionUpdate::ToolCallUpdate {
            text_content,
            locations,
            diffs,
            mime_types,
            ..
        } => {
            assert_eq!(
                text_content.as_deref(),
                Some("rendered chart\n[resource: image/svg+xml]\n[audio: audio/wav]")
            );
            assert_eq!(
                locations,
                vec![ToolCallLocation {
                    path: "diagram.svg".into(),
                    line: None,
                }]
            );
            assert!(diffs.is_empty());
            assert_eq!(
                mime_types,
                vec!["image/svg+xml".to_string(), "audio/wav".to_string()]
            );
        }
        other => panic!("Unexpected update: {other:?}"),
    }
}

#[test]
fn client_info_serializes_optional_title_and_agent_info_prefers_title() {
    let with_title = serde_json::to_value(ClientInfo {
        name: "devacp".into(),
        title: Some("devacp".into()),
        version: "0.1.0".into(),
    })
    .unwrap();
    assert_eq!(
        with_title,
        json!({"name": "devacp", "title": "devacp", "version": "0.1.0"})
    );

    let without_title = serde_json::to_value(ClientInfo {
        name: "devacp".into(),
        title: None,
        version: "0.1.0".into(),
    })
    .unwrap();
    assert!(without_title.get("title").is_none());

    let preferred = AgentInfo {
        name: "opencode".into(),
        title: Some("OpenCode\x1b[32m ACP".into()),
        version: None,
    };
    assert_eq!(preferred.display_name().as_deref(), Some("OpenCode ACP"));

    let blank_title = AgentInfo {
        name: "agy\ncli".into(),
        title: Some(" \x1b[0m ".into()),
        version: None,
    };
    assert_eq!(blank_title.display_name().as_deref(), Some("agy cli"));

    let empty_both = AgentInfo {
        name: "\x1b[31m".into(),
        title: None,
        version: None,
    };
    assert_eq!(empty_both.display_name(), None);
}

#[test]
fn validates_supported_protocol_version_and_rejects_incompatible() {
    let (ver, v1) = decode_initialize(json!({"protocolVersion": 1})).unwrap();
    assert_eq!(ver, AcpVersion::V1);
    assert_eq!(v1.protocol_version, 1);

    for bad_ver in [0_u32, 99_u32] {
        let err = decode_initialize(json!({"protocolVersion": bad_ver})).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&bad_ver.to_string()), "got: {msg}");
        assert!(msg.contains("supported: [1, 2]"), "got: {msg}");
    }
}

#[test]
fn json_rpc_error_formats_sanitized_bounded_data_and_detects_acp_codes() {
    let no_data = JsonRpcError {
        code: -32601,
        message: "Method not found".into(),
        data: None,
    };
    assert_eq!(
        no_data.to_string(),
        "JSON-RPC error -32601: Method not found"
    );

    let null_data = JsonRpcError {
        code: -32601,
        message: "Method not found".into(),
        data: Some(Value::Null),
    };
    assert_eq!(
        null_data.to_string(),
        "JSON-RPC error -32601: Method not found"
    );

    let long_str = format!("\x1b[31m{}\x1b[0m", "x".repeat(300));
    let str_data = JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(Value::String(long_str)),
    };
    let rendered = str_data.to_string();
    assert!(!rendered.contains('\x1b'));
    assert!(rendered.contains("..."));
    assert!(rendered.len() < 320);

    let obj_data = JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(json!({"reason": "authentication_required"})),
    };
    assert!(obj_data.to_string().contains("authentication_required"));

    let auth_by_data = anyhow::Error::new(AcpRpcError {
        method: "session/new".into(),
        error: obj_data,
    });
    assert!(is_auth_required_error(&auth_by_data));
    assert!(!is_resource_not_found_error(&auth_by_data));

    let auth_bool_true = anyhow::Error::new(JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(json!({"authRequired": true})),
    });
    assert!(is_auth_required_error(&auth_bool_true));

    let auth_bool_false = anyhow::Error::new(JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(json!({"authRequired": false})),
    });
    assert!(!is_auth_required_error(&auth_bool_false));

    let auth_string_data = anyhow::Error::new(JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(Value::String("Sign in required".into())),
    });
    assert!(is_auth_required_error(&auth_string_data));

    let not_found = anyhow::Error::new(AcpRpcError {
        method: "session/load".into(),
        error: JsonRpcError {
            code: ACP_ERROR_RESOURCE_NOT_FOUND,
            message: "Session missing".into(),
            data: Some(json!({"authRequired": true})),
        },
    });
    assert!(!is_auth_required_error(&not_found));
    assert!(is_resource_not_found_error(&not_found));

    let not_found_other = anyhow::Error::new(JsonRpcError {
        code: -32601,
        message: "Method not found".into(),
        data: None,
    });
    assert!(!is_resource_not_found_error(&not_found_other));
}

#[test]
fn parses_flat_grouped_and_boolean_session_config_options() {
    let sess_val: Value = serde_json::from_str(
        r#"{
            "sessionId": "s1",
            "configOptions": [
                {
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "build",
                    "options": [
                        {"value": "build", "name": "Build"},
                        {"value": "plan", "name": "Plan", "description": "Planning"}
                    ]
                },
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-sonnet",
                    "options": [
                        {"group": "anthropic", "name": "Anthropic", "options": [
                            {"value": "claude-haiku", "name": "Haiku", "description": "Fast model"},
                            {"value": "claude-sonnet", "name": "Sonnet", "description": null}
                        ]},
                        {"group": "openai", "name": "OpenAI", "options": [
                            {"value": "gpt-5", "name": "GPT-5"}
                        ]}
                    ]
                },
                {
                    "id": "thinking",
                    "name": "Thinking level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "high",
                    "options": [
                        {"group": "reasoning", "name": "Reasoning", "options": [
                            {"value": "low", "name": "Low"},
                            {"value": "high", "name": "High"}
                        ]},
                        {"group": "off", "name": "Off", "options": [
                            {"value": "none", "name": "None"}
                        ]}
                    ]
                },
                {
                    "id": "autoApprove",
                    "name": "Auto-approve edits",
                    "category": "behavior",
                    "type": "boolean",
                    "currentValue": true
                },
                {
                    "id": "legacy",
                    "name": "Legacy option",
                    "type": "weird-type",
                    "currentValue": 42,
                    "options": [null, {"value": "ok", "name": "Ok"}]
                }
            ]
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(sess.config_options.len(), 5);

    let mode = &sess.config_options[0];
    assert_eq!(mode.name, "Mode");
    assert!(!mode.is_boolean());
    assert_eq!(
        mode.current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_str),
        Some("build")
    );
    assert_eq!(
        mode.select_options()
            .next()
            .and_then(|o| o.description.as_deref()),
        None
    );
    assert_eq!(
        mode.select_options()
            .nth(1)
            .and_then(|o| o.description.as_deref()),
        Some("Planning")
    );
    assert_eq!(mode.select_options().count(), 2);

    assert_eq!(sess.current_mode, "build");
    assert_eq!(
        sess.available_modes
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["build", "plan"]
    );

    let model = &sess.config_options[1];
    assert!(!model.is_boolean());
    assert_eq!(sess.current_model, "claude-sonnet");
    assert_eq!(
        sess.available_models
            .iter()
            .map(|m| (m.model_id.as_str(), m.description.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("claude-haiku", Some("Fast model")),
            ("claude-sonnet", None),
            ("gpt-5", None),
        ]
    );

    let thinking = &sess.config_options[2];
    assert!(!thinking.is_boolean());
    let groups: Vec<Option<&str>> = thinking
        .options
        .iter()
        .map(|entry| match entry {
            SessionConfigOptionEntry::Group(g) => g.display_name(),
            SessionConfigOptionEntry::Option(_) => None,
        })
        .collect();
    assert_eq!(groups, vec![Some("Reasoning"), Some("Off")]);
    let flat: Vec<&str> = thinking
        .select_options()
        .map(|o| o.value.as_str())
        .collect();
    assert_eq!(flat, vec!["low", "high", "none"]);

    let boolean = &sess.config_options[3];
    assert!(boolean.is_boolean());
    assert!(boolean.options.is_empty());
    assert_eq!(boolean.current_value, Some(ConfigOptionValue::Bool(true)));
    assert_eq!(
        boolean
            .current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_str),
        None
    );

    let legacy = &sess.config_options[4];
    assert!(!legacy.is_boolean());
    assert_eq!(
        legacy
            .current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_str),
        Some("42")
    );
    assert_eq!(legacy.select_options().count(), 1);
    assert_eq!(legacy.description, None);
}

#[test]
fn tolerates_null_and_non_scalar_config_option_fields() {
    let sess_val: Value = serde_json::from_str(
        r#"{
            "sessionId": "s1",
            "configOptions": [
                {
                    "id": "opt-null-type",
                    "name": null,
                    "description": 123,
                    "category": 99,
                    "type": null,
                    "currentValue": null,
                    "options": [
                        {"group": 123, "name": null, "options": [{"value": "v", "name": null}]}
                    ]
                },
                {
                    "id": "opt-num-type",
                    "type": 123,
                    "currentValue": {"nested": 1}
                },
                {
                    "id": "opt-arr-val",
                    "currentValue": [1, 2]
                },
                {
                    "id": "opt-num-val",
                    "currentValue": 42
                }
            ]
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(sess.config_options.len(), 4);

    let opt0 = &sess.config_options[0];
    assert_eq!(opt0.id, "opt-null-type");
    assert_eq!(opt0.name, "");
    assert_eq!(opt0.description, None);
    assert_eq!(opt0.category, None);
    assert_eq!(opt0.option_type, ConfigOptionType::Other);
    assert_eq!(opt0.current_value, None);
    assert_eq!(opt0.options.len(), 1);
    match &opt0.options[0] {
        SessionConfigOptionEntry::Group(g) => {
            assert_eq!(g.group, None);
            assert_eq!(g.name, "");
            assert_eq!(g.options.len(), 1);
            assert_eq!(g.options[0].value, "v");
            assert_eq!(g.options[0].name, "");
        }
        other => panic!("Expected group, got: {other:?}"),
    }

    let opt1 = &sess.config_options[1];
    assert_eq!(opt1.option_type, ConfigOptionType::Other);
    assert_eq!(opt1.current_value, None);

    let opt2 = &sess.config_options[2];
    assert_eq!(opt2.current_value, None);

    let opt3 = &sess.config_options[3];
    assert_eq!(
        opt3.current_value
            .as_ref()
            .and_then(ConfigOptionValue::as_str),
        Some("42")
    );
}

#[test]
fn tolerates_broken_config_options_in_session_new_and_updates() {
    let sess_val: Value = serde_json::from_str(
        r#"{
            "sessionId": "s1",
            "configOptions": [
                {"id": "mode", "category": "mode", "type": "boolean", "currentValue": true},
                {"id": "bool_model", "category": "model", "type": "boolean", "currentValue": false},
                {"id": "mode", "category": "mode", "currentValue": "build",
                 "options": [{"value": "build", "name": "Build"}]},
                {},
                {"category": "model", "currentValue": "m1"},
                "not-an-object",
                null,
                {"id": 5}
            ]
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(sess.config_options.len(), 3);
    assert_eq!(sess.config_options[2].id, "mode");
    assert!(!sess.config_options[2].is_boolean());

    assert_eq!(sess.current_mode, "build");
    assert_eq!(sess.available_modes.len(), 1);
    assert_eq!(sess.available_modes[0].id, "build");

    assert_eq!(sess.current_model, "");
    assert!(sess.available_models.is_empty());

    let update = json!({
        "sessionUpdate": "config_option_update",
        "configOptions": [
            {"id": "model", "category": "model", "type": "select", "currentValue": "m1",
             "options": [{"group": "g", "name": "G", "options": [{"value": "m1", "name": "M1"}]}]},
            "not-an-object",
            42
        ]
    });
    match parse_session_update(&update) {
        SessionUpdate::ConfigOptionUpdate(opts) => {
            assert_eq!(opts.len(), 1);
            assert_eq!(opts[0].id, "model");
            assert_eq!(opts[0].select_options().count(), 1);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let bad_update = json!({
        "sessionUpdate": "config_option_update",
        "configOptions": "not-an-array"
    });
    match parse_session_update(&bad_update) {
        SessionUpdate::ConfigOptionUpdate(opts) => assert!(opts.is_empty()),
        other => panic!("Unexpected update: {other:?}"),
    }
}

#[test]
fn keeps_flat_options_with_group_field_and_groups_with_broken_options() {
    let sess_val: Value = serde_json::from_str(
        r#"{
            "sessionId": "s1",
            "configOptions": [
                {
                    "id": "thinking",
                    "options": [
                        {"group": "reasoning", "name": "Reasoning", "options": [{"value": "low", "name": "Low"}]},
                        {"group": "broken", "options": "not-an-array"},
                        {"value": "flat", "name": "Flat", "group": "accidental"},
                        {"group": "solo", "name": "Flat without value"},
                        {"name": "No value"},
                        {}
                    ]
                }
            ]
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    let opt = &sess.config_options[0];
    assert_eq!(opt.options.len(), 3);
    assert!(matches!(opt.options[0], SessionConfigOptionEntry::Group(_)));
    assert!(matches!(opt.options[1], SessionConfigOptionEntry::Group(_)));
    assert!(matches!(
        opt.options[2],
        SessionConfigOptionEntry::Option(_)
    ));

    let values: Vec<&str> = opt.select_options().map(|o| o.value.as_str()).collect();
    assert_eq!(values, ["low", "flat"]);
}

#[test]
fn resolves_custom_config_ids_by_category_before_id_fallback() {
    let sess_val: Value = serde_json::from_str(
        r#"{
            "sessionId": "s-custom",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Wrong category",
                    "category": "other",
                    "type": "select",
                    "currentValue": "ignored-model",
                    "options": [{"value": "ignored-model", "name": "Ignored"}]
                },
                {
                    "id": "bool_mode",
                    "name": "Boolean mode",
                    "category": "mode",
                    "type": "boolean",
                    "currentValue": true
                },
                {
                    "id": "workflow_mode",
                    "name": "Workflow Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "architect",
                    "options": [
                        {"value": "architect", "name": "Architect"},
                        {"value": "code", "name": "Code"}
                    ]
                },
                {
                    "id": "llm_model",
                    "name": "Language Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-4",
                    "options": [
                        {"group": "anthropic", "name": "Anthropic", "options": [
                            {"value": "claude-4", "name": "Claude 4"}
                        ]}
                    ]
                }
            ]
        }"#,
    )
    .unwrap();
    let sess = decode_session_new(sess_val).unwrap();
    assert_eq!(
        select_config_option_id(&sess.config_options, "mode"),
        Some("workflow_mode")
    );
    assert_eq!(
        select_config_option_id(&sess.config_options, "model"),
        Some("llm_model")
    );
    assert_eq!(
        select_config_option_id(&sess.config_options, "missing"),
        None
    );

    assert_eq!(sess.current_mode, "architect");
    assert_eq!(
        sess.available_modes
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["architect", "code"]
    );

    assert_eq!(sess.current_model, "claude-4");
    assert_eq!(
        sess.available_models
            .iter()
            .map(|m| m.model_id.as_str())
            .collect::<Vec<_>>(),
        vec!["claude-4"]
    );

    let priority_opts: Vec<SessionConfigOption> = serde_json::from_str(
        r#"[
            {"id": "model", "type": "select", "currentValue": "legacy", "options": [{"value": "legacy", "name": "Legacy"}]},
            {"id": "primary_model", "category": "model", "type": "select", "currentValue": "real", "options": [{"value": "real", "name": "Real"}]}
        ]"#,
    )
    .unwrap();
    assert_eq!(
        select_config_option_id(&priority_opts, "model"),
        Some("primary_model")
    );

    let fallback_opts: Vec<SessionConfigOption> = serde_json::from_str(
        r#"[
            {"id": "mode", "type": "select", "currentValue": "build", "options": [{"value": "build", "name": "Build"}]},
            {"id": "model", "category": "", "type": "select", "currentValue": "m1", "options": [{"value": "m1", "name": "M1"}]}
        ]"#,
    )
    .unwrap();
    assert_eq!(
        select_config_option_id(&fallback_opts, "mode"),
        Some("mode")
    );
    assert_eq!(
        select_config_option_id(&fallback_opts, "model"),
        Some("model")
    );
}

#[test]
fn deserializes_set_config_option_result_and_serializes_set_model_params() {
    let full = decode_set_config_option(json!({
        "configOptions": [
            {
                "id": "llm_model",
                "category": "model",
                "type": "select",
                "currentValue": "m2",
                "options": [{"group": "g", "name": "G", "options": [{"value": "m2", "name": "M2"}]}]
            },
            {"id": "thinking", "type": "boolean", "currentValue": false}
        ]
    }))
    .unwrap();
    assert_eq!(full.config_options.len(), 2);
    assert_eq!(
        select_config_option_id(&full.config_options, "model"),
        Some("llm_model")
    );

    let empty = decode_set_config_option(json!({})).unwrap();
    assert!(empty.config_options.is_empty());

    let null_res = decode_set_config_option(Value::Null).unwrap();
    assert!(null_res.config_options.is_empty());

    let broken = decode_set_config_option(json!({"configOptions": "not-an-array"})).unwrap();
    assert!(broken.config_options.is_empty());

    let (method, val) = encode_set_model("s1".to_string(), "m2".to_string());
    assert_eq!(method, "session/set_model");
    assert_eq!(val, json!({"sessionId": "s1", "modelId": "m2"}));

    let (cfg_method, cfg_str) = encode_set_config_option(
        "s1".to_string(),
        "thought_level".to_string(),
        ConfigOptionValue::String("high".to_string()),
    );
    assert_eq!(cfg_method, "session/set_config_option");
    assert_eq!(
        cfg_str,
        json!({"sessionId": "s1", "configId": "thought_level", "value": "high"})
    );

    let (cfg_method_bool, cfg_bool) = encode_set_config_option(
        "s1".to_string(),
        "stream_thoughts".to_string(),
        ConfigOptionValue::Bool(true),
    );
    assert_eq!(cfg_method_bool, "session/set_config_option");
    assert_eq!(
        cfg_bool,
        json!({"sessionId": "s1", "configId": "stream_thoughts", "value": true})
    );
}

#[test]
fn detects_method_not_found_error_in_chain() {
    let method_not_found = anyhow::Error::new(AcpRpcError {
        method: "session/set_config_option".into(),
        error: JsonRpcError {
            code: JSON_RPC_METHOD_NOT_FOUND,
            message: "Method not found".into(),
            data: None,
        },
    });
    assert!(is_method_not_found_error(&method_not_found));

    let other = anyhow::Error::new(JsonRpcError {
        code: ACP_ERROR_RESOURCE_NOT_FOUND,
        message: "Not found".into(),
        data: None,
    });
    assert!(!is_method_not_found_error(&other));
}

#[test]
fn deserializes_auth_method_kind_and_resolves_auth_actions() {
    let methods: Vec<AuthMethod> = serde_json::from_str(
        r#"[
            {"id": "omitted", "name": "Legacy Agent"},
            {"id": "explicit-agent", "name": "Agent", "type": "agent"},
            {"id": "cli-login", "name": "CLI Login", "type": "terminal"},
            {"id": "env-var", "name": "Env Var", "type": "env_var"},
            {"id": "null-type", "type": null},
            {"id": "blank-type", "type": "   "},
            {"id": "num-type", "type": 42}
        ]"#,
    )
    .unwrap();

    assert_eq!(methods[0].kind, AuthMethodKind::Agent);
    assert_eq!(methods[1].kind, AuthMethodKind::Agent);
    assert_eq!(methods[2].kind, AuthMethodKind::Terminal);
    assert!(methods[2].kind.is_terminal());
    assert_eq!(methods[2].kind.badge().as_deref(), Some("terminal"));
    assert_eq!(
        methods[3].kind,
        AuthMethodKind::Unknown("env_var".to_string())
    );
    assert_eq!(methods[3].kind.badge().as_deref(), Some("env_var"));
    assert_eq!(methods[4].kind, AuthMethodKind::Agent);
    assert_eq!(methods[5].kind, AuthMethodKind::Agent);
    assert_eq!(methods[6].kind, AuthMethodKind::Agent);
    assert_eq!(methods[0].kind.badge(), None);

    let dirty = AuthMethodKind::Unknown("custom\x1b[31m-auth\n".to_string());
    assert_eq!(dirty.badge().as_deref(), Some("custom-auth"));

    assert_eq!(
        resolve_auth_action("cli-login", &methods, true).unwrap(),
        AuthSelectionAction::RunTerminalLogin {
            method_id: "cli-login".to_string()
        }
    );
    assert_eq!(
        resolve_auth_action("cli-login", &methods, false).unwrap(),
        AuthSelectionAction::NeedsTerminalLoginInstruction {
            method_id: "cli-login".to_string()
        }
    );

    let terminal_first = vec![methods[2].clone(), methods[0].clone()];
    assert_eq!(
        resolve_auth_action("", &terminal_first, true).unwrap(),
        AuthSelectionAction::RunTerminalLogin {
            method_id: "cli-login".to_string()
        }
    );
    assert_eq!(
        resolve_auth_action("", &terminal_first, false).unwrap(),
        AuthSelectionAction::NeedsTerminalLoginInstruction {
            method_id: "cli-login".to_string()
        }
    );

    assert_eq!(
        resolve_auth_action("", &methods, true).unwrap(),
        AuthSelectionAction::RpcAuthenticate("omitted".to_string())
    );
    assert_eq!(
        resolve_auth_action("env-var", &methods, false).unwrap(),
        AuthSelectionAction::RpcAuthenticate("env-var".to_string())
    );

    assert!(resolve_auth_action("", &[], true).is_err());

    let msg = format_terminal_login_instruction("cli\x1b[31m-login", "opencode\n");
    assert!(msg.contains("cli-login"));
    assert!(msg.contains("opencode"));
    assert!(msg.contains("login_args"));
}

#[test]
fn decodes_session_load_normalizing_fallback_id_and_commands() {
    let loaded = decode_session_load(
        "fallback-sid",
        json!({
            "configOptions": [
                {"id": "mode", "category": "mode", "type": "select", "currentValue": "plan", "options": [{"value": "plan", "name": "Plan"}]}
            ],
            "availableCommands": [
                {"name": "review", "description": "Review diff"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(loaded.session_id, "fallback-sid");
    assert_eq!(loaded.current_mode, "plan");
    assert_eq!(loaded.available_commands.len(), 1);
    assert_eq!(loaded.available_commands[0].name, "review");
}

#[test]
fn decodes_incoming_requests_and_notifications() {
    match decode_incoming(IncomingRpc::Request {
        id: json!(7),
        method: "session/request_permission".into(),
        params: json!({
            "sessionId": "s1",
            "toolCall": {"title": "Run ls", "kind": "execute"},
            "options": [{"optionId": "allow", "name": "Allow"}]
        }),
    }) {
        DecodedIncoming::PermissionRequest { rpc_id, req } => {
            assert_eq!(rpc_id, json!(7));
            assert_eq!(req.session_id.as_deref(), Some("s1"));
            assert_eq!(req.tool_call.title.as_deref(), Some("Run ls"));
        }
        other => panic!("Unexpected incoming: {other:?}"),
    }

    match decode_incoming(IncomingRpc::Request {
        id: json!(8),
        method: "session/request_permission".into(),
        params: json!({"bad": true}),
    }) {
        DecodedIncoming::InvalidIncomingRequest { rpc_id, code, .. } => {
            assert_eq!(rpc_id, json!(8));
            assert_eq!(code, -32602);
        }
        other => panic!("Unexpected incoming: {other:?}"),
    }

    match decode_incoming(IncomingRpc::Request {
        id: json!(9),
        method: "unknown/method".into(),
        params: Value::Null,
    }) {
        DecodedIncoming::InvalidIncomingRequest { rpc_id, code, .. } => {
            assert_eq!(rpc_id, json!(9));
            assert_eq!(code, JSON_RPC_METHOD_NOT_FOUND);
        }
        other => panic!("Unexpected incoming: {other:?}"),
    }

    match decode_incoming(IncomingRpc::Notification {
        method: "session/update".into(),
        params: json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}}
        }),
    }) {
        DecodedIncoming::SessionUpdate {
            session_id,
            update: SessionUpdate::AgentMessageChunk(text),
        } => {
            assert_eq!(session_id.as_deref(), Some("s1"));
            assert_eq!(text, "hi");
        }
        other => panic!("Unexpected incoming: {other:?}"),
    }

    assert!(matches!(
        decode_incoming(IncomingRpc::Notification {
            method: "other/notif".into(),
            params: Value::Null,
        }),
        DecodedIncoming::Ignored
    ));
}

#[test]
fn decodes_rich_permission_request_with_kinds_locations_and_diffs() {
    use crate::acp::types::PermissionOptionKind;

    match decode_incoming(IncomingRpc::Request {
        id: json!(11),
        method: "session/request_permission".into(),
        params: json!({
            "sessionId": "s-rich",
            "toolCall": {
                "toolCallId": "tc-99",
                "title": "Edit src/lib.rs",
                "kind": "edit",
                "status": "pending",
                "locations": [
                    { "path": "src/lib.rs", "line": 12 },
                    { "path": "src/main.rs" }
                ],
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "Updating helper" } },
                    { "type": "diff", "path": "src/lib.rs", "oldText": "old\n", "newText": "new\n" },
                    { "type": "diff", "path": "src/main.rs", "newText": "added\n" }
                ]
            },
            "options": [
                { "optionId": "o1", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "o2", "name": "Allow always", "kind": "allow_always" },
                { "optionId": "o3", "name": "Reject once", "kind": "reject_once" },
                { "optionId": "o4", "name": "Reject always", "kind": "reject_always" },
                { "optionId": "o5", "name": "Custom", "kind": "custom_kind" }
            ]
        }),
    }) {
        DecodedIncoming::PermissionRequest { rpc_id, req } => {
            assert_eq!(rpc_id, json!(11));
            assert_eq!(req.session_id.as_deref(), Some("s-rich"));
            assert_eq!(req.tool_call.tool_call_id.as_deref(), Some("tc-99"));
            assert_eq!(req.tool_call.status.as_deref(), Some("pending"));
            assert_eq!(
                req.tool_call.locations,
                vec![
                    ToolCallLocation {
                        path: "src/lib.rs".into(),
                        line: Some(12),
                    },
                    ToolCallLocation {
                        path: "src/main.rs".into(),
                        line: None,
                    },
                ]
            );
            assert_eq!(req.tool_call.diffs.len(), 2);
            assert_eq!(req.tool_call.diffs[0].path, "src/lib.rs");
            assert_eq!(req.tool_call.diffs[1].old_text, None);
            assert!(
                req.tool_call
                    .text_content
                    .as_deref()
                    .is_some_and(|t| t.contains("Updating helper"))
            );
            assert_eq!(req.options[0].kind, Some(PermissionOptionKind::AllowOnce));
            assert_eq!(req.options[1].kind, Some(PermissionOptionKind::AllowAlways));
            assert_eq!(req.options[2].kind, Some(PermissionOptionKind::RejectOnce));
            assert_eq!(
                req.options[3].kind,
                Some(PermissionOptionKind::RejectAlways)
            );
            assert_eq!(
                req.options[4].kind,
                Some(PermissionOptionKind::Unknown("custom_kind".into()))
            );
        }
        other => panic!("Unexpected incoming: {other:?}"),
    }
}

#[test]
fn parses_lossless_session_updates_diffs_terminal_plan_chunks_cost_and_info() {
    use crate::acp::types::PlanPriority;

    // 1. Multiple diffs, text_content, and terminal content on initial `tool_call`.
    match parse_session_update(&json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-multi",
        "title": "Apply changes",
        "content": [
            { "type": "content", "content": { "type": "text", "text": "Patch summary" } },
            { "type": "diff", "path": "src/a.rs", "oldText": "1", "newText": "2" },
            { "type": "diff", "path": "src/b.rs", "newText": "new" },
            { "type": "terminal", "terminalId": "term-7\x1b[31m" }
        ]
    })) {
        SessionUpdate::ToolCall {
            text_content,
            diffs,
            ..
        } => {
            assert_eq!(diffs.len(), 2);
            assert_eq!(diffs[0].path, "src/a.rs");
            assert_eq!(diffs[1].path, "src/b.rs");
            let txt = text_content.expect("text_content preserved on tool_call");
            assert!(txt.contains("Patch summary"), "{txt}");
            assert!(txt.contains("[terminal: term-7]"), "{txt}");
        }
        other => panic!("Expected ToolCall, got {other:?}"),
    }

    // 2. Non-text chunks produce sanitized placeholders.
    for (payload, expected) in [
        (
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image", "mimeType": "image/png"}}),
            "[image: image/png]",
        ),
        (
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "audio", "mimeType": "audio/ogg"}}),
            "[audio: audio/ogg]",
        ),
        (
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "resource", "resource": {"uri": "file:///a.rs"}}}),
            "[resource: file:///a.rs]",
        ),
        (
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "resource_link", "name": "spec\x1b[0m.md"}}),
            "[resource_link: spec.md]",
        ),
    ] {
        match parse_session_update(&payload) {
            SessionUpdate::AgentMessageChunk(s) | SessionUpdate::AgentThoughtChunk(s) => {
                assert_eq!(s, expected);
            }
            other => panic!("Expected chunk update, got {other:?}"),
        }
    }

    // 3. Plan with priority + AvailableCommands with input hint.
    match parse_session_update(&json!({
        "sessionUpdate": "plan",
        "entries": [
            { "content": "Inspect", "status": "completed", "priority": "high" },
            { "content": "Verify", "status": "pending", "priority": "low" }
        ]
    })) {
        SessionUpdate::PlanUpdate(pu) => {
            assert_eq!(pu.plan_id, "default");
            match pu.content {
                PlanContent::Items { entries } => {
                    assert_eq!(entries.len(), 2);
                    assert_eq!(entries[0].priority, Some(PlanPriority::High));
                    assert_eq!(entries[1].priority, Some(PlanPriority::Low));
                }
                other => panic!("Expected PlanContent::Items, got {other:?}"),
            }
        }
        other => panic!("Expected Plan, got {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "available_commands_update",
        "availableCommands": [
            { "name": "review", "description": "Code review", "input": { "hint": "<scope>" } }
        ]
    })) {
        SessionUpdate::AvailableCommandsUpdate(cmds) => {
            assert_eq!(cmds.len(), 1);
            assert_eq!(
                cmds[0].input.as_ref().map(|i| i.hint.as_str()),
                Some("<scope>")
            );
        }
        other => panic!("Expected AvailableCommandsUpdate, got {other:?}"),
    }

    // 4. UsageUpdate with cost + SessionInfoUpdate distinguishing absent vs null title + updatedAt.
    match parse_session_update(&json!({
        "sessionUpdate": "usage_update",
        "used": 1000,
        "size": 8000,
        "cost": { "amount": 0.0425, "currency": "USD" }
    })) {
        SessionUpdate::UsageUpdate { cost: Some(c), .. } => {
            assert_eq!(c.currency, "USD");
            assert_eq!(c.format_compact(), "$0.04");
        }
        other => panic!("Expected UsageUpdate with cost, got {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "session_info_update",
        "title": null,
        "updatedAt": "2026-12-16T12:00:00Z"
    })) {
        SessionUpdate::SessionInfoUpdate { title, updated_at } => {
            assert_eq!(title, Some(None));
            assert_eq!(updated_at.as_deref(), Some("2026-12-16T12:00:00Z"));
        }
        other => panic!("Expected SessionInfoUpdate, got {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "session_info_update",
        "updatedAt": "2026-12-16T12:05:00Z"
    })) {
        SessionUpdate::SessionInfoUpdate { title, updated_at } => {
            assert_eq!(title, None);
            assert_eq!(updated_at.as_deref(), Some("2026-12-16T12:05:00Z"));
        }
        other => panic!("Expected SessionInfoUpdate, got {other:?}"),
    }
}

#[test]
fn serializes_all_prompt_content_blocks_with_annotations_and_filters_capabilities() {
    use crate::acp::types::{
        EmbeddedResourceContent, PromptAnnotations, PromptBlock, PromptCapabilities,
        filter_prompt_blocks_for_capabilities,
    };

    let ann = PromptAnnotations {
        audience: Some(vec!["assistant".into()]),
        priority: Some(0.9),
        last_modified: Some("2026-12-16T12:00:00Z".into()),
    };

    let blocks = vec![
        PromptBlock::Text {
            text: "Review attached files".into(),
            annotations: Some(ann.clone()),
        },
        PromptBlock::ResourceLink {
            name: "main.rs".into(),
            uri: "file:///repo/src/main.rs".into(),
            mime_type: Some("text/x-rust".into()),
            title: Some("Entrypoint".into()),
            description: Some("Main binary".into()),
            size: Some(1234),
            annotations: None,
        },
        PromptBlock::EmbeddedResource {
            resource: EmbeddedResourceContent::Text {
                uri: "file:///repo/Cargo.toml".into(),
                mime_type: Some("application/toml".into()),
                text: "[package]\nname = \"devacp\"".into(),
            },
            annotations: Some(ann.clone()),
        },
        PromptBlock::EmbeddedResource {
            resource: EmbeddedResourceContent::Blob {
                uri: "file:///repo/data.bin".into(),
                mime_type: Some("application/octet-stream".into()),
                blob: "AAEC".into(),
            },
            annotations: None,
        },
        PromptBlock::Image {
            data: "iVBORw==".into(),
            mime_type: "image/png".into(),
            uri: Some("file:///repo/shot.png".into()),
            annotations: Some(ann.clone()),
        },
        PromptBlock::Audio {
            data: "UklGRg==".into(),
            mime_type: "audio/wav".into(),
            annotations: Some(ann),
        },
    ];

    let (method, wire) = encode_prompt("s-multi".into(), blocks.clone());
    assert_eq!(method, "session/prompt");
    assert_eq!(wire["sessionId"], "s-multi");
    let prompt_arr = wire["prompt"].as_array().unwrap();
    assert_eq!(prompt_arr.len(), 6);

    assert_eq!(prompt_arr[0]["type"], "text");
    assert_eq!(prompt_arr[0]["annotations"]["priority"], 0.9);
    assert_eq!(
        prompt_arr[0]["annotations"]["lastModified"],
        "2026-12-16T12:00:00Z"
    );

    assert_eq!(prompt_arr[1]["type"], "resource_link");
    assert_eq!(prompt_arr[1]["uri"], "file:///repo/src/main.rs");
    assert_eq!(prompt_arr[1]["mimeType"], "text/x-rust");
    assert_eq!(prompt_arr[1]["size"], 1234);

    assert_eq!(prompt_arr[2]["type"], "resource");
    assert_eq!(prompt_arr[2]["resource"]["uri"], "file:///repo/Cargo.toml");
    assert_eq!(
        prompt_arr[2]["resource"]["text"],
        "[package]\nname = \"devacp\""
    );

    assert_eq!(prompt_arr[3]["type"], "resource");
    assert_eq!(prompt_arr[3]["resource"]["blob"], "AAEC");

    assert_eq!(prompt_arr[4]["type"], "image");
    assert_eq!(prompt_arr[4]["mimeType"], "image/png");
    assert_eq!(prompt_arr[4]["uri"], "file:///repo/shot.png");

    assert_eq!(prompt_arr[5]["type"], "audio");
    assert_eq!(prompt_arr[5]["mimeType"], "audio/wav");

    // Capability gating drops unsupported image/audio/embedded_context while keeping text and resource_link.
    let caps = PromptCapabilities {
        image: true,
        audio: false,
        embedded_context: false,
    };
    let (kept, dropped) = filter_prompt_blocks_for_capabilities(blocks, &caps);
    assert_eq!(kept.len(), 3); // Text, ResourceLink, Image
    assert_eq!(dropped.len(), 3); // 2 EmbeddedResource + Audio
}

#[test]
fn encodes_session_close_params() {
    let (method, val) = encode_session_close("ses-close-1".into());
    assert_eq!(method, "session/close");
    assert_eq!(val, json!({"sessionId": "ses-close-1"}));
}

#[test]
fn encodes_and_decodes_session_resume() {
    let (method, params) = encode_session_resume(
        "ses-res-1".into(),
        "/repo/work".into(),
        vec![McpServerSpec::Http {
            name: "devacp-repo".into(),
            url: "http://127.0.0.1:8080/mcp".into(),
            headers: vec![],
        }],
    );
    assert_eq!(method, "session/resume");
    assert_eq!(params["sessionId"], "ses-res-1");
    assert_eq!(params["cwd"], "/repo/work");
    assert_eq!(params["mcpServers"][0]["name"], "devacp-repo");

    let resumed = decode_session_resume(
        "ses-res-1",
        json!({
            "modes": {
                "currentModeId": "architect",
                "availableModes": [{"id": "architect", "name": "Architect"}]
            },
            "models": {
                "currentModelId": "m-fast",
                "availableModels": [{"modelId": "m-fast", "name": "Fast"}]
            },
            "configOptions": [
                {"id": "thinking", "category": "thought_level", "type": "select", "currentValue": "high", "options": [{"value": "high", "name": "High"}]}
            ],
            "availableCommands": [
                {"name": "compact", "description": "Compact session"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(resumed.session_id, "ses-res-1");
    assert_eq!(resumed.current_mode, "architect");
    assert_eq!(resumed.current_model, "m-fast");
    assert_eq!(resumed.config_options.len(), 1);
    assert_eq!(resumed.available_commands.len(), 1);
    assert_eq!(resumed.available_commands[0].name, "compact");
}

#[test]
fn encodes_session_set_title_params() {
    let (method, val) = encode_session_set_title("ses-title-1".into(), "Refactor auth".into());
    assert_eq!(method, "session/set_title");
    assert_eq!(
        val,
        json!({"sessionId": "ses-title-1", "title": "Refactor auth"})
    );
}

#[test]
fn initialize_advertises_elicitation_and_decodes_elicitation_rpcs() {
    let (_method, params) = encode_initialize();
    assert_eq!(
        params["clientCapabilities"]["elicitation"]["form"],
        json!({})
    );
    assert_eq!(
        params["clientCapabilities"]["elicitation"]["url"],
        json!({})
    );

    let decoded = decode_incoming(IncomingRpc::Request {
        id: json!(11),
        method: "elicitation/create".into(),
        params: json!({
            "mode": "form",
            "message": "Enter name",
            "requestedSchema": {
                "type": "object",
                "properties": { "name": { "type": "string" } }
            }
        }),
    });
    assert!(matches!(
        decoded,
        DecodedIncoming::ElicitationRequest { rpc_id, .. } if rpc_id == json!(11)
    ));

    let bad = decode_incoming(IncomingRpc::Request {
        id: json!(12),
        method: "elicitation/create".into(),
        params: json!({ "mode": "bogus", "message": "x" }),
    });
    assert!(matches!(
        bad,
        DecodedIncoming::InvalidIncomingRequest { code: -32602, .. }
    ));

    let done = decode_incoming(IncomingRpc::Notification {
        method: "elicitation/complete".into(),
        params: json!({ "elicitationId": "el-42" }),
    });
    assert!(matches!(
        done,
        DecodedIncoming::ElicitationComplete { elicitation_id } if elicitation_id == "el-42"
    ));
}

#[test]
fn quota_capability_wire_parsing_sanitization_and_bounds() {
    use crate::acp::types::JsonRpcError;
    use crate::acp::wire::common::{MAX_QUOTA_METERS_PER_POOL, MAX_QUOTA_POOLS};
    use crate::acp::wire::{extract_quota_from_rpc_error, parse_rate_limits_from_value};

    // 1. quota capability parsing and summary_labels().
    let (_, init_obj) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": { "quota": {} }
    }))
    .unwrap();
    assert!(init_obj.supports_quota());
    assert!(
        init_obj
            .agent_capabilities
            .summary_labels()
            .contains(&"quota")
    );

    let (_, init_true) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": { "quota": true }
    }))
    .unwrap();
    assert!(init_true.supports_quota());

    let (_, init_false) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": { "quota": false }
    }))
    .unwrap();
    assert!(!init_false.supports_quota());

    let (_, init_absent) = decode_initialize(json!({
        "protocolVersion": 1,
        "agentCapabilities": {}
    }))
    .unwrap();
    assert!(!init_absent.supports_quota());

    // 2. quota/status_update and quota/update parsing, sanitization, and unit variants.
    let decoded = decode_incoming(IncomingRpc::Notification {
        method: "quota/status_update".into(),
        params: json!({
            "pools": [
                {
                    "poolId": "plan\x1b[31m",
                    "label": "Pro Plan\r\n",
                    "meters": [
                        {
                            "meterId": "five_hour",
                            "label": "5h Window",
                            "usedPercent": 42.5,
                            "windowSeconds": 18000,
                            "resetsAt": 1767225600
                        },
                        {
                            "meterId": "rem",
                            "label": "Weekly",
                            "remainingPercent": 25.0,
                            "window": "P7D",
                            "resetsAt": "2026-12-31T00:00:00Z"
                        },
                        {
                            "meterId": "util",
                            "label": "Model",
                            "utilization": 0.6,
                            "spent": 12.5,
                            "spendCap": 25.0,
                            "balance": 12.5,
                            "currency": "USD",
                            "resetsAt": 1767225600000_u64,
                            "status": "warning\x1b[0m"
                        }
                    ]
                }
            ]
        }),
    });
    match decoded {
        DecodedIncoming::QuotaStatusUpdate(snap) => {
            assert_eq!(snap.pools.len(), 1);
            let pool = &snap.pools[0];
            assert_eq!(pool.id, "plan");
            assert_eq!(pool.label, "Pro Plan");
            assert_eq!(pool.meters.len(), 3);

            assert_eq!(pool.meters[0].used_percent, Some(42.5));
            assert_eq!(pool.meters[0].window.as_deref(), Some("5h"));
            assert_eq!(
                pool.meters[0].resets_at.as_deref(),
                Some("2026-01-01 00:00 UTC")
            );

            assert_eq!(pool.meters[1].used_percent, Some(75.0));
            assert_eq!(pool.meters[1].window.as_deref(), Some("P7D"));
            assert_eq!(
                pool.meters[1].resets_at.as_deref(),
                Some("2026-12-31T00:00:00Z")
            );

            assert_eq!(pool.meters[2].used_percent, Some(60.0));
            assert_eq!(pool.meters[2].used, Some(12.5));
            assert_eq!(pool.meters[2].limit, Some(25.0));
            assert_eq!(pool.meters[2].remaining, Some(12.5));
            assert_eq!(pool.meters[2].currency.as_deref(), Some("USD"));
            assert_eq!(
                pool.meters[2].resets_at.as_deref(),
                Some("2026-01-01 00:00 UTC")
            );
            assert_eq!(pool.meters[2].status.as_deref(), Some("warning"));
        }
        other => panic!("expected QuotaStatusUpdate, got {other:?}"),
    }

    // 3. Anti-DoS bounds on quota pools and meters via quota/update alias.
    let huge_pools: Vec<_> = (0..(MAX_QUOTA_POOLS + 10))
        .map(|i| {
            let meters: Vec<_> = (0..(MAX_QUOTA_METERS_PER_POOL + 8))
                .map(|m| json!({ "id": format!("m{m}"), "usedPercent": 10.0 }))
                .collect();
            json!({ "id": format!("p{i}"), "meters": meters })
        })
        .collect();
    match decode_incoming(IncomingRpc::Notification {
        method: "quota/update".into(),
        params: json!({ "pools": huge_pools }),
    }) {
        DecodedIncoming::QuotaStatusUpdate(snap) => {
            assert_eq!(snap.pools.len(), MAX_QUOTA_POOLS);
            assert_eq!(snap.pools[0].meters.len(), MAX_QUOTA_METERS_PER_POOL);
        }
        other => panic!("expected bounded QuotaStatusUpdate, got {other:?}"),
    }

    // 4. usage_update passive vendor _meta and limits array parsing + negative status-only guard.
    match parse_session_update(&json!({
        "sessionUpdate": "usage_update",
        "used": 1000,
        "size": 10000,
        "status": "ok",
        "_meta": {
            "_claude/rateLimit": {
                "rateLimitType": "five_hour\x1b[31m",
                "status": "allowed_warning",
                "utilization": 0.85,
                "resetsAt": 1767225600,
                "isUsingOverage": false
            }
        },
        "limits": [
            {
                "id": "seven_day",
                "usedPercent": 50.0,
                "status": "allowed"
            }
        ]
    })) {
        SessionUpdate::UsageUpdate { rate_limits, .. } => {
            assert_eq!(rate_limits.len(), 2);
            assert_eq!(rate_limits[0].kind, "seven_day");
            assert_eq!(rate_limits[0].utilization, Some(0.5));
            assert_eq!(rate_limits[1].kind, "five_hour");
            assert_eq!(rate_limits[1].status.as_deref(), Some("allowed_warning"));
            assert_eq!(rate_limits[1].utilization, Some(0.85));
            assert_eq!(rate_limits[1].using_overage, Some(false));
        }
        other => panic!("expected UsageUpdate, got {other:?}"),
    }

    assert!(parse_rate_limits_from_value(&json!({ "status": "ok" })).is_empty());

    // 5. extract_quota_from_rpc_error for -32003 and errorKind: "rate_limit".
    let (ex1, _) = extract_quota_from_rpc_error(&JsonRpcError {
        code: -32003,
        message: "Limit reached\x1b[2J".into(),
        data: Some(json!({
            "poolId": "codex",
            "meterId": "primary",
            "resetsAt": "2026-12-31T12:00:00Z"
        })),
    });
    let ex1 = ex1.expect("expected QuotaExceededInfo for -32003");
    assert_eq!(ex1.message, "Limit reached");
    assert_eq!(ex1.pool_id.as_deref(), Some("codex"));
    assert_eq!(ex1.meter_id.as_deref(), Some("primary"));
    assert_eq!(ex1.resets_at.as_deref(), Some("2026-12-31T12:00:00Z"));

    let (ex2, limits2) = extract_quota_from_rpc_error(&JsonRpcError {
        code: -32000,
        message: "Rate limited".into(),
        data: Some(json!({
            "errorKind": "rate_limit",
            "rateLimitType": "five_hour",
            "utilization": 1.0,
            "resetsAt": 1767225600
        })),
    });
    let ex2 = ex2.expect("expected QuotaExceededInfo for errorKind=rate_limit");
    assert_eq!(ex2.meter_id.as_deref(), Some("five_hour"));
    assert_eq!(limits2.len(), 1);
    assert_eq!(limits2[0].kind, "five_hour");
}

#[test]
fn sanitize_plan_content_truncates_oversized_entry_status() {
    let cleaned = sanitize_plan_content(PlanContent::Items {
        entries: vec![PlanEntry {
            content: "step".into(),
            status: Some("x".repeat(500)),
            priority: None,
        }],
    });
    let PlanContent::Items { entries } = cleaned else {
        panic!("expected items plan");
    };
    let status = entries[0].status.as_deref().unwrap();
    assert!(status.chars().count() <= 64 + 3, "got len={}", status.len());
    assert!(status.ends_with("..."), "got: {status}");
}
