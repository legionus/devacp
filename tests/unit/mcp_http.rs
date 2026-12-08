// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status_line = head.lines().next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap();
    (status, resp_body.to_string())
}

#[tokio::test]
async fn http_mcp_enforces_security_and_serves_tools() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("demo.rs"), "pub fn alpha() {}\n").unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let srv = EmbeddedHttpMcp::start(repo, "127.0.0.1:0", None)
        .await
        .unwrap();
    let host = format!("127.0.0.1:{}", srv.bind_addr.port());
    let auth = format!("Bearer {}", srv.bearer_token());
    let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

    // 1. Missing Authorization -> 401
    let (status, _) = send_http(srv.bind_addr, "POST", "/mcp", &[("Host", &host)], init_body).await;
    assert_eq!(status, 401);

    // 2. Wrong Bearer token -> 401
    let (status, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", "Bearer wrong-token")],
        init_body,
    )
    .await;
    assert_eq!(status, 401);

    // 3. Origin header present -> 403 (DNS rebinding protection)
    let (status, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Origin", "https://evil.example"),
            ("Authorization", &auth),
        ],
        init_body,
    )
    .await;
    assert_eq!(status, 403);

    // 4. Disallowed Host header -> 403
    let (status, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", "evil.example:9999"), ("Authorization", &auth)],
        init_body,
    )
    .await;
    assert_eq!(status, 403);

    // 5. Valid initialize -> 200 OK
    let (status, resp_body) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        init_body,
    )
    .await;
    assert_eq!(status, 200);
    let init_json: serde_json::Value = serde_json::from_str(&resp_body).unwrap();
    assert_eq!(init_json["result"]["serverInfo"]["name"], "devacp-repo");
    assert_eq!(init_json["result"]["protocolVersion"], "2025-11-25");

    // 6. Notification -> 202 Accepted
    let (status, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert_eq!(status, 202);

    // 7. tools/list -> 200 OK with 10 tools
    let (status, resp_body) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    )
    .await;
    assert_eq!(status, 200);
    let list_json: serde_json::Value = serde_json::from_str(&resp_body).unwrap();
    assert_eq!(list_json["result"]["tools"].as_array().unwrap().len(), 10);
    assert_eq!(srv.call_count(), 0);

    // 8. tools/call -> 200 OK
    let (status, resp_body) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"repo_overview","arguments":{}}}"#,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(srv.call_count(), 1);
    let call_json: serde_json::Value = serde_json::from_str(&resp_body).unwrap();
    assert_eq!(call_json["result"]["isError"], false);
    assert!(
        call_json["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Indexed files: 1")
    );

    // 9. GET /mcp -> 405 Method Not Allowed, DELETE /mcp -> 200 OK
    let (status, _) = send_http(
        srv.bind_addr,
        "GET",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        "",
    )
    .await;
    assert_eq!(status, 405);

    let (status, _) = send_http(
        srv.bind_addr,
        "DELETE",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        "",
    )
    .await;
    assert_eq!(status, 200);

    srv.shutdown().await;
}

#[tokio::test]
async fn http_mcp_substitutes_port_in_advertise_url_and_allows_its_host() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let srv = EmbeddedHttpMcp::start(
        repo,
        "127.0.0.1:0",
        Some("http://host.containers.internal:{port}/mcp"),
    )
    .await
    .unwrap();
    let port = srv.bind_addr.port();
    assert_eq!(srv.url, format!("http://host.containers.internal:{port}/mcp"));

    let adv_host = format!("host.containers.internal:{port}");
    let auth = format!("Bearer {}", srv.bearer_token());
    let (status, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &adv_host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status, 200);

    srv.shutdown().await;
}

#[ignore = "requires opencode binary and network access"]
#[tokio::test]
async fn http_mcp_e2e_opencode_calls_repo_overview_without_spawning_mcp_serve() {
    use crate::acp::client::{AcpClient, AcpEvent, attach_embedded_mcp};
    use crate::acp::protocol::SessionUpdate;
    use crate::config::{AgentPreset, McpTransportMode};
    use std::collections::HashMap;

    let repo = RepoContext::discover(Some(std::path::Path::new("/srv/ya-agent"))).unwrap();
    let preset = AgentPreset {
        command: "opencode".to_string(),
        args: vec!["acp".to_string()],
        env: HashMap::new(),
        message_format: None,
    };

    let (client, mut rx) = AcpClient::spawn(&preset, &repo.root).unwrap();
    let init = client.initialize().await.unwrap();
    let attached = attach_embedded_mcp(
        &repo,
        &init,
        true,
        McpTransportMode::Auto,
        "127.0.0.1:0",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(attached.label, "http");
    assert!(attached.http_server.is_some());

    let sess = client.session_new(&repo, attached.servers).await.unwrap();
    client.prompt_async(
        sess.session_id,
        "Call the devacp-repo MCP tool repo_overview and reply in one sentence stating the Repository path and whether Cargo.toml is listed in Key files.".to_string(),
    );

    let mut reply = String::new();
    let mut saw_tool = false;
    while let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(45), rx.recv())
        .await
        .expect("timed out waiting for opencode ACP event")
    {
        match ev {
            AcpEvent::SessionUpdate(SessionUpdate::AgentMessageChunk(t)) => reply.push_str(&t),
            AcpEvent::SessionUpdate(SessionUpdate::ToolCall { .. })
            | AcpEvent::SessionUpdate(SessionUpdate::ToolCallUpdate { .. }) => saw_tool = true,
            AcpEvent::PermissionRequest { reply: tx, .. } => {
                let _ = tx.send(crate::acp::protocol::PermissionOutcome::Cancelled);
            }
            AcpEvent::PromptFinished(res) => {
                res.unwrap();
                break;
            }
            _ => {}
        }
    }

    // Verify no `devacp mcp-serve` child process was spawned
    let ps = std::process::Command::new("ps")
        .args(["-eo", "args"])
        .output()
        .unwrap();
    let ps_out = String::from_utf8_lossy(&ps.stdout);
    assert!(
        !ps_out.contains("mcp-serve"),
        "Expected no devacp mcp-serve subprocess, got:\n{ps_out}"
    );

    let calls = attached
        .call_count
        .as_ref()
        .unwrap()
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(calls >= 1, "Expected >= 1 HTTP MCP call, got {calls}");
    assert!(saw_tool, "Expected tool call event");
    assert!(reply.contains("/srv/ya-agent"), "Reply: {reply}");
    assert!(reply.contains("Cargo.toml"), "Reply: {reply}");

    client.shutdown().await;
    if let Some(srv) = attached.http_server {
        srv.shutdown().await;
    }
}
