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
    assert_eq!(init.auth_methods.len(), 1);
    assert_eq!(init.auth_methods[0].id, "oauth-personal");
    assert_eq!(init.auth_methods[0].name, "Log in with Google");
    assert_eq!(init.auth_methods[0].description.as_deref(), Some("Log in"));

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
            assert_eq!(used, Some(9299));
            assert_eq!(size, Some(1048576));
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

#[test]
fn parses_tolerant_usage_updates_and_prompt_result_usage() {
    // Float values, missing fields, and invalid/negative numbers
    let float_usage = serde_json::json!({
        "sessionUpdate": "usage_update",
        "used": 14388.0,
        "size": 65536.0
    });
    match SessionUpdate::parse(&float_usage) {
        SessionUpdate::UsageUpdate { used, size } => {
            assert_eq!(used, Some(14388));
            assert_eq!(size, Some(65536));
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let partial_usage = serde_json::json!({
        "sessionUpdate": "usage_update",
        "used": 2048
    });
    match SessionUpdate::parse(&partial_usage) {
        SessionUpdate::UsageUpdate { used, size } => {
            assert_eq!(used, Some(2048));
            assert_eq!(size, None);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let invalid_usage = serde_json::json!({
        "sessionUpdate": "usage_update",
        "used": -5,
        "size": "unknown"
    });
    match SessionUpdate::parse(&invalid_usage) {
        SessionUpdate::UsageUpdate { used, size } => {
            assert_eq!(used, None);
            assert_eq!(size, None);
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    // PromptResult with totalTokens
    let with_total: SessionPromptResult = serde_json::from_str(
        r#"{
            "stopReason": "end_turn",
            "usage": {
                "totalTokens": 53000,
                "inputTokens": 35000,
                "outputTokens": 2000,
                "cachedReadTokens": 15000,
                "thoughtTokens": 1000
            }
        }"#,
    )
    .unwrap();
    assert_eq!(
        with_total
            .usage
            .as_ref()
            .and_then(PromptUsage::fallback_used_tokens),
        Some(53000)
    );

    // PromptResult without totalTokens sums components tolerating floats and nulls
    let without_total: SessionPromptResult = serde_json::from_str(
        r#"{
            "stopReason": "end_turn",
            "usage": {
                "totalTokens": null,
                "inputTokens": 1000.0,
                "cachedReadTokens": 500,
                "cachedWriteTokens": 200,
                "outputTokens": 300,
                "thoughtTokens": -1
            }
        }"#,
    )
    .unwrap();
    assert_eq!(
        without_total
            .usage
            .as_ref()
            .and_then(PromptUsage::fallback_used_tokens),
        Some(2000)
    );

    // PromptResult without usage stays backwards-compatible
    let legacy: SessionPromptResult =
        serde_json::from_str(r#"{"stopReason": "end_turn"}"#).unwrap();
    assert_eq!(legacy.stop_reason, "end_turn");
    assert!(legacy.usage.is_none());
}

#[test]
fn parses_auth_methods_serializes_authenticate_and_detects_auth_required() {
    let method: AuthMethod = serde_json::from_str(
        r#"{"methodId": "api_key", "name": "API Key"}"#,
    )
    .unwrap();
    assert_eq!(method.id, "api_key");
    assert_eq!(method.name, "API Key");
    assert_eq!(method.description, None);

    let req = serde_json::to_value(AuthenticateParams {
        method_id: "oauth-personal".into(),
    })
    .unwrap();
    assert_eq!(req, serde_json::json!({"methodId": "oauth-personal"}));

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
    // 1. Top-level `name` wins over a descriptive human `title`.
    let by_name = serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-1",
        "title": "Editing src/main.rs",
        "name": "mcp__devacp-repo__repo_edit",
        "kind": "edit",
        "status": "in_progress"
    });
    match SessionUpdate::parse(&by_name) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_edit"),
        other => panic!("Unexpected update: {other:?}"),
    }

    // 2. `_meta.claudeCode.toolName` wins over descriptive `title`.
    let by_meta = serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-2",
        "title": "Searching repo",
        "_meta": { "claudeCode": { "toolName": "devacp-repo_repo_search" } }
    });
    match SessionUpdate::parse(&by_meta) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_search"),
        other => panic!("Unexpected update: {other:?}"),
    }

    // 3. `tool_call_update` with `title: None` resolves from `_meta.toolName`.
    let update_meta = serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tc-3",
        "status": "completed",
        "_meta": { "toolName": "MCP Tool sandbox_exec" }
    });
    match SessionUpdate::parse(&update_meta) {
        SessionUpdate::ToolCallUpdate { title, .. } => {
            assert_eq!(title.as_deref(), Some("sandbox_exec"));
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    // 4. Wrapped `title` without `name`/`_meta` normalizes via canonical fallback.
    let wrapped_title = serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-4",
        "title": "MCP Tool repo_read_context"
    });
    match SessionUpdate::parse(&wrapped_title) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "repo_read_context"),
        other => panic!("Unexpected update: {other:?}"),
    }

    // 5. Non-devacp tools preserve their human-readable `title`.
    let non_mcp = serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tc-5",
        "title": "Run cargo test",
        "name": "bash",
        "_meta": { "claudeCode": { "toolName": "Bash" } }
    });
    match SessionUpdate::parse(&non_mcp) {
        SessionUpdate::ToolCall { title, .. } => assert_eq!(title, "Run cargo test"),
        other => panic!("Unexpected update: {other:?}"),
    }
}

#[test]
fn parses_tool_call_locations_diff_content_and_mime_types() {
    let call = serde_json::json!({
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

    match SessionUpdate::parse(&call) {
        SessionUpdate::ToolCall {
            locations,
            diff_content,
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
                diff_content,
                Some(AcpDiffContent {
                    path: "src/lib.rs".into(),
                    old_text: Some("let x = 1;\n".into()),
                    new_text: "let x = 2;\n".into(),
                })
            );
            assert_eq!(
                mime_types,
                vec!["image/png".to_string(), "application/json".to_string()]
            );
        }
        other => panic!("Unexpected update: {other:?}"),
    }

    let update = serde_json::json!({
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

    match SessionUpdate::parse(&update) {
        SessionUpdate::ToolCallUpdate {
            text_content,
            locations,
            diff_content,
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
            assert_eq!(diff_content, None);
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
        serde_json::json!({"name": "devacp", "title": "devacp", "version": "0.1.0"})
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
    let v1: InitializeResult = serde_json::from_str(r#"{"protocolVersion": 1}"#).unwrap();
    assert!(v1.validate_protocol_version().is_ok());

    for bad_ver in [0_u32, 2_u32] {
        let bad: InitializeResult =
            serde_json::from_str(&format!(r#"{{"protocolVersion": {bad_ver}}}"#)).unwrap();
        let err = bad.validate_protocol_version().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&bad_ver.to_string()), "got: {msg}");
        assert!(msg.contains("supported: [1]"), "got: {msg}");
    }
}

#[test]
fn json_rpc_error_formats_sanitized_bounded_data_and_detects_acp_codes() {
    let no_data = JsonRpcError {
        code: -32601,
        message: "Method not found".into(),
        data: None,
    };
    assert_eq!(no_data.to_string(), "JSON-RPC error -32601: Method not found");

    let null_data = JsonRpcError {
        code: -32601,
        message: "Method not found".into(),
        data: Some(Value::Null),
    };
    assert_eq!(null_data.to_string(), "JSON-RPC error -32601: Method not found");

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
        data: Some(serde_json::json!({"reason": "authentication_required"})),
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
        data: Some(serde_json::json!({"authRequired": true})),
    });
    assert!(is_auth_required_error(&auth_bool_true));

    let auth_bool_false = anyhow::Error::new(JsonRpcError {
        code: ACP_ERROR_AUTH_REQUIRED,
        message: "Access denied".into(),
        data: Some(serde_json::json!({"authRequired": false})),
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
            data: Some(serde_json::json!({"authRequired": true})),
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
