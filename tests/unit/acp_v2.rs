// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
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
