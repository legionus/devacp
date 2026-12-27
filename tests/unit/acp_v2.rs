// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{PlanContent, PlanPriority};
use serde_json::json;

#[test]
fn encode_initialize_v2_uses_info_and_omits_fs_and_terminal() {
    let (method, params) = encode_initialize();
    assert_eq!(method, "initialize");
    assert_eq!(params["protocolVersion"], 2);
    assert_eq!(params["info"]["name"], "devacp");
    assert_eq!(params["info"]["title"], "devacp");
    assert!(params.get("capabilities").is_some());
    assert!(params.get("clientCapabilities").is_none());
    assert!(params.get("clientInfo").is_none());
    assert!(params["capabilities"].get("fs").is_none());
    assert!(params["capabilities"].get("terminal").is_none());
    assert_eq!(params["capabilities"]["elicitation"]["form"], json!({}));
    assert_eq!(params["capabilities"]["elicitation"]["url"], json!({}));
}

#[test]
fn decode_initialize_v2_parses_info_capabilities_and_baseline_session_ops() {
    let raw = json!({
        "protocolVersion": 2,
        "info": {
            "name": "mock-v2",
            "title": "Mock Agent v2",
            "version": "2.0.0"
        },
        "capabilities": {
            "session": {
                "mcp": { "http": {}, "sse": false },
                "prompt": { "image": {}, "embeddedContext": {} },
                "resume": {},
                "fork": {},
                "title": {}
            }
        },
        "authMethods": [
            { "methodId": "oauth", "name": "OAuth", "type": "agent" }
        ]
    });

    let (version, init) = decode_initialize(raw).unwrap();
    assert_eq!(version, AcpVersion::V2);
    assert_eq!(init.protocol_version, 2);
    assert_eq!(
        init.agent_info.as_ref().and_then(|a| a.display_name()),
        Some("Mock Agent v2".to_string())
    );
    assert!(!init.supports_load_session());
    assert!(init.supports_http_mcp());
    assert!(!init.agent_capabilities.mcp.sse);
    assert!(init.agent_capabilities.prompt.image);
    assert!(!init.agent_capabilities.prompt.audio);
    assert!(init.agent_capabilities.prompt.embedded_context);
    assert!(init.supports_session_resume());
    assert!(init.agent_capabilities.session.fork);
    assert!(init.supports_session_title());
    assert!(init.supports_session_close());
    assert!(init.supports_session_delete());
    assert_eq!(init.auth_methods.len(), 1);
    assert_eq!(init.auth_methods[0].id, "oauth");
}

#[test]
fn decode_initialize_v2_downgrades_to_v1_when_agent_returns_1() {
    let raw = json!({
        "protocolVersion": 1,
        "agentInfo": {
            "name": "legacy-v1",
            "version": "1.2.3"
        },
        "agentCapabilities": {
            "loadSession": true,
            "mcpCapabilities": { "http": true },
            "sessionCapabilities": { "close": {} }
        },
        "authMethods": []
    });

    let (version, init) = decode_initialize(raw).unwrap();
    assert_eq!(version, AcpVersion::V1);
    assert_eq!(init.protocol_version, 1);
    assert!(init.supports_load_session());
    assert!(init.supports_http_mcp());
    assert!(init.supports_session_close());
    assert!(!init.supports_session_delete());
}

#[test]
fn parse_agent_capabilities_v2_honors_explicit_false_for_baseline_ops() {
    let caps = parse_agent_capabilities(&json!({
        "session": {
            "close": false,
            "delete": false
        }
    }));
    assert!(!caps.session.close);
    assert!(!caps.session.delete);
    assert!(!caps.load_session);
}

#[test]
fn encode_auth_v2_uses_auth_login_and_auth_logout() {
    let (login_method, login_params) = encode_authenticate("oauth-personal".to_string());
    assert_eq!(login_method, "auth/login");
    assert_eq!(login_params, json!({ "methodId": "oauth-personal" }));

    let (logout_method, logout_params) = encode_logout();
    assert_eq!(logout_method, "auth/logout");
    assert_eq!(logout_params, json!({}));

    let method: AuthMethod = serde_json::from_value(json!({
        "methodId": "cli-term",
        "name": "Terminal Login",
        "type": "terminal"
    }))
    .unwrap();
    assert_eq!(method.id, "cli-term");
    assert!(method.kind.is_terminal());
}

#[test]
fn encode_session_v2_sets_explicit_mcp_types_and_replay_from() {
    use crate::acp::types::McpHttpHeader;

    let (new_method, new_params) = encode_session_new(
        "/repo".to_string(),
        vec![
            McpServerSpec::Stdio {
                name: "devacp-repo".to_string(),
                command: "devacp".to_string(),
                args: vec!["mcp-serve".to_string()],
            },
            McpServerSpec::Http {
                name: "devacp-http".to_string(),
                url: "http://127.0.0.1:8080/mcp".to_string(),
                headers: vec![McpHttpHeader {
                    name: "Authorization".to_string(),
                    value: "Bearer tok".to_string(),
                }],
            },
        ],
    );
    assert_eq!(new_method, "session/new");
    assert_eq!(new_params["mcpServers"][0]["type"], "stdio");
    assert_eq!(new_params["mcpServers"][1]["type"], "http");

    let (res_method, res_no_replay) =
        encode_session_resume("s1".into(), "/repo".into(), vec![], None);
    assert_eq!(res_method, "session/resume");
    assert!(res_no_replay.get("replayFrom").is_none());

    let (res_method2, res_replay) = encode_session_resume(
        "s1".into(),
        "/repo".into(),
        vec![],
        Some(SessionReplayFrom::Start),
    );
    assert_eq!(res_method2, "session/resume");
    assert_eq!(res_replay["replayFrom"], json!({ "type": "start" }));

    let (load_method, load_params) = encode_session_load("s1".into(), "/repo".into(), vec![]);
    assert_eq!(load_method, "session/resume");
    assert_eq!(load_params["replayFrom"], json!({ "type": "start" }));

    let sess = decode_session_new(json!({
        "sessionId": "s-v2",
        "availableCommands": [{ "name": "review", "description": "Review code" }]
    }))
    .unwrap();
    assert_eq!(sess.session_id, "s-v2");
    assert_eq!(sess.available_commands.len(), 1);
    assert_eq!(sess.available_commands[0].name, "review");

    let (close_method, close_params) = encode_session_close("s-v2".into());
    assert_eq!(close_method, "session/close");
    assert_eq!(close_params, json!({ "sessionId": "s-v2" }));

    let (del_method, del_params) = encode_session_delete("s-v2".into());
    assert_eq!(del_method, "session/delete");
    assert_eq!(del_params, json!({ "sessionId": "s-v2" }));
}

#[test]
fn encode_prompt_includes_idempotency_key_and_parses_state_updates() {
    let (method, params) = encode_prompt("s-1".into(), vec![PromptBlock::text("hi")]);
    assert_eq!(method, "session/prompt");
    assert_eq!(params["sessionId"], "s-1");
    let key = params["idempotencyKey"].as_str().unwrap();
    assert!(Uuid::parse_str(key).is_ok(), "expected UUID, got: {key}");

    assert_eq!(
        decode_prompt_ack(json!({ "messageId": "msg-1" })).unwrap(),
        Some("msg-1".to_string())
    );
    assert_eq!(decode_prompt_ack(Value::Null).unwrap(), None);
    assert!(decode_prompt_ack(json!("bad")).is_err());

    assert!(matches!(
        parse_state_update(&json!({ "sessionUpdate": "state_update", "state": "running" })),
        V2SessionState::Running
    ));
    assert!(matches!(
        parse_state_update(&json!({ "sessionUpdate": "state_update", "state": "requires_action" })),
        V2SessionState::RequiresAction
    ));

    match parse_state_update(&json!({
        "sessionUpdate": "state_update",
        "state": "idle",
        "stopReason": "end_turn",
        "usage": { "totalTokens": 123 }
    })) {
        V2SessionState::Idle {
            stop_reason,
            usage,
            error,
        } => {
            assert_eq!(stop_reason, "end_turn");
            assert_eq!(usage.unwrap().total_tokens, Some(123));
            assert!(error.is_none());
        }
        other => panic!("expected Idle, got {other:?}"),
    }

    match parse_state_update(&json!({
        "sessionUpdate": "state_update",
        "state": {
            "type": "idle",
            "stopReason": "error",
            "error": { "code": -32000, "message": "boom" }
        }
    })) {
        V2SessionState::Idle {
            stop_reason, error, ..
        } => {
            assert_eq!(stop_reason, "error");
            assert_eq!(error.unwrap().message, "boom");
        }
        other => panic!("expected Idle error, got {other:?}"),
    }
}

#[test]
fn parses_v2_upserts_plan_update_notice_compaction_and_replay_complete() {
    match parse_session_update(&json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": "m-1",
        "content": { "type": "text", "text": "part" }
    })) {
        SessionUpdate::AgentMessageChunkWithId { message_id, text } => {
            assert_eq!(message_id, "m-1");
            assert_eq!(text, "part");
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "agent_message",
        "messageId": "m-1",
        "content": [{ "type": "text", "text": "Hello " }, { "type": "text", "text": "world" }]
    })) {
        SessionUpdate::AgentMessageUpsert { message_id, text } => {
            assert_eq!(message_id, "m-1");
            assert_eq!(text, "Hello world");
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "agent_thought",
        "messageId": "t-1",
        "content": [{ "type": "text", "text": "hmm" }]
    })) {
        SessionUpdate::AgentThoughtUpsert { message_id, text } => {
            assert_eq!(message_id, "t-1");
            assert_eq!(text, "hmm");
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "user_message",
        "messageId": "u-1",
        "content": [{ "type": "text", "text": "ask" }]
    })) {
        SessionUpdate::UserMessageUpsert { message_id, text } => {
            assert_eq!(message_id, "u-1");
            assert_eq!(text, "ask");
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "type": "items",
        "entries": [{ "content": "Build", "status": "in_progress", "priority": "high" }]
    })) {
        SessionUpdate::PlanUpdate(pu) => match pu.content {
            PlanContent::Items { entries } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].content, "Build");
            }
            other => panic!("unexpected: {other:?}"),
        },
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "type": "markdown",
        "path": "PLAN.md",
        "content": "- step one\n\n- step two"
    })) {
        SessionUpdate::PlanUpdate(pu) => match pu.content {
            PlanContent::Markdown { content, path } => {
                assert_eq!(path.as_deref(), Some("PLAN.md"));
                assert_eq!(content, "- step one\n\n- step two");
            }
            other => panic!("unexpected: {other:?}"),
        },
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({ "sessionUpdate": "plan_removed", "planId": "p1" })) {
        SessionUpdate::PlanRemoved { plan_id } => assert_eq!(plan_id, "p1"),
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "session_notice",
        "title": "Quota low",
        "severity": "warning",
        "description": "90% used"
    })) {
        SessionUpdate::SessionNotice {
            title,
            severity,
            description,
        } => {
            assert_eq!(title, "Quota low");
            assert_eq!(severity, NoticeSeverity::Warning);
            assert_eq!(description.as_deref(), Some("90% used"));
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "compaction_update",
        "status": "completed",
        "summary": [{ "type": "text", "text": "summarized history" }]
    })) {
        SessionUpdate::Compaction {
            status,
            summary,
            error,
        } => {
            assert_eq!(status.as_deref(), Some("completed"));
            assert_eq!(summary.as_deref(), Some("summarized history"));
            assert!(error.is_none());
        }
        other => panic!("unexpected: {other:?}"),
    }

    assert!(matches!(
        parse_session_update(&json!({ "sessionUpdate": "replay_complete" })),
        SessionUpdate::ReplayComplete
    ));
}

#[test]
fn decodes_cancel_request_notifications_and_ignores_invalid() {
    match decode_incoming(IncomingRpc::Notification {
        method: "$/cancel_request".to_string(),
        params: json!({ "requestId": 42 }),
    }) {
        DecodedIncoming::CancelRequest { request_id } => assert_eq!(request_id, json!(42)),
        other => panic!("expected CancelRequest, got {other:?}"),
    }

    match decode_incoming(IncomingRpc::Notification {
        method: "$/cancel_request".to_string(),
        params: json!({ "requestId": "req-abc" }),
    }) {
        DecodedIncoming::CancelRequest { request_id } => assert_eq!(request_id, json!("req-abc")),
        other => panic!("expected CancelRequest, got {other:?}"),
    }

    assert!(matches!(
        decode_incoming(IncomingRpc::Notification {
            method: "$/cancel_request".to_string(),
            params: json!({ "requestId": null }),
        }),
        DecodedIncoming::Ignored
    ));
    assert!(matches!(
        decode_incoming(IncomingRpc::Notification {
            method: "$/cancel_request".to_string(),
            params: json!({}),
        }),
        DecodedIncoming::Ignored
    ));
}

#[test]
fn parses_v2_nested_plan_update_items_and_markdown() {
    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "items",
            "planId": "plan-1",
            "entries": [{ "content": "Analyze codebase", "status": "in_progress", "priority": "high" }]
        }
    })) {
        SessionUpdate::PlanUpdate(pu) => {
            assert_eq!(pu.plan_id, "plan-1");
            match pu.content {
                PlanContent::Items { entries } => {
                    assert_eq!(entries.len(), 1);
                    assert_eq!(entries[0].content, "Analyze codebase");
                    assert_eq!(entries[0].status.as_deref(), Some("in_progress"));
                    assert_eq!(entries[0].priority, Some(PlanPriority::High));
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "markdown",
            "planId": "impl-plan",
            "path": "/repo/PLAN.md",
            "content": "## Steps\n- [ ] One\n\n- [ ] Two"
        }
    })) {
        SessionUpdate::PlanUpdate(pu) => {
            assert_eq!(pu.plan_id, "impl-plan");
            match pu.content {
                PlanContent::Markdown { content, path } => {
                    assert_eq!(path.as_deref(), Some("/repo/PLAN.md"));
                    assert_eq!(content, "## Steps\n- [ ] One\n\n- [ ] Two");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "markdown",
            "planId": "impl-plan",
            "path": null,
            "content": "## Steps\n- [ ] One"
        }
    })) {
        SessionUpdate::PlanUpdate(pu) => {
            assert_eq!(pu.plan_id, "impl-plan");
            match pu.content {
                PlanContent::Markdown { content, path } => {
                    assert!(path.is_none());
                    assert_eq!(content, "## Steps\n- [ ] One");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        other => panic!("unexpected: {other:?}"),
    }

    match parse_session_update(&json!({
        "sessionUpdate": "plan_update",
        "plan": null
    })) {
        SessionUpdate::PlanUpdate(pu) => {
            assert_eq!(pu.plan_id, "default");
            assert!(matches!(pu.content, PlanContent::Items { entries } if entries.is_empty()));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn decodes_v2_elicitation_request_and_complete_notification() {
    let req = decode_incoming(IncomingRpc::Request {
        id: json!(21),
        method: "elicitation/create".into(),
        params: json!({
            "mode": "url",
            "elicitationId": "el-v2",
            "url": "https://login.example.com/auth",
            "message": "Authorize"
        }),
    });
    assert!(matches!(
        req,
        DecodedIncoming::ElicitationRequest { rpc_id, .. } if rpc_id == json!(21)
    ));

    let done = decode_incoming(IncomingRpc::Notification {
        method: "notifications/elicitation/complete".into(),
        params: json!({ "elicitationId": "el-v2" }),
    });
    assert!(matches!(
        done,
        DecodedIncoming::ElicitationComplete { elicitation_id } if elicitation_id == "el-v2"
    ));
}

#[test]
fn v2_parses_quota_capability_and_status_update_notification() {
    let raw = json!({
        "protocolVersion": 2,
        "info": { "name": "mock-v2", "version": "2.0.0" },
        "capabilities": { "quota": {} }
    });
    let (version, init) = decode_initialize(raw).unwrap();
    assert_eq!(version, AcpVersion::V2);
    assert!(init.supports_quota());
    assert!(init.agent_capabilities.summary_labels().contains(&"quota"));

    let decoded = decode_incoming(IncomingRpc::Notification {
        method: "quota/status_update".into(),
        params: json!({
            "pools": [{
                "poolId": "default",
                "label": "Default Pool",
                "meters": [{
                    "meterId": "weekly",
                    "label": "Weekly",
                    "usedPercent": 33.0,
                    "window": "P7D"
                }]
            }]
        }),
    });
    match decoded {
        DecodedIncoming::QuotaStatusUpdate(snap) => {
            assert_eq!(snap.pools.len(), 1);
            assert_eq!(snap.pools[0].id, "default");
            assert_eq!(snap.pools[0].meters[0].used_percent, Some(33.0));
        }
        other => panic!("expected QuotaStatusUpdate, got {other:?}"),
    }
}
