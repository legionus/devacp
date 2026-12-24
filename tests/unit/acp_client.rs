// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use std::collections::HashMap;

#[cfg(unix)]
fn write_mock_acp_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_rejects_unsupported_protocol_version_and_shuts_down_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v99-agent.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":99,\"info\":{\"name\":\"future\",\"title\":\"Future Agent\"}}}'\nIFS= read -r _hold || true\n",
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let err = client.initialize().await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("Unsupported ACP protocol version 99"),
        "got: {msg}"
    );

    let exited = client.try_wait_exited().await.unwrap();
    assert!(exited, "expected agent process to be shut down");
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_preserves_jsonrpc_error_data_for_auth_detection() {
    use crate::acp::types::{JsonRpcError, is_auth_required_error};

    let tmp = tempfile::tempdir().unwrap();
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-auth-err-agent.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"Access denied\",\"data\":{\"reason\":\"authentication_required\"}}}'\nIFS= read -r _hold || true\n",
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let err = client.initialize().await.unwrap_err();
    assert!(
        is_auth_required_error(&err),
        "expected auth error, got: {err:#}"
    );

    let rpc = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .expect("expected JsonRpcError in error chain");
    assert_eq!(
        rpc.data,
        Some(serde_json::json!({"reason": "authentication_required"}))
    );
    assert!(
        err.to_string().contains("authentication_required"),
        "got: {}",
        err
    );

    client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn session_load_tolerates_grouped_boolean_and_broken_config_options() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let script = write_mock_acp_script(
        tmp.path(),
        "mock-session-load.sh",
        concat!(
            "IFS= read -r _req\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"configOptions\":[",
            "{\"id\":\"model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m2\",",
            "\"options\":[{\"group\":\"p1\",\"name\":\"Provider 1\",\"options\":[{\"value\":\"m1\",\"name\":\"Model 1\"},{\"value\":\"m2\",\"name\":\"Model 2\"}]}]},",
            "{\"id\":\"autoApprove\",\"category\":\"behavior\",\"type\":\"boolean\",\"currentValue\":true},",
            "\"not-an-object\",null,{\"id\":5}",
            "]}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let sess = client
        .session_load("sess-1".to_string(), &repo, vec![])
        .await
        .unwrap();
    assert_eq!(sess.session_id, "sess-1");
    assert_eq!(sess.config_options.len(), 2);
    assert!(!sess.config_options[0].is_boolean());
    assert!(sess.config_options[1].is_boolean());
    assert_eq!(sess.current_model, "m2");
    assert_eq!(
        sess.available_models
            .iter()
            .map(|m| m.model_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2"]
    );
    client.shutdown().await;

    let bad_script = write_mock_acp_script(
        tmp.path(),
        "mock-session-load-bad-opts.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sessionId\":\"sess-2\",\"configOptions\":\"not-an-array\"}}'\nIFS= read -r _hold || true\n",
    );
    let bad_spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![bad_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };
    let (bad_client, _rx) = AcpClient::spawn_spec(&bad_spec).unwrap();
    let bad_sess = bad_client
        .session_load("sess-old".to_string(), &repo, vec![])
        .await
        .unwrap();
    assert_eq!(bad_sess.session_id, "sess-2");
    assert!(bad_sess.config_options.is_empty());
    bad_client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn set_config_option_decodes_typed_response_and_set_model_sends_params() {
    let tmp = tempfile::tempdir().unwrap();
    let req_log = tmp.path().join("requests.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-set-config-and-model.sh",
        &format!(
            concat!(
                "IFS= read -r req1\n",
                "printf '%s\\n' \"$req1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"configOptions\":[{{\"id\":\"llm_model\",\"category\":\"model\",\"type\":\"select\",\"currentValue\":\"m2\",\"options\":[{{\"value\":\"m1\",\"name\":\"M1\"}},{{\"value\":\"m2\",\"name\":\"M2\"}}]}}]}}}}'\n",
                "IFS= read -r req2\n",
                "printf '%s\\n' \"$req2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}}'\n",
                "IFS= read -r req3\n",
                "printf '%s\\n' \"$req3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            req_log.display(),
            req_log.display(),
            req_log.display()
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    use crate::acp::types::ConfigOptionValue;
    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let res = client
        .set_config_option(
            "s1".into(),
            "llm_model".into(),
            ConfigOptionValue::String("m2".into()),
        )
        .await
        .unwrap();
    assert_eq!(res.config_options.len(), 1);
    assert_eq!(res.config_options[0].id, "llm_model");

    let null_res = client
        .set_config_option(
            "s1".into(),
            "llm_model".into(),
            ConfigOptionValue::String("m1".into()),
        )
        .await
        .unwrap();
    assert!(null_res.config_options.is_empty());

    client
        .set_model("s1".into(), "legacy-m1".into())
        .await
        .unwrap();
    client.shutdown().await;

    let logged = std::fs::read_to_string(&req_log).unwrap();
    let lines: Vec<serde_json::Value> = logged
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["method"], "session/set_config_option");
    assert_eq!(lines[0]["params"]["configId"], "llm_model");
    assert_eq!(lines[0]["params"]["value"], "m2");
    assert_eq!(lines[2]["method"], "session/set_model");
    assert_eq!(lines[2]["params"]["sessionId"], "s1");
    assert_eq!(lines[2]["params"]["modelId"], "legacy-m1");
}

#[cfg(unix)]
#[tokio::test]
async fn handshake_session_new_prompt_and_cancel_lifecycle() {
    use crate::acp::types::{McpHttpHeader, PromptBlock, SessionUpdate};

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let req_log = tmp.path().join("lifecycle.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-lifecycle.sh",
        &format!(
            concat!(
                "IFS= read -r req1\n",
                "printf '%s\\n' \"$req1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"mock-acp\",\"title\":\"Mock ACP\"}},\"agentCapabilities\":{{\"loadSession\":true,\"mcpCapabilities\":{{\"http\":true}},\"promptCapabilities\":{{\"image\":true}},\"sessionCapabilities\":{{\"delete\":{{}}}}}}}}}}'\n",
                "IFS= read -r req2\n",
                "printf '%s\\n' \"$req2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"sessionId\":\"s-life\",\"modes\":{{\"currentModeId\":\"build\",\"availableModes\":[{{\"id\":\"build\",\"name\":\"Build\"}}]}},\"models\":{{\"currentModelId\":\"m1\",\"availableModels\":[{{\"modelId\":\"m1\",\"name\":\"Model 1\"}}]}},\"availableCommands\":[{{\"name\":\"review\",\"description\":\"Review\"}}]}}}}'\n",
                "IFS= read -r req3\n",
                "printf '%s\\n' \"$req3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-life\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Hello\"}}}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"stopReason\":\"end_turn\",\"usage\":{{\"totalTokens\":420}}}}}}'\n",
                "IFS= read -r req4\n",
                "printf '%s\\n' \"$req4\" >> '{}'\n",
                "IFS= read -r _hold || true\n",
            ),
            req_log.display(),
            req_log.display(),
            req_log.display(),
            req_log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    let init = client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V1);
    assert!(init.supports_load_session());
    assert!(init.supports_http_mcp());
    assert!(init.agent_capabilities.prompt.image);
    assert!(init.supports_session_delete());

    let sess = client
        .session_new(
            &repo,
            vec![
                McpServerSpec::Stdio {
                    name: "local-mcp".into(),
                    command: "/usr/bin/mcp".into(),
                    args: vec!["--stdio".into()],
                },
                McpServerSpec::Http {
                    name: "devacp-repo".into(),
                    url: "http://127.0.0.1:9999/mcp".into(),
                    headers: vec![McpHttpHeader {
                        name: "Authorization".into(),
                        value: "Bearer secret".into(),
                    }],
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(sess.session_id, "s-life");
    assert_eq!(sess.current_mode, "build");
    assert_eq!(sess.current_model, "m1");
    assert_eq!(sess.available_commands.len(), 1);
    assert_eq!(sess.available_commands[0].name, "review");

    client.prompt_async("s-life".into(), vec![PromptBlock::text("Say hi")]);
    let mut streamed = String::new();
    loop {
        match rx.recv().await.unwrap() {
            AcpEvent::SessionUpdate {
                session_id,
                update: SessionUpdate::AgentMessageChunk(chunk),
            } => {
                assert_eq!(session_id.as_deref(), Some("s-life"));
                streamed.push_str(&chunk);
            }
            AcpEvent::TurnFinished { session_id, result } => {
                assert_eq!(session_id, "s-life");
                let outcome = result.unwrap();
                assert_eq!(outcome.stop_reason, "end_turn");
                assert_eq!(
                    outcome
                        .usage
                        .as_ref()
                        .and_then(|u| u.fallback_used_tokens()),
                    Some(420)
                );
                break;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(streamed, "Hello");

    client.cancel("s-life".into()).unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(&req_log)
            && content.lines().count() >= 4
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    client.shutdown().await;

    let logged: Vec<serde_json::Value> = std::fs::read_to_string(&req_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(logged.len(), 4);
    assert_eq!(logged[0]["method"], "initialize");
    assert_eq!(logged[1]["method"], "session/new");
    assert_eq!(logged[1]["params"]["mcpServers"][0]["name"], "local-mcp");
    assert!(logged[1]["params"]["mcpServers"][0].get("type").is_none());
    assert_eq!(logged[1]["params"]["mcpServers"][1]["type"], "http");
    assert_eq!(logged[2]["method"], "session/prompt");
    assert_eq!(logged[3]["method"], "session/cancel");
    assert_eq!(logged[3]["params"]["sessionId"], "s-life");
    assert!(logged[3].get("id").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn incoming_permission_request_and_unknown_method_handling() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("incoming.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-perm-and-unknown.sh",
        &format!(
            concat!(
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"session/request_permission\",\"params\":{{\"sessionId\":\"s-perm\",\"toolCall\":{{\"title\":\"Run pwd\",\"kind\":\"execute\"}},\"options\":[{{\"optionId\":\"allow\",\"name\":\"Allow\"}}]}}}}'\n",
                "IFS= read -r rep1\n",
                "printf '%s\\n' \"$rep1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"unknown/client_op\",\"params\":{{}}}}'\n",
                "IFS= read -r rep2\n",
                "printf '%s\\n' \"$rep2\" >> '{}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    match rx.recv().await.unwrap() {
        AcpEvent::PermissionRequest { req, reply } => {
            assert_eq!(req.session_id.as_deref(), Some("s-perm"));
            assert_eq!(req.tool_call.title.as_deref(), Some("Run pwd"));
            reply
                .send(PermissionOutcome::Selected("allow".into()))
                .unwrap();
        }
        other => panic!("expected PermissionRequest, got {other:?}"),
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(&log)
            && content.lines().count() >= 2
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    client.shutdown().await;

    let replies: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["id"], 10);
    assert_eq!(
        replies[0]["result"],
        serde_json::json!({"outcome": {"outcome": "selected", "optionId": "allow"}})
    );
    assert_eq!(replies[1]["id"], 11);
    assert_eq!(replies[1]["error"]["code"], -32601);
}

#[cfg(unix)]
#[tokio::test]
async fn authenticate_and_authenticate_async_emit_auth_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("auth.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-auth.sh",
        &format!(
            concat!(
                "IFS= read -r r1\n",
                "printf '%s\\n' \"$r1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'\n",
                "IFS= read -r r2\n",
                "printf '%s\\n' \"$r2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
                "IFS= read -r r3\n",
                "printf '%s\\n' \"$r3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":-32000,\"message\":\"Bad token\"}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V1),
    };

    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.authenticate("oauth-personal".into()).await.unwrap();

    client.authenticate_async("api-key".into());
    match rx.recv().await.unwrap() {
        AcpEvent::AuthFinished { method_id, result } => {
            assert_eq!(method_id, "api-key");
            assert!(result.is_ok());
        }
        other => panic!("expected AuthFinished ok, got {other:?}"),
    }

    client.authenticate_async("bad-key".into());
    match rx.recv().await.unwrap() {
        AcpEvent::AuthFinished { method_id, result } => {
            assert_eq!(method_id, "bad-key");
            let err = result.unwrap_err();
            assert!(err.contains("Bad token"), "got: {err}");
        }
        other => panic!("expected AuthFinished err, got {other:?}"),
    }

    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0]["method"], "authenticate");
    assert_eq!(reqs[0]["params"]["methodId"], "oauth-personal");
    assert_eq!(reqs[1]["params"]["methodId"], "api-key");
    assert_eq!(reqs[2]["params"]["methodId"], "bad-key");
}

#[cfg(unix)]
#[tokio::test]
async fn session_close_sends_rpc_and_close_or_delete_respects_capability() {
    use crate::acp::types::{AgentCapabilities, InitializeResult, SessionCapabilities};
    use crate::tui::runner::actions::close_or_delete_acp_session;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("close.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-close.sh",
        &format!(
            concat!(
                "IFS= read -r r1\n",
                "printf '%s\\n' \"$r1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'\n",
                "IFS= read -r r2\n",
                "printf '%s\\n' \"$r2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: AgentCapabilities {
            session: SessionCapabilities {
                close: true,
                delete: true,
                ..Default::default()
            },
            ..Default::default()
        },
        auth_methods: vec![],
    };

    // delete_on_exit = false -> calls session/close and returns false.
    assert!(!close_or_delete_acp_session(&client, &init, "s-1", false).await);
    // delete_on_exit = true -> calls session/delete and returns true.
    assert!(close_or_delete_acp_session(&client, &init, "s-1", true).await);
    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["method"], "session/close");
    assert_eq!(reqs[0]["params"]["sessionId"], "s-1");
    assert_eq!(reqs[1]["method"], "session/delete");
    assert_eq!(reqs[1]["params"]["sessionId"], "s-1");
}

#[cfg(unix)]
#[tokio::test]
async fn session_resume_sends_rpc_and_decodes_state() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let log = tmp.path().join("resume.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-resume.sh",
        &format!(
            concat!(
                "IFS= read -r r1\n",
                "printf '%s\\n' \"$r1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"sessionId\":\"ses-42\",\"modes\":{{\"currentModeId\":\"code\",\"availableModes\":[{{\"id\":\"code\",\"name\":\"Code\"}}]}},\"models\":{{\"currentModelId\":\"m1\",\"availableModels\":[{{\"modelId\":\"m1\",\"name\":\"Model 1\"}}]}}}}}}'\n",
            ),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let state = client
        .session_resume("ses-42".into(), &repo, vec![], None)
        .await
        .unwrap();
    client.shutdown().await;

    assert_eq!(state.session_id, "ses-42");
    assert_eq!(state.current_mode, "code");
    assert_eq!(state.current_model, "m1");

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["method"], "session/resume");
    assert_eq!(reqs[0]["params"]["sessionId"], "ses-42");
    assert_eq!(
        reqs[0]["params"]["cwd"],
        repo.root.to_string_lossy().as_ref()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn session_set_title_sends_rpc_with_params() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("set_title.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-set-title.sh",
        &format!(
            concat!(
                "IFS= read -r r1\n",
                "printf '%s\\n' \"$r1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'\n",
            ),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    client
        .session_set_title("ses-77".into(), "Fix parser edge case".into())
        .await
        .unwrap();
    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["method"], "session/set_title");
    assert_eq!(reqs[0]["params"]["sessionId"], "ses-77");
    assert_eq!(reqs[0]["params"]["title"], "Fix parser edge case");
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_negotiates_v2_and_downgrades_to_v1() {
    let tmp = tempfile::tempdir().unwrap();

    // Case 1: v2 -> v2
    let v2_script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-ok.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":2,\"info\":{\"name\":\"v2\",\"title\":\"Agent V2\"},\"capabilities\":{\"session\":{\"mcp\":{\"http\":{}}}}}}'\nIFS= read -r _hold || true\n",
    );
    let v2_spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![v2_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };
    let (client, _rx) = AcpClient::spawn_spec(&v2_spec).unwrap();
    let init = client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V2);
    assert_eq!(init.protocol_version, 2);
    assert!(init.supports_http_mcp());
    assert!(init.supports_session_close());
    client.shutdown().await;

    // Case 2: v2 -> v1 downgrade via response
    let down_script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-down.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentInfo\":{\"name\":\"v1\"},\"agentCapabilities\":{\"loadSession\":true}}}'\nIFS= read -r _hold || true\n",
    );
    let down_spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![down_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };
    let (client, _rx) = AcpClient::spawn_spec(&down_spec).unwrap();
    let init = client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V1);
    assert_eq!(init.protocol_version, 1);
    assert!(init.supports_load_session());
    client.shutdown().await;

    // Case 3: v2 rejected with -32022 -> retries v1
    let log = tmp.path().join("retry-v1.jsonl");
    let retry_script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-retry.sh",
        &format!(
            concat!(
                "IFS= read -r req1\n",
                "printf '%s\\n' \"$req1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":-32022,\"message\":\"unsupported\"}}}}'\n",
                "IFS= read -r req2\n",
                "printf '%s\\n' \"$req2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"strict-v1\"}}}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let retry_spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![retry_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };
    let (client, _rx) = AcpClient::spawn_spec(&retry_spec).unwrap();
    let init = client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V1);
    assert_eq!(init.protocol_version, 1);
    client.shutdown().await;
    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["params"]["protocolVersion"], 2);
    assert_eq!(reqs[1]["params"]["protocolVersion"], 1);
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_respects_forced_acp_version() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("forced.jsonl");
    let v1_script = write_mock_acp_script(
        tmp.path(),
        "mock-forced-v1.sh",
        &format!(
            concat!(
                "IFS= read -r req1\n",
                "printf '%s\\n' \"$req1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"v1\"}}}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
        ),
    );
    let forced_v1 = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![v1_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V1),
    };
    let (client, _rx) = AcpClient::spawn_spec(&forced_v1).unwrap();
    client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V1);
    client.shutdown().await;
    let req: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&log).unwrap().trim()).unwrap();
    assert_eq!(req["params"]["protocolVersion"], 1);

    let forced_v2 = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![v1_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, _rx) = AcpClient::spawn_spec(&forced_v2).unwrap();
    let err = client.initialize().await.unwrap_err().to_string();
    assert!(err.contains("requires version 2"), "got: {err}");
    assert!(client.try_wait_exited().await.unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn v2_auth_login_and_logout_and_v1_logout_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("auth-v2.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-auth.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"v2\"}},\"authMethods\":[{{\"methodId\":\"oauth\",\"name\":\"OAuth\",\"type\":\"agent\"}}]}}}}'\n",
                "IFS= read -r req2\n",
                "printf '%s\\n' \"$req2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
                "IFS= read -r req3\n",
                "printf '%s\\n' \"$req3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();
    client.authenticate("oauth".to_string()).await.unwrap();
    client.logout().await.unwrap();
    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["method"], "auth/login");
    assert_eq!(reqs[0]["params"]["methodId"], "oauth");
    assert_eq!(reqs[1]["method"], "auth/logout");
    assert_eq!(reqs[1]["params"], serde_json::json!({}));

    // V1 rejects logout() without sending an RPC.
    let v1_script = write_mock_acp_script(
        tmp.path(),
        "mock-v1-no-logout.sh",
        "IFS= read -r _init\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}'\nIFS= read -r _hold || true\n",
    );
    let v1_spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![v1_script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V1),
    };
    let (v1_client, _rx) = AcpClient::spawn_spec(&v1_spec).unwrap();
    v1_client.initialize().await.unwrap();
    let err = v1_client.logout().await.unwrap_err().to_string();
    assert!(err.contains("protocol v2"), "got: {err}");
    v1_client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn v2_session_new_resume_close_delete_use_v2_wire_format() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let log = tmp.path().join("sess-v2.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-sess.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"v2\"}}}}}}'\n",
                "IFS= read -r r2\nprintf '%s\\n' \"$r2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"sessionId\":\"s2\",\"availableCommands\":[{{\"name\":\"plan\",\"description\":\"Plan\"}}]}}}}'\n",
                "IFS= read -r r3\nprintf '%s\\n' \"$r3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"sessionId\":\"s2\"}}}}'\n",
                "IFS= read -r r4\nprintf '%s\\n' \"$r4\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{{\"sessionId\":\"s2\"}}}}'\n",
                "IFS= read -r r5\nprintf '%s\\n' \"$r5\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{{}}}}'\n",
                "IFS= read -r r6\nprintf '%s\\n' \"$r6\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":6,\"result\":{{}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
            log.display(),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();
    let s = client
        .session_new(
            &repo,
            vec![McpServerSpec::Stdio {
                name: "devacp-repo".into(),
                command: "devacp".into(),
                args: vec!["mcp-serve".into()],
            }],
        )
        .await
        .unwrap();
    assert_eq!(s.available_commands.len(), 1);
    client
        .session_resume("s2".into(), &repo, vec![], None)
        .await
        .unwrap();
    client
        .session_resume("s2".into(), &repo, vec![], Some(SessionReplayFrom::Start))
        .await
        .unwrap();
    client.session_close("s2".into()).await.unwrap();
    client.session_delete("s2".into()).await.unwrap();
    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 5);
    assert_eq!(reqs[0]["method"], "session/new");
    assert_eq!(reqs[0]["params"]["mcpServers"][0]["type"], "stdio");
    assert_eq!(reqs[1]["method"], "session/resume");
    assert!(reqs[1]["params"].get("replayFrom").is_none());
    assert_eq!(reqs[2]["method"], "session/resume");
    assert_eq!(reqs[2]["params"]["replayFrom"]["type"], "start");
    assert_eq!(reqs[3]["method"], "session/close");
    assert_eq!(reqs[4]["method"], "session/delete");
}

#[cfg(unix)]
#[tokio::test]
async fn v2_non_blocking_prompt_finishes_on_state_update_and_handles_errors() {
    use crate::acp::types::SessionUpdate;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("prompt-v2.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-prompt.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"v2\"}}}}}}'\n",
                // Unsolicited idle with no active turn must be ignored.
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\"}}}}}}'\n",
                // Turn 1: ACK immediately, stream chunk, then state_update idle end_turn.
                "IFS= read -r p1\nprintf '%s\\n' \"$p1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"messageId\":\"m-1\"}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Done\"}}}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\",\"usage\":{{\"totalTokens\":77}}}}}}}}'\n",
                // Turn 2: ACK immediately, then state_update idle error.
                "IFS= read -r p2\nprintf '%s\\n' \"$p2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"messageId\":\"m-2\"}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"error\",\"error\":{{\"code\":-32000,\"message\":\"rate limited\"}}}}}}}}'\n",
                // Turn 3: RPC rejected directly.
                "IFS= read -r p3\nprintf '%s\\n' \"$p3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":4,\"error\":{{\"code\":-32602,\"message\":\"bad prompt\"}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();

    // Turn 1
    client.prompt_async("s-1".into(), vec![PromptBlock::text("first")]);
    let mut got_chunk = false;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            AcpEvent::SessionUpdate {
                update: SessionUpdate::AgentMessageChunk(t),
                ..
            } => {
                assert_eq!(t, "Done");
                got_chunk = true;
            }
            AcpEvent::TurnFinished { session_id, result } => {
                assert_eq!(session_id, "s-1");
                let out = result.unwrap();
                assert_eq!(out.stop_reason, "end_turn");
                assert_eq!(out.usage.unwrap().total_tokens, Some(77));
                break;
            }
            _ => {}
        }
    }
    assert!(got_chunk);

    // Turn 2
    client.prompt_async("s-1".into(), vec![PromptBlock::text("second")]);
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::TurnFinished { session_id, result } => {
            assert_eq!(session_id, "s-1");
            let err = result.unwrap_err();
            assert!(err.contains("rate limited"), "got: {err}");
        }
        other => panic!("expected TurnFinished Err, got {other:?}"),
    }

    // Turn 3
    client.prompt_async("s-1".into(), vec![PromptBlock::text("third")]);
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::TurnFinished { session_id, result } => {
            assert_eq!(session_id, "s-1");
            let err = result.unwrap_err();
            assert!(err.contains("bad prompt"), "got: {err}");
        }
        other => panic!("expected TurnFinished Err, got {other:?}"),
    }

    client.shutdown().await;
    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 3);
    for r in &reqs {
        assert_eq!(r["method"], "session/prompt");
        assert!(r["params"]["idempotencyKey"].as_str().is_some());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn v2_prompt_ignores_idle_state_update_sent_before_prompt_ack() {
    use crate::acp::types::SessionUpdate;

    let tmp = tempfile::tempdir().unwrap();
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-stale-idle.sh",
        concat!(
            "IFS= read -r _init\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":2,\"info\":{\"name\":\"v2\"}}}'\n",
            // Turn 1: stale idle arrives on stdout BEFORE the prompt ACK.
            "IFS= read -r _p1\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\"}}}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"messageId\":\"m-1\"}}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"After ACK\"}}}}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\",\"usage\":{\"totalTokens\":99}}}}'\n",
            // Turn 2: invalid ACK followed by unsolicited idle; only the ACK error may fire.
            "IFS= read -r _p2\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":123}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\"}}}'\n",
            // Turn 3 sentinel to verify no duplicate TurnFinished arrived from Turn 2.
            "IFS= read -r _p3\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"messageId\":\"m-3\"}}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"Turn 3\"}}}}'\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\",\"usage\":{\"totalTokens\":12}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();

    // Turn 1
    client.prompt_async("s-1".into(), vec![PromptBlock::text("first")]);
    let mut got_chunk = false;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            AcpEvent::SessionUpdate {
                update: SessionUpdate::AgentMessageChunk(t),
                ..
            } => {
                assert_eq!(t, "After ACK");
                got_chunk = true;
            }
            AcpEvent::TurnFinished { session_id, result } => {
                assert_eq!(session_id, "s-1");
                let out = result.unwrap();
                assert_eq!(out.stop_reason, "end_turn");
                assert_eq!(out.usage.unwrap().total_tokens, Some(99));
                break;
            }
            other => panic!("unexpected event in turn 1: {other:?}"),
        }
    }
    assert!(got_chunk);

    // Turn 2
    client.prompt_async("s-1".into(), vec![PromptBlock::text("second")]);
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::TurnFinished { session_id, result } => {
            assert_eq!(session_id, "s-1");
            let err = result.unwrap_err();
            assert!(
                err.contains("Invalid ACP v2 session/prompt response"),
                "got: {err}"
            );
        }
        other => panic!("expected TurnFinished Err in turn 2, got {other:?}"),
    }

    // Turn 3 proves the unsolicited idle after Turn 2's invalid ACK did not emit a second TurnFinished.
    client.prompt_async("s-1".into(), vec![PromptBlock::text("third")]);
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::SessionUpdate {
            update: SessionUpdate::AgentMessageChunk(t),
            ..
        } => {
            assert_eq!(t, "Turn 3");
        }
        other => panic!("expected Turn 3 chunk first, got {other:?}"),
    }
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::TurnFinished { session_id, result } => {
            assert_eq!(session_id, "s-1");
            assert_eq!(result.unwrap().usage.unwrap().total_tokens, Some(12));
        }
        other => panic!("expected Turn 3 TurnFinished, got {other:?}"),
    }

    client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn v2_cancel_request_closes_permission_reply_and_sends_32800() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("cancel-v2.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-cancel.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"v2\"}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/request_permission\",\"params\":{{\"sessionId\":\"s1\",\"toolCall\":{{\"title\":\"Run\"}},\"options\":[{{\"optionId\":\"allow\",\"name\":\"Allow\"}}]}}}}'\n",
                "sleep 0.1\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"$/cancel_request\",\"params\":{{\"requestId\":42}}}}'\n",
                "IFS= read -r rep\n",
                "printf '%s\\n' \"$rep\" >> '{}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();

    let reply = match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::PermissionRequest { reply, .. } => reply,
        other => panic!("expected PermissionRequest, got {other:?}"),
    };

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !reply.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected reply sender to close after $/cancel_request");

    // Wait briefly for the -32800 response to flush to log.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while std::fs::read_to_string(&log)
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(client.active_incoming_len(), 0);
    client.shutdown().await;

    let rep: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&log).unwrap().trim()).unwrap();
    assert_eq!(rep["id"], 42);
    assert_eq!(rep["error"]["code"], -32800);
}

#[cfg(unix)]
#[tokio::test]
async fn v2_full_lifecycle_against_mock_stdio_agent() {
    use crate::acp::types::{NoticeSeverity, SessionUpdate};

    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let log = tmp.path().join("v2-lifecycle.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-v2-full.sh",
        &format!(
            concat!(
                "IFS= read -r r1\nprintf '%s\\n' \"$r1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"full-v2\",\"title\":\"Full V2\"}},\"capabilities\":{{\"session\":{{\"mcp\":{{\"http\":{{}}}}}}}},\"authMethods\":[{{\"methodId\":\"tok\",\"name\":\"Token\",\"type\":\"agent\"}}]}}}}'\n",
                "IFS= read -r r2\nprintf '%s\\n' \"$r2\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
                "IFS= read -r r3\nprintf '%s\\n' \"$r3\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"sessionId\":\"s-v2\",\"availableCommands\":[{{\"name\":\"lint\",\"description\":\"Lint\"}}]}}}}'\n",
                "IFS= read -r r4\nprintf '%s\\n' \"$r4\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{{\"messageId\":\"m-user\"}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-v2\",\"update\":{{\"sessionUpdate\":\"agent_thought\",\"messageId\":\"t1\",\"content\":[{{\"type\":\"text\",\"text\":\"Plan\"}}]}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-v2\",\"update\":{{\"sessionUpdate\":\"plan_update\",\"plan\":{{\"type\":\"items\",\"planId\":\"p1\",\"entries\":[{{\"content\":\"Answer\",\"status\":\"completed\"}}]}}}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-v2\",\"update\":{{\"sessionUpdate\":\"session_notice\",\"title\":\"Heads up\",\"severity\":\"info\"}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-v2\",\"update\":{{\"sessionUpdate\":\"agent_message\",\"messageId\":\"a1\",\"content\":[{{\"type\":\"text\",\"text\":\"Hi v2\"}}]}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-v2\",\"update\":{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"end_turn\",\"usage\":{{\"totalTokens\":55}}}}}}}}'\n",
                "IFS= read -r r5\nprintf '%s\\n' \"$r5\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{{}}}}'\n",
                "IFS= read -r r6\nprintf '%s\\n' \"$r6\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":6,\"result\":{{}}}}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
            log.display(),
            log.display(),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    let init = client.initialize().await.unwrap();
    assert_eq!(client.version(), AcpVersion::V2);
    assert!(init.supports_http_mcp());
    assert!(init.supports_session_close());

    client.authenticate("tok".into()).await.unwrap();
    let sess = client
        .session_new(
            &repo,
            vec![McpServerSpec::Stdio {
                name: "devacp-repo".into(),
                command: "devacp".into(),
                args: vec!["mcp-serve".into()],
            }],
        )
        .await
        .unwrap();
    assert_eq!(sess.session_id, "s-v2");
    assert_eq!(sess.available_commands[0].name, "lint");

    client.prompt_async("s-v2".into(), vec![PromptBlock::text("hello")]);
    let mut saw_thought = false;
    let mut saw_plan = false;
    let mut saw_notice = false;
    let mut saw_msg = false;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            AcpEvent::SessionUpdate { update, .. } => match update {
                SessionUpdate::AgentThoughtUpsert { text, .. } => {
                    assert_eq!(text, "Plan");
                    saw_thought = true;
                }
                SessionUpdate::PlanUpdate(pu) => {
                    assert_eq!(pu.plan_id, "p1");
                    assert!(matches!(
                        pu.content,
                        crate::acp::types::PlanContent::Items { entries } if entries.len() == 1
                    ));
                    saw_plan = true;
                }
                SessionUpdate::SessionNotice {
                    title, severity, ..
                } => {
                    assert_eq!(title, "Heads up");
                    assert_eq!(severity, NoticeSeverity::Info);
                    saw_notice = true;
                }
                SessionUpdate::AgentMessageUpsert { text, .. } => {
                    assert_eq!(text, "Hi v2");
                    saw_msg = true;
                }
                _ => {}
            },
            AcpEvent::TurnFinished { session_id, result } => {
                assert_eq!(session_id, "s-v2");
                assert_eq!(result.unwrap().usage.unwrap().total_tokens, Some(55));
                break;
            }
            _ => {}
        }
    }
    assert!(saw_thought && saw_plan && saw_notice && saw_msg);

    client.session_close("s-v2".into()).await.unwrap();
    client.logout().await.unwrap();
    client.shutdown().await;

    let reqs: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reqs.len(), 6);
    assert_eq!(reqs[0]["method"], "initialize");
    assert_eq!(reqs[0]["params"]["protocolVersion"], 2);
    assert!(reqs[0]["params"]["capabilities"].get("fs").is_none());
    assert_eq!(reqs[1]["method"], "auth/login");
    assert_eq!(reqs[2]["method"], "session/new");
    assert_eq!(reqs[2]["params"]["mcpServers"][0]["type"], "stdio");
    assert_eq!(reqs[3]["method"], "session/prompt");
    assert!(reqs[3]["params"]["idempotencyKey"].as_str().is_some());
    assert_eq!(reqs[4]["method"], "session/close");
    assert_eq!(reqs[5]["method"], "auth/logout");
}

#[cfg(unix)]
#[tokio::test]
async fn handles_v1_form_elicitation_and_invalid_params_error() {
    use crate::acp::elicitation::{ElicitationMode, ElicitationOutcome, ElicitationValue};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("elicit-v1.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-elicit-v1.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{{}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":50,\"method\":\"elicitation/create\",\"params\":{{\"mode\":\"invalid\",\"message\":\"nope\"}}}}'\n",
                "IFS= read -r rep_bad\nprintf '%s\\n' \"$rep_bad\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":51,\"method\":\"elicitation/create\",\"params\":{{\"sessionId\":\"s1\",\"mode\":\"form\",\"message\":\"Need info\",\"requestedSchema\":{{\"type\":\"object\",\"properties\":{{\"name\":{{\"type\":\"string\"}}}}}}}}}}'\n",
                "IFS= read -r rep_ok\nprintf '%s\\n' \"$rep_ok\" >> '{}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V1),
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();

    let (req, reply) = match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::ElicitationRequest { req, reply } => (req, reply),
        other => panic!("expected ElicitationRequest, got {other:?}"),
    };
    assert!(matches!(req.mode, ElicitationMode::Form { ref fields } if fields.len() == 1));
    let mut content = BTreeMap::new();
    content.insert("name".into(), ElicitationValue::String("alice".into()));
    reply
        .send(ElicitationOutcome::Accept {
            content: Some(content),
        })
        .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
            < 2
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    client.shutdown().await;

    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["id"], 50);
    assert_eq!(lines[0]["error"]["code"], -32602);
    assert_eq!(lines[1]["id"], 51);
    assert_eq!(lines[1]["result"]["action"], "accept");
    assert_eq!(lines[1]["result"]["content"]["name"], "alice");
}

#[cfg(unix)]
#[tokio::test]
async fn handles_v2_url_elicitation_complete_and_cancel_request() {
    use crate::acp::elicitation::{ElicitationMode, ElicitationOutcome};

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("elicit-v2.jsonl");
    let script = write_mock_acp_script(
        tmp.path(),
        "mock-elicit-v2.sh",
        &format!(
            concat!(
                "IFS= read -r _init\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":2,\"info\":{{\"name\":\"v2\"}}}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":60,\"method\":\"elicitation/create\",\"params\":{{\"sessionId\":\"s2\",\"mode\":\"url\",\"elicitationId\":\"el-2\",\"url\":\"https://example.com/auth\",\"message\":\"Sign in\"}}}}'\n",
                "IFS= read -r rep1\nprintf '%s\\n' \"$rep1\" >> '{}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"elicitation/complete\",\"params\":{{\"elicitationId\":\"el-2\"}}}}'\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":61,\"method\":\"elicitation/create\",\"params\":{{\"sessionId\":\"s2\",\"mode\":\"form\",\"message\":\"Cancel me\",\"requestedSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}}}'\n",
                "sleep 0.1\n",
                "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"$/cancel_request\",\"params\":{{\"requestId\":61}}}}'\n",
                "IFS= read -r rep2\nprintf '%s\\n' \"$rep2\" >> '{}'\n",
                "IFS= read -r _hold || true\n",
            ),
            log.display(),
            log.display(),
        ),
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: Some(AcpVersion::V2),
    };
    let (client, mut rx) = AcpClient::spawn_spec(&spec).unwrap();
    client.initialize().await.unwrap();

    let (req, reply) = match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::ElicitationRequest { req, reply } => (req, reply),
        other => panic!("expected ElicitationRequest, got {other:?}"),
    };
    assert!(
        matches!(req.mode, ElicitationMode::Url { ref elicitation_id, .. } if elicitation_id == "el-2")
    );
    reply
        .send(ElicitationOutcome::Accept { content: None })
        .unwrap();

    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::ElicitationComplete { elicitation_id } => {
            assert_eq!(elicitation_id, "el-2");
        }
        other => panic!("expected ElicitationComplete, got {other:?}"),
    }

    let cancel_reply = match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        AcpEvent::ElicitationRequest { reply, .. } => reply,
        other => panic!("expected second ElicitationRequest, got {other:?}"),
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !cancel_reply.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
            < 2
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    client.shutdown().await;

    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["id"], 60);
    assert_eq!(lines[0]["result"]["action"], "accept");
    assert_eq!(lines[1]["id"], 61);
    assert_eq!(lines[1]["error"]["code"], -32800);
}
