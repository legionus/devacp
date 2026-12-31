// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn send_http_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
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
    let decoded = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked_body(resp_body)
    } else {
        resp_body.to_string()
    };
    (status, head.to_string(), decoded)
}

fn decode_chunked_body(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some((size_line, after_size)) = rest.split_once("\r\n") {
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(hex, 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let Some((chunk, tail)) = after_size.split_at_checked(size) else {
            out.push_str(after_size);
            break;
        };
        out.push_str(chunk);
        rest = tail.strip_prefix("\r\n").unwrap_or(tail);
    }
    out
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let (status, _, body) = send_http_raw(addr, method, path, headers, body).await;
    (status, body)
}

#[tokio::test]
async fn http_mcp_enforces_security_and_serves_tools() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("demo.rs"), "pub fn alpha() {}\n").unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let srv = EmbeddedHttpMcp::start(repo, "127.0.0.1:0", None)
        .await
        .unwrap();
    assert_eq!(srv.request_count(), 0);
    let host = format!("127.0.0.1:{}", srv.bind_addr.port());
    let auth = format!("Bearer {}", srv.bearer_token());
    let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

    // 1. Missing Authorization -> 401
    let (status, _) = send_http(srv.bind_addr, "POST", "/mcp", &[("Host", &host)], init_body).await;
    assert_eq!(status, 401);
    assert_eq!(srv.request_count(), 1);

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
    assert_eq!(list_json["result"]["tools"].as_array().unwrap().len(), 5);
    assert_eq!(srv.call_count(), 0);

    // 8. tools/call -> 200 OK
    let (status, resp_body) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"repo_inspect","arguments":{"op":"overview"}}}"#,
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
            .contains("files=1")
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
    assert_eq!(srv.request_count(), 10);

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
    assert_eq!(
        srv.url,
        format!("http://host.containers.internal:{port}/mcp")
    );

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
    use crate::acp::boot::{McpAttachOptions, attach_embedded_mcp};
    use crate::acp::client::{AcpClient, AcpEvent};
    use crate::acp::types::SessionUpdate;
    use crate::config::{AgentPreset, McpTransportMode};
    use crate::mcp::tools::McpToolContext;
    use std::sync::Arc;

    let repo =
        Arc::new(RepoContext::discover(Some(std::path::Path::new("/srv/ya-agent"))).unwrap());
    let preset = AgentPreset::podman(
        "ghcr.io/anomalyco/opencode:latest",
        "opencode",
        vec!["acp".to_string()],
    );

    let (client, mut rx) = AcpClient::spawn(&preset, &repo.root).unwrap();
    let init = client.initialize().await.unwrap();
    let attached = attach_embedded_mcp(
        Arc::clone(&repo),
        &init,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Auto,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate_image: None,
            container_build: None,
            tool_ctx: McpToolContext::default(),
            config_path: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(attached.label, "http");
    assert!(attached.server.is_some());

    let sess = client.session_new(&repo, attached.servers).await.unwrap();
    client.prompt_async(
        sess.session_id,
        vec![crate::acp::types::PromptBlock::text(
            "Call the devacp-repo MCP tool repo_overview and reply in one sentence stating the Repository path and whether Cargo.toml is listed in Key files.",
        )],
    );

    let mut reply = String::new();
    let mut saw_tool = false;
    while let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(45), rx.recv())
        .await
        .expect("timed out waiting for opencode ACP event")
    {
        match ev {
            AcpEvent::SessionUpdate {
                update: SessionUpdate::AgentMessageChunk(t),
                ..
            } => reply.push_str(&t),
            AcpEvent::SessionUpdate {
                update: SessionUpdate::ToolCall { .. } | SessionUpdate::ToolCallUpdate { .. },
                ..
            } => saw_tool = true,
            AcpEvent::PermissionRequest { reply: tx, .. } => {
                let _ = tx.send(crate::acp::types::PermissionOutcome::Cancelled);
            }
            AcpEvent::TurnFinished { result: res, .. } => {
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
    if let Some(srv) = attached.server {
        srv.shutdown().await;
    }
}

#[tokio::test]
async fn http_workflow_reads_primary_and_ref_edits_runs_sandbox_exec_and_rolls_back_checkpoint() {
    use crate::checkpoint::{CheckpointManager, RollbackError};
    use crate::config::McpAccessMode;
    use crate::mcp::gate::{ChannelPermissionGate, McpApprovalDecision, McpApprovalEnvelope};
    use crate::refs::RefRepoConfig;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, SandboxDriverKind, new_shared_sandbox};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use tokio::sync::{Mutex, mpsc};

    let tmp = tempfile::tempdir().unwrap();
    let init_repo = |name: &str, rel_file: &str, body: &str| {
        let root = tmp.path().join(name);
        crate::test_support::populate_git_repo(&root, &[(rel_file, body)], "init");
        root
    };

    let primary_dir = init_repo("primary", "src/lib.rs", "pub fn val() -> i32 { 1 }\n");
    let ref_dir = init_repo("linux-ref", "include/uapi.h", "#define MAGIC_VAL 42\n");

    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "TOP_SECRET_CRED\n").unwrap();
    std::os::unix::fs::symlink(&outside, ref_dir.join("escape_link")).unwrap();

    let primary = Arc::new(RepoContext::discover(Some(&primary_dir)).unwrap());
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "linux".to_string(),
        RefRepoConfig {
            path: ref_dir,
            description: Some("Linux reference".into()),
            mount_in_sandbox: false,
        },
    );
    let refs = Arc::new(crate::refs::RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());
    let checkpoints = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&primary))));
    let sandbox_cfg = Arc::new(SandboxConfig {
        driver: SandboxDriverKind::Podman,
        image: Some("alpine:latest".into()),
        ..Default::default()
    });
    let shared_sandbox = new_shared_sandbox(Some(ActiveSandbox::new_test_local(
        "local-test".into(),
        sandbox_cfg,
        Arc::clone(&primary),
        Arc::clone(&refs),
        None,
    )));

    let (approval_tx, mut approval_rx) = mpsc::channel::<McpApprovalEnvelope>(64);
    let recorded_approvals: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let approvals_clone = Arc::clone(&recorded_approvals);
    let gate_task = tokio::spawn(async move {
        while let Some((req, reply)) = approval_rx.recv().await {
            approvals_clone
                .lock()
                .unwrap()
                .push(format!("{}:{}", req.tool_name, req.title));
            let _ = reply.send(McpApprovalDecision::Approved);
        }
    });

    let srv = EmbeddedHttpMcp::start_with_context(
        Arc::clone(&primary),
        "127.0.0.1:0",
        None,
        McpToolContext {
            refs: Arc::clone(&refs),
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ChannelPermissionGate::new(approval_tx)),
            checkpoints: Some(Arc::clone(&checkpoints)),
            sandbox: Arc::clone(&shared_sandbox),
            worker: Some(crate::mcp::worker::McpRepoWorker::spawn_in_memory(
                Arc::clone(&primary),
                Arc::clone(&refs),
            )),
            edit_worker: Some(crate::mcp::worker::McpEditWorker::spawn_in_memory(
                Arc::clone(&primary),
            )),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let host = format!("127.0.0.1:{}", srv.bind_addr.port());
    let auth = format!("Bearer {}", srv.bearer_token());

    async fn call_http_rpc(
        addr: SocketAddr,
        host: &str,
        auth: &str,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .unwrap();
        let (status, resp_body) = send_http(
            addr,
            "POST",
            "/mcp",
            &[
                ("Host", host),
                ("Authorization", auth),
                ("Content-Type", "application/json"),
            ],
            &body,
        )
        .await;
        assert_eq!(status, 200, "RPC id={id} HTTP status {status}: {resp_body}");
        serde_json::from_str(&resp_body).unwrap()
    }

    let r1 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        1,
        "initialize",
        json!({"protocolVersion": "2025-03-26"}),
    )
    .await;
    assert_eq!(r1["result"]["serverInfo"]["name"], "devacp-repo");

    let r2 = call_http_rpc(srv.bind_addr, &host, &auth, 2, "tools/list", json!({})).await;
    let tool_names: Vec<&str> = r2["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "repo_inspect",
        "repo_read",
        "repo_edit",
        "git_commit",
        "sandbox_exec",
        "sandbox_job",
    ] {
        assert!(tool_names.contains(&expected), "missing {expected}");
    }

    let r3 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        3,
        "tools/call",
        json!({"name": "repo_inspect", "arguments": {"op": "overview"}}),
    )
    .await;
    assert_eq!(r3["result"]["isError"], false);
    assert!(
        r3["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("linux")
    );

    // Read from primary and reference repos
    let r4 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        4,
        "tools/call",
        json!({
            "name": "repo_read",
            "arguments": {"items": [{"repo": "linux", "path": "include/uapi.h", "start_line": 1, "end_line": 5}]}
        }),
    )
    .await;
    assert_eq!(r4["result"]["isError"], false);
    assert!(
        r4["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("MAGIC_VAL")
    );

    // Security: block .git/config and symlink escape on ref repo, and .git/config edits on primary
    let r5 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        5,
        "tools/call",
        json!({
            "name": "repo_read",
            "arguments": {"items": [{"repo": "linux", "path": ".git/config"}]}
        }),
    )
    .await;
    assert_eq!(r5["result"]["isError"], true);

    let r6 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        6,
        "tools/call",
        json!({
            "name": "repo_read",
            "arguments": {"items": [{"repo": "linux", "path": "escape_link/secret.txt"}]}
        }),
    )
    .await;
    assert_eq!(r6["result"]["isError"], true);
    assert!(
        !r6["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("TOP_SECRET_CRED")
    );

    let r7 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        7,
        "tools/call",
        json!({
            "name": "repo_edit",
            "arguments": {"path": ".git/config", "old_text": "x", "new_text": "y"}
        }),
    )
    .await;
    assert_eq!(r7["result"]["isError"], true);

    // Approved repo_edit creates checkpoint and mutates primary file
    let r8 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        8,
        "tools/call",
        json!({
            "name": "repo_edit",
            "arguments": {
                "path": "src/lib.rs",
                "old_text": "pub fn val() -> i32 { 1 }",
                "new_text": "pub fn val() -> i32 { 42 }"
            }
        }),
    )
    .await;
    assert_eq!(r8["result"]["isError"], false);
    assert_eq!(checkpoints.lock().await.list().len(), 1);
    assert!(
        std::fs::read_to_string(primary.root.join("src/lib.rs"))
            .unwrap()
            .contains("42")
    );

    // Approved sandbox_exec starts a background job; polling sandbox_job_status shows
    // the edited working tree observed inside SandboxSession.
    let r9 = call_http_rpc(
        srv.bind_addr,
        &host,
        &auth,
        9,
        "tools/call",
        json!({
            "name": "sandbox_exec",
            "arguments": {"run_as": "user", "argv": ["cat", "src/lib.rs"], "timeout_sec": 5, "wait_sec": 0}
        }),
    )
    .await;
    assert_eq!(r9["result"]["isError"], false);
    let r9_text = r9["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r9_text.contains("status=running"), "got: {r9_text}");
    let job_id = r9_text
        .lines()
        .next()
        .unwrap()
        .split("job=")
        .nth(1)
        .unwrap()
        .split(" |")
        .next()
        .unwrap()
        .to_string();

    let mut r9_status = String::new();
    for _ in 0..200 {
        let resp = call_http_rpc(
            srv.bind_addr,
            &host,
            &auth,
            10,
            "tools/call",
            json!({
                "name": "sandbox_job",
                "arguments": {"op": "status", "id": job_id}
            }),
        )
        .await;
        assert_eq!(resp["result"]["isError"], false);
        r9_status = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        if r9_status.contains("status=finished") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(r9_status.contains("exit=0"), "got: {r9_status}");
    assert!(r9_status.contains("pub fn val() -> i32 { 42 }"));

    {
        let approvals = recorded_approvals.lock().unwrap();
        assert_eq!(approvals.len(), 2);
        assert!(approvals[0].starts_with("repo_edit:"));
        assert!(approvals[1].starts_with("sandbox_exec:"));
    }

    // Seal turn, simulate external edit, verify conflict rejection then forced rollback
    checkpoints.lock().await.finish_turn();
    std::fs::write(primary.root.join("src/lib.rs"), "// user edited in vim\n").unwrap();
    assert!(matches!(
        checkpoints.lock().await.rollback_latest(false),
        Err(RollbackError::ExternalEditsDetected(_))
    ));
    let report = checkpoints.lock().await.rollback_latest(true).unwrap();
    assert!(report.restored_files.contains(&"src/lib.rs".to_string()));
    assert_eq!(
        std::fs::read_to_string(primary.root.join("src/lib.rs")).unwrap(),
        "pub fn val() -> i32 { 1 }\n"
    );

    if let Some(active) = shared_sandbox.write().await.take() {
        active.shutdown().await;
    }
    srv.shutdown().await;
    gate_task.abort();
}

#[tokio::test]
async fn http_mcp_emits_sse_progress_while_waiting_for_approval_and_cancels_on_drop() {
    use crate::config::McpAccessMode;
    use crate::mcp::gate::{ChannelPermissionGate, McpApprovalDecision, McpApprovalEnvelope};
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::sync::mpsc;

    let (tmp, repo) = crate::test_support::init_git_repo_arc(&[("README.md", "init\n")]);
    let (approval_tx, mut approval_rx) = mpsc::channel::<McpApprovalEnvelope>(64);
    let srv = EmbeddedHttpMcp::start_with_context_and_sse_interval(
        Arc::clone(&repo),
        "127.0.0.1:0",
        None,
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ChannelPermissionGate::new(approval_tx)),
            worker: Some(crate::mcp::worker::McpRepoWorker::spawn_in_memory(
                Arc::clone(&repo),
                Arc::new(crate::refs::RefRepoRegistry::default()),
            )),
            edit_worker: Some(crate::mcp::worker::McpEditWorker::spawn_in_memory(
                Arc::clone(&repo),
            )),
            ..Default::default()
        },
        Duration::from_millis(200),
    )
    .await
    .unwrap();
    let host = format!("127.0.0.1:{}", srv.bind_addr.port());
    let auth = format!("Bearer {}", srv.bearer_token());

    // 1. Fast read-only call with progressToken stays plain application/json.
    let fast_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "repo_inspect",
            "arguments": {"op": "overview"},
            "_meta": { "progressToken": "fast-1" }
        }
    }))
    .unwrap();
    let (status, head, body) = send_http_raw(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &auth),
            ("Accept", "application/json, text/event-stream"),
        ],
        &fast_body,
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: application/json"),
        "{head}"
    );
    let fast_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(fast_json["id"], 1);

    // 2. Slow approval on repo_write_file upgrades to text/event-stream and emits progress events.
    let slow_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "repo_edit",
            "arguments": { "op": "write", "path": "notes.txt", "content": "hello sse\n" },
            "_meta": { "progressToken": "tok-1" }
        }
    }))
    .unwrap();

    let approver = tokio::spawn(async move {
        let (_req, reply) = approval_rx.recv().await.unwrap();
        // Wait long enough for upgrade + at least 2 progress notifications.
        tokio::time::sleep(Duration::from_millis(480)).await;
        reply.send(McpApprovalDecision::Approved).unwrap();
        approval_rx
    });

    let (status, head, sse_body) = send_http_raw(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &auth),
            ("Accept", "application/json, text/event-stream"),
        ],
        &slow_body,
    )
    .await;
    let mut approval_rx = approver.await.unwrap();
    assert_eq!(status, 200);
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/event-stream"),
        "expected SSE response headers, got:\n{head}"
    );

    let events: Vec<Value> = sse_body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect();
    assert!(
        events.len() >= 3,
        "expected >=2 progress events + result, got: {events:?}"
    );
    let progress_nums: Vec<u64> = events[..events.len() - 1]
        .iter()
        .map(|ev| {
            assert_eq!(ev["method"], "notifications/progress");
            assert_eq!(ev["params"]["progressToken"], "tok-1");
            ev["params"]["progress"].as_u64().unwrap()
        })
        .collect();
    assert!(
        progress_nums.windows(2).all(|w| w[0] < w[1]),
        "non-monotonic progress: {progress_nums:?}"
    );
    let final_resp = events.last().unwrap();
    assert_eq!(final_resp["id"], 2);
    assert_eq!(final_resp["result"]["isError"], false);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("notes.txt")).unwrap(),
        "hello sse\n"
    );

    // 3. Dropping TCP connection mid-SSE cancels the pending approval channel.
    let drop_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "repo_edit",
            "arguments": { "op": "write", "path": "dropped.txt", "content": "never\n" },
            "_meta": { "progressToken": "tok-drop" }
        }
    }))
    .unwrap();
    let mut stream = TcpStream::connect(srv.bind_addr).await.unwrap();
    let raw_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: {auth}\r\nAccept: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{drop_body}",
        drop_body.len()
    );
    stream.write_all(raw_req.as_bytes()).await.unwrap();

    let (_req2, mut reply2) = approval_rx.recv().await.unwrap();
    assert!(!reply2.is_closed());
    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0);
    drop(stream);

    tokio::time::timeout(Duration::from_secs(2), reply2.closed())
        .await
        .expect("SSE disconnect must drop rpc_fut and close approval channel");
    assert!(!tmp.path().join("dropped.txt").exists());

    srv.shutdown().await;
}

#[tokio::test]
async fn http_mcp_enforces_concurrency_limit_body_timeout_and_sse_shutdown() {
    use crate::config::McpAccessMode;
    use crate::mcp::gate::{ChannelPermissionGate, McpApprovalDecision, McpApprovalEnvelope};
    use serde_json::json;
    use tokio::sync::mpsc;

    let (_tmp, repo) = crate::test_support::init_git_repo_arc(&[("README.md", "init\n")]);
    let (approval_tx, mut approval_rx) = mpsc::channel::<McpApprovalEnvelope>(64);
    let srv = EmbeddedHttpMcp::start_inner(
        Arc::clone(&repo),
        "127.0.0.1:0",
        None,
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ChannelPermissionGate::new(approval_tx)),
            edit_worker: Some(crate::mcp::worker::McpEditWorker::spawn_in_memory(
                Arc::clone(&repo),
            )),
            ..Default::default()
        },
        HttpMcpOptions {
            sse_progress_interval: Duration::from_millis(100),
            max_concurrent_requests: 1,
            body_read_timeout: Duration::from_millis(150),
        },
    )
    .await
    .unwrap();
    let host = format!("127.0.0.1:{}", srv.bind_addr.port());
    let auth = format!("Bearer {}", srv.bearer_token());

    // 1. Concurrency limit = 1: a second request while the first waits for approval gets 429.
    let edit_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "repo_edit",
            "arguments": { "op": "write", "path": "a.txt", "content": "ok\n" }
        }
    }))
    .unwrap();
    let addr = srv.bind_addr;
    let host_c = host.clone();
    let auth_c = auth.clone();
    let first = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/mcp",
            &[("Host", &host_c), ("Authorization", &auth_c)],
            &edit_body,
        )
        .await
    });
    let (_req1, reply1) = approval_rx.recv().await.unwrap();

    let (status_429, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status_429, 429);

    let _ = reply1.send(McpApprovalDecision::Denied("done".into()));
    let (status_first, _) = first.await.unwrap();
    assert_eq!(status_first, 200);

    let (status_ok, _) = send_http(
        srv.bind_addr,
        "POST",
        "/mcp",
        &[("Host", &host), ("Authorization", &auth)],
        r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status_ok, 200);

    // 2. Stalled request body triggers 408 Request Timeout.
    let mut stalled = TcpStream::connect(srv.bind_addr).await.unwrap();
    let partial = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: {auth}\r\nContent-Length: 100\r\nConnection: close\r\n\r\nhello"
    );
    stalled.write_all(partial.as_bytes()).await.unwrap();
    let mut resp_buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stalled.read_to_end(&mut resp_buf))
        .await
        .unwrap()
        .unwrap();
    let resp_text = String::from_utf8_lossy(&resp_buf);
    assert!(
        resp_text.starts_with("HTTP/1.1 408 "),
        "expected 408 timeout, got: {resp_text}"
    );

    // 3. Active SSE stream exits promptly on shutdown().
    let sse_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "repo_edit",
            "arguments": { "op": "write", "path": "sse_stop.txt", "content": "x\n" },
            "_meta": { "progressToken": "tok-stop" }
        }
    }))
    .unwrap();
    let mut sse_stream = TcpStream::connect(srv.bind_addr).await.unwrap();
    let sse_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: {auth}\r\nAccept: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
        sse_body.len()
    );
    sse_stream.write_all(sse_req.as_bytes()).await.unwrap();
    let (_req_sse, mut reply_sse) = approval_rx.recv().await.unwrap();
    let mut head_buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(2), sse_stream.read(&mut head_buf))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0);
    let head_str = String::from_utf8_lossy(&head_buf[..n]);
    assert!(
        head_str.to_ascii_lowercase().contains("text/event-stream"),
        "expected SSE response, got: {head_str}"
    );

    tokio::time::timeout(Duration::from_secs(1), srv.shutdown())
        .await
        .expect("shutdown must terminate active SSE streams promptly");
    tokio::time::timeout(Duration::from_secs(1), reply_sse.closed())
        .await
        .expect("shutdown must cancel pending approval");
}
