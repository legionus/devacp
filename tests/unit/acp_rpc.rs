// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[cfg(unix)]
fn mock_spec(dir: &std::path::Path, name: &str, body: &str) -> AgentLaunchSpec {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    AgentLaunchSpec {
        program: "/bin/sh".to_string(),
        args: vec![path.to_string_lossy().into_owned()],
        env: HashMap::new(),
        cwd: dir.to_path_buf(),
        podman_container_name: None,
        preferred_acp_version: None,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_framing_roundtrip_and_incoming_id_tracking() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("wire.jsonl");
    let script = format!(
        concat!(
            "printf '%s\\n' 'agent booting' >&2\n",
            "IFS= read -r req1\n",
            "printf '%s\\n' \"$req1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"pong\":true}}}}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"custom/notice\",\"params\":{{\"ok\":1}}}}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":\"srv-1\",\"method\":\"custom/ask\",\"params\":{{\"q\":\"hi\"}}}}'\n",
            "IFS= read -r rep1\n",
            "printf '%s\\n' \"$rep1\" >> '{}'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"custom/fail\",\"params\":{{}}}}'\n",
            "IFS= read -r rep2\n",
            "printf '%s\\n' \"$rep2\" >> '{}'\n",
            "IFS= read -r notif1\n",
            "printf '%s\\n' \"$notif1\" >> '{}'\n",
            "IFS= read -r _hold || true\n",
        ),
        log.display(),
        log.display(),
        log.display(),
        log.display(),
    );
    let spec = mock_spec(tmp.path(), "rpc-roundtrip.sh", &script);
    let (transport, mut rx) = JsonRpcTransport::spawn_spec(&spec).unwrap();

    let res: Value = transport.request("ping", json!({"n": 1})).await.unwrap();
    assert_eq!(res, json!({"pong": true}));

    let mut saw_stderr = false;
    let mut saw_notice = false;
    loop {
        match rx.recv().await.unwrap() {
            TransportEvent::StderrLine(line) => {
                assert_eq!(line, "agent booting");
                saw_stderr = true;
            }
            TransportEvent::Incoming(IncomingRpc::Notification { method, params }) => {
                assert_eq!(method, "custom/notice");
                assert_eq!(params, json!({"ok": 1}));
                saw_notice = true;
            }
            TransportEvent::Incoming(IncomingRpc::Request { id, method, params }) => {
                assert_eq!(id, json!("srv-1"));
                assert_eq!(method, "custom/ask");
                assert_eq!(params, json!({"q": "hi"}));
                assert_eq!(transport.active_incoming_len(), 1);
                assert!(transport.send_result(id.clone(), json!({"ans": "yes"})));
                assert!(!transport.send_result(id, json!({"ans": "dup"})));
                assert_eq!(transport.active_incoming_len(), 0);
                break;
            }
            other => panic!("unexpected event before first request: {other:?}"),
        }
    }
    assert!(saw_stderr);
    assert!(saw_notice);

    match rx.recv().await.unwrap() {
        TransportEvent::Incoming(IncomingRpc::Request { id, method, .. }) => {
            assert_eq!(id, json!(42));
            assert_eq!(method, "custom/fail");
            assert_eq!(transport.active_incoming_len(), 1);
            assert!(transport.send_error(id.clone(), -32601, "unsupported".to_string()));
            assert!(!transport.send_error(id, -32601, "dup".to_string()));
            assert_eq!(transport.active_incoming_len(), 0);
        }
        other => panic!("expected second incoming request, got {other:?}"),
    }

    transport
        .notify("custom/done", json!({"bye": true}))
        .unwrap();

    // Give the shell loop a brief moment to append `notif1` before shutting down.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(&log)
            && content.lines().count() >= 4
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    transport.shutdown().await;

    let lines: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["method"], "ping");
    assert_eq!(lines[1]["id"], "srv-1");
    assert_eq!(lines[1]["result"], json!({"ans": "yes"}));
    assert_eq!(lines[2]["id"], 42);
    assert_eq!(lines[2]["error"]["code"], -32601);
    assert_eq!(lines[3]["method"], "custom/done");
    assert!(lines[3].get("id").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_parses_jsonrpc_error_with_and_without_data() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = mock_spec(
        tmp.path(),
        "rpc-errors.sh",
        concat!(
            "IFS= read -r _r1\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"Denied\",\"data\":{\"hint\":\"login\"}}}'\n",
            "IFS= read -r _r2\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32601,\"message\":\"Missing\",\"data\":null}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    );
    let (transport, _rx) = JsonRpcTransport::spawn_spec(&spec).unwrap();

    let err1 = transport
        .request::<_, Value>("op1", json!({}))
        .await
        .unwrap_err();
    let rpc1 = err1
        .chain()
        .find_map(|c| c.downcast_ref::<JsonRpcError>())
        .unwrap();
    assert_eq!(rpc1.code, -32000);
    assert_eq!(rpc1.message, "Denied");
    assert_eq!(rpc1.data, Some(json!({"hint": "login"})));

    let err2 = transport
        .request::<_, Value>("op2", json!({}))
        .await
        .unwrap_err();
    let rpc2 = err2
        .chain()
        .find_map(|c| c.downcast_ref::<JsonRpcError>())
        .unwrap();
    assert_eq!(rpc2.code, -32601);
    assert_eq!(rpc2.message, "Missing");
    assert_eq!(rpc2.data, None);

    transport.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_fails_pending_requests_on_eof_and_emits_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = mock_spec(
        tmp.path(),
        "rpc-eof.sh",
        concat!(
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"pending/op\",\"params\":{}}'\n",
            "IFS= read -r _req\n",
            "exit 0\n",
        ),
    );
    let (transport, mut rx) = JsonRpcTransport::spawn_spec(&spec).unwrap();

    match rx.recv().await.unwrap() {
        TransportEvent::Incoming(IncomingRpc::Request { id, .. }) => {
            assert_eq!(id, json!(9));
            assert_eq!(transport.active_incoming_len(), 1);
        }
        other => panic!("expected incoming request 9, got {other:?}"),
    }

    let err = transport
        .request::<_, Value>("will_eof", json!({}))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("ACP agent closed connection"),
        "got: {err:#}"
    );

    assert!(matches!(rx.recv().await, Some(TransportEvent::Closed)));
    assert_eq!(transport.active_incoming_len(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_drops_oversized_stdout_and_stderr_lines_without_derailing_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let big_str = "x".repeat(320);
    let big_err = "e".repeat(120);
    let script = format!(
        concat!(
            "printf '%s\\n' '{}' >&2\n",
            "printf '%s\\n' 'err ok' >&2\n",
            "IFS= read -r _req\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":\"{}\"}}'\n",
            "printf '%s\\n' 'not valid json'\n",
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"ok\":true}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
        big_err, big_str
    );
    let spec = mock_spec(tmp.path(), "rpc-bounded.sh", &script);
    let (transport, mut rx) = JsonRpcTransport::spawn_spec_with_limits(&spec, 256, 64).unwrap();

    let res: Value = transport.request("check", json!({})).await.unwrap();
    assert_eq!(res, json!({"ok": true}));

    let mut stderr_lines = Vec::new();
    while let Ok(ev) = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
    {
        match ev {
            Some(TransportEvent::StderrLine(line)) => {
                stderr_lines.push(line);
                if stderr_lines.iter().any(|l| l == "err ok") {
                    break;
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    assert_eq!(stderr_lines, vec!["err ok".to_string()]);

    transport.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_ignores_null_id_and_batch_arrays_safely() {
    let tmp = tempfile::tempdir().unwrap();
    let script = concat!(
        "IFS= read -r _req\n",
        "printf '%s\\n' '[{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"bad\":true}}]'\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":null,\"result\":{\"bad\":true}}'\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ignored/req\",\"params\":{}}'\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}'\n",
        "IFS= read -r _hold || true\n",
    );
    let spec = mock_spec(tmp.path(), "rpc-strict.sh", script);
    let (transport, mut rx) = JsonRpcTransport::spawn_spec(&spec).unwrap();

    let res: Value = transport.request("ping", json!({})).await.unwrap();
    assert_eq!(res, json!({"ok": true}));

    // The null-id method arrived as a notification, never as an incoming request with null id.
    let ev = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        TransportEvent::Incoming(IncomingRpc::Notification { method, .. }) if method == "ignored/req"
    ));

    transport.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_event_request_preserves_stdout_order_and_fails_before_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let script = concat!(
        "IFS= read -r _r1\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"ev/before\",\"params\":{}}'\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}'\n",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"ev/after\",\"params\":{}}'\n",
        "IFS= read -r _r2\n",
        "exit 0\n",
    );
    let spec = mock_spec(tmp.path(), "rpc-event-order.sh", script);
    let (transport, mut rx) = JsonRpcTransport::spawn_spec(&spec).unwrap();

    let id1 = transport.next_request_id();
    assert_eq!(id1, 1);
    transport
        .send_event_request(id1, "op1", json!({}))
        .unwrap();

    let ev1 = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev1,
        TransportEvent::Incoming(IncomingRpc::Notification { method, .. }) if method == "ev/before"
    ));

    let ev2 = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev2,
        TransportEvent::Response { id: 1, result: Ok(val) } if val == json!({"ok": true})
    ));

    let ev3 = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev3,
        TransportEvent::Incoming(IncomingRpc::Notification { method, .. }) if method == "ev/after"
    ));

    let id2 = transport.next_request_id();
    assert_eq!(id2, 2);
    transport
        .send_event_request(id2, "op2", json!({}))
        .unwrap();

    let ev4 = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match ev4 {
        TransportEvent::Response {
            id: 2,
            result: Err(err),
        } => {
            assert!(
                err.message.contains("ACP agent closed connection"),
                "got: {}",
                err.message
            );
        }
        other => panic!("expected EOF Response Err for id 2, got {other:?}"),
    }

    let ev5 = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev5, TransportEvent::Closed));
}
