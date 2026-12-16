// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn podman_http_bind_and_advertise_defaults_and_overrides() {
    assert_eq!(
        podman_http_bind_and_advertise(None, "127.0.0.1:0", None),
        ("127.0.0.1:0", None)
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("bridge"), "127.0.0.1:0", None),
        ("0.0.0.0:0", Some("http://host.containers.internal:{port}/mcp"))
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("bridge"), "10.0.2.2:8080", None),
        ("10.0.2.2:8080", Some("http://host.containers.internal:{port}/mcp"))
    );
    assert_eq!(
        podman_http_bind_and_advertise(
            Some("bridge"),
            "127.0.0.1:0",
            Some("http://custom.internal:{port}/mcp")
        ),
        ("127.0.0.1:0", Some("http://custom.internal:{port}/mcp"))
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("host"), "127.0.0.1:0", None),
        ("127.0.0.1:0", None)
    );
}

#[test]
fn is_loopback_http_url_detects_loopback_authorities() {
    assert!(is_loopback_http_url("http://127.0.0.1:1234/mcp"));
    assert!(is_loopback_http_url("http://localhost:8080/mcp"));
    assert!(is_loopback_http_url("http://[::1]:9000/mcp"));
    assert!(is_loopback_http_url("https://LOCALHOST/mcp"));
    assert!(!is_loopback_http_url(
        "http://host.containers.internal:1234/mcp"
    ));
    assert!(!is_loopback_http_url("http://10.88.0.1:1234/mcp"));
}

#[tokio::test]
async fn http_server_reuse_compatibility_checks_podman_host_and_ssh() {
    use crate::mcp::tools::McpToolContext;
    use crate::repo::RepoContext;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let repo = Arc::new(RepoContext::discover(Some(tmp.path())).unwrap());

    let host_srv = EmbeddedHttpMcp::start_with_context(
        Arc::clone(&repo),
        "127.0.0.1:0",
        None,
        McpToolContext::default(),
    )
    .await
    .unwrap();
    assert!(http_server_compatible_for_host(&host_srv, None));
    assert!(http_server_compatible_for_ssh(&host_srv, None));
    assert!(http_server_compatible_for_podman(&host_srv, None));
    assert!(http_server_compatible_for_podman(&host_srv, Some("host")));
    assert!(!http_server_compatible_for_podman(
        &host_srv,
        Some("bridge")
    ));
    host_srv.shutdown().await;

    let podman_srv = EmbeddedHttpMcp::start_with_context(
        Arc::clone(&repo),
        "0.0.0.0:0",
        Some("http://host.containers.internal:{port}/mcp"),
        McpToolContext::default(),
    )
    .await
    .unwrap();
    assert!(!http_server_compatible_for_podman(&podman_srv, None));
    assert!(http_server_compatible_for_podman(
        &podman_srv,
        Some("bridge")
    ));
    assert!(!http_server_compatible_for_podman(
        &podman_srv,
        Some("host")
    ));
    assert!(!http_server_compatible_for_host(&podman_srv, None));
    assert!(!http_server_compatible_for_ssh(&podman_srv, None));
    assert!(http_server_compatible_for_host(
        &podman_srv,
        Some("http://host.containers.internal:{port}/mcp")
    ));
    podman_srv.shutdown().await;
}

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
        "mock-v2-agent.sh",
        "IFS= read -r _req\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":2,\"agentInfo\":{\"name\":\"future\",\"title\":\"Future Agent\"}}}'\nIFS= read -r _hold || true\n",
    );
    let spec = AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: tmp.path().to_path_buf(),
        podman_container_name: None,
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let err = client.initialize().await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Unsupported ACP protocol version 2"), "got: {msg}");

    let status = client.child.lock().await.try_wait().unwrap();
    assert!(status.is_some(), "expected agent process to be shut down");
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_preserves_jsonrpc_error_data_for_auth_detection() {
    use crate::acp::protocol::is_auth_required_error;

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
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let err = client.initialize().await.unwrap_err();
    assert!(is_auth_required_error(&err), "expected auth error, got: {err:#}");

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
    let (current_model, models) = sess.resolved_models();
    assert_eq!(current_model, "m2");
    assert_eq!(
        models.iter().map(|m| m.model_id.as_str()).collect::<Vec<_>>(),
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
    };

    let (client, _rx) = AcpClient::spawn_spec(&spec).unwrap();
    let res = client
        .set_config_option("s1".into(), "llm_model".into(), "m2".into())
        .await
        .unwrap();
    assert_eq!(res.config_options.len(), 1);
    assert_eq!(res.config_options[0].id, "llm_model");

    let null_res = client
        .set_config_option("s1".into(), "llm_model".into(), "m1".into())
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
