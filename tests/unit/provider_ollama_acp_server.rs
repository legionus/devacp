// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use axum::Router;
use axum::http::header;
use axum::routing::{get, post};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn spawn_mock_ollama_server() -> String {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "models": [{
                            "name": "qwen4:35b-a3b",
                            "details": { "parameter_size": "56.4B" },
                            "capabilities": ["completion", "tools", "thinking"]
                        }, {
                            "name": "plain:7b",
                            "capabilities": ["completion"]
                        }]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/show",
            post(|body: String| async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let model = req.get("model").and_then(Value::as_str).unwrap_or("");
                if model == "plain:7b" {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "capabilities": ["completion"],
                            "serving_context_length": 8192,
                            "model_info": { "llama.context_length": 32768 }
                        })
                        .to_string(),
                    )
                } else {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "capabilities": ["completion", "tools", "thinking"],
                            "thinking": { "values": [false, "off", "low", "high"], "default": "high" },
                            "serving_context_length": 65536,
                            "model_info": { "qwen.context_length": 131072 }
                        })
                        .to_string(),
                    )
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn send_line(writer: &mut (impl AsyncWriteExt + Unpin), val: Value) {
    let s = serde_json::to_string(&val).unwrap();
    writer.write_all(s.as_bytes()).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    writer.flush().await.unwrap();
}

async fn recv_json(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    serde_json::from_str(line.trim()).unwrap()
}

#[tokio::test]
async fn acp_server_handles_init_session_new_model_and_config_updates() {
    let base = spawn_mock_ollama_server().await;
    let ollama = Arc::new(OllamaClient::new(base, None).unwrap());

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let srv_task = tokio::spawn(run_io_server(
        BufReader::new(server_in),
        server_out,
        ollama,
        ProviderDefaults::default(),
    ));

    let mut w = client_in;
    let mut r = BufReader::new(client_out);

    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1 } }),
    )
    .await;
    let init = recv_json(&mut r).await;
    assert_eq!(init["result"]["protocolVersion"], 1);
    assert_eq!(
        init["result"]["agentCapabilities"]["mcpCapabilities"]["http"],
        true
    );
    assert_eq!(
        init["result"]["agentCapabilities"]["promptCapabilities"]["embeddedContext"],
        true
    );

    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": { "cwd": "/tmp", "mcpServers": [] } }),
    )
    .await;
    let created = recv_json(&mut r).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(
        created["result"]["models"]["currentModelId"],
        "qwen4:35b-a3b"
    );
    let cfg_opts = created["result"]["configOptions"].as_array().unwrap();
    assert!(cfg_opts.iter().any(|o| o["id"] == "thinking"));
    assert!(
        cfg_opts
            .iter()
            .any(|o| o["id"] == "num_ctx" && o["currentValue"] == "65536")
    );

    // Set thinking level.
    send_line(
        &mut w,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": sid, "configId": "thinking", "value": "low" }
        }),
    )
    .await;
    let think_resp = recv_json(&mut r).await;
    let think_cur = think_resp["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "thinking")
        .unwrap()["currentValue"]
        .as_str()
        .unwrap();
    assert_eq!(think_cur, "low");

    // Switch to model without thinking -> emits config_option_update dropping thinking.
    send_line(
        &mut w,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/set_model",
            "params": { "sessionId": sid, "modelId": "plain:7b" }
        }),
    )
    .await;
    let upd = recv_json(&mut r).await;
    assert_eq!(upd["method"], "session/update");
    assert_eq!(
        upd["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    assert!(
        !upd["params"]["update"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "thinking")
    );
    let set_model_resp = recv_json(&mut r).await;
    assert_eq!(set_model_resp["id"], 4);

    drop(w);
    srv_task.await.unwrap().unwrap();
}

async fn spawn_full_mock_ollama_and_mcp() -> (String, String) {
    use axum::body::Body;
    use axum::response::Response;

    let ollama_app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "models": [{
                            "name": "qwen4:35b-a3b",
                            "details": { "parameter_size": "56.4B", "quantization_level": "Q4_K_M" },
                            "capabilities": ["completion", "tools", "thinking"]
                        }, {
                            "name": "plain:7b",
                            "capabilities": ["completion"]
                        }]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/show",
            post(|body: String| async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let model = req.get("model").and_then(Value::as_str).unwrap_or("");
                if model == "missing" {
                    return Response::builder()
                        .status(404)
                        .body(Body::from("not found"))
                        .unwrap();
                }
                let payload = if model == "plain:7b" {
                    json!({
                        "capabilities": ["completion"],
                        "serving_context_length": 8192,
                        "model_info": { "llama.context_length": 16384 }
                    })
                } else {
                    json!({
                        "capabilities": ["completion", "tools", "thinking"],
                        "thinking": { "values": [false, "off", "low", "high"], "default": "high" },
                        "serving_context_length": 65536,
                        "model_info": { "qwen.context_length": 131072 }
                    })
                };
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap()
            }),
        )
        .route(
            "/api/chat",
            post(|body: String| async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let last = req["messages"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("");
                if last.contains("slow") {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                let ndjson = concat!(
                    "{\"message\":{\"role\":\"assistant\",\"content\":\"hello from ollama\"},\"done\":false}\n",
                    "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":5}\n"
                );
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(Body::from(ndjson))
                    .unwrap()
            }),
        );

    let mcp_app =
        Router::new().route(
            "/mcp",
            post(|body: String| async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let id = req.get("id").cloned();
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                match method {
                "initialize" => (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "protocolVersion": "2025-03-26", "instructions": "Be terse." }
                    })
                    .to_string(),
                ),
                "tools/list" => (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "repo_overview",
                                "description": "Overview",
                                "inputSchema": { "type": "object", "properties": {} }
                            }]
                        }
                    })
                    .to_string(),
                ),
                _ => ([(header::CONTENT_TYPE, "application/json")], "{}".to_string()),
            }
            }),
        );

    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a1 = l1.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l1, ollama_app).await;
    });
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a2 = l2.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l2, mcp_app).await;
    });
    (format!("http://{a1}"), format!("http://{a2}/mcp"))
}

#[tokio::test]
async fn acp_server_handles_errors_mcp_prompt_cancel_and_close() {
    let (ollama_url, mcp_url) = spawn_full_mock_ollama_and_mcp().await;
    let ollama = Arc::new(OllamaClient::new(ollama_url, None).unwrap());
    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let srv_task = tokio::spawn(run_io_server(
        BufReader::new(server_in),
        server_out,
        ollama,
        ProviderDefaults {
            model: Some("custom:unlisted".to_string()),
            max_steps: 0,
            ..Default::default()
        },
    ));

    let mut w = client_in;
    let mut r = BufReader::new(client_out);

    // Blank line and malformed JSON parse error.
    w.write_all(b"\n{not-json\n").await.unwrap();
    w.flush().await.unwrap();
    let parse_err = recv_json(&mut r).await;
    assert_eq!(parse_err["error"]["code"], -32700);

    // Unknown method.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 10, "method": "nope/method", "params": {} }),
    )
    .await;
    assert_eq!(
        recv_json(&mut r).await["error"]["code"],
        ERR_METHOD_NOT_FOUND
    );

    // Missing params errors.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 11, "method": "session/set_model", "params": {} }),
    )
    .await;
    assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_INVALID_PARAMS);
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 12, "method": "session/set_config_option", "params": {} }),
    )
    .await;
    assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_INVALID_PARAMS);

    // Unknown session errors.
    for (id, method, params) in [
        (
            13,
            "session/set_model",
            json!({ "sessionId": "nope", "modelId": "plain:7b" }),
        ),
        (
            14,
            "session/set_config_option",
            json!({ "sessionId": "nope", "configId": "num_ctx", "value": "32768" }),
        ),
        (
            15,
            "session/prompt",
            json!({ "sessionId": "nope", "prompt": [] }),
        ),
    ] {
        send_line(
            &mut w,
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        )
        .await;
        assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_NOT_FOUND);
    }

    // Create session with non-http server skipped and valid http MCP server attached.
    send_line(
        &mut w,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "session/new",
            "params": {
                "cwd": "/repo",
                "mcpServers": [
                    { "type": "stdio", "url": "http://ignored" },
                    { "type": "http", "name": "devacp-repo", "url": mcp_url, "headers": [{ "name": "X-Test", "value": "1" }] }
                ]
            }
        }),
    )
    .await;
    let created = recv_json(&mut r).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(
        created["result"]["models"]["currentModelId"],
        "custom:unlisted"
    );

    // Config option validation branches: bool, number, unsupported value, unknown id, invalid num_ctx.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 21, "method": "session/set_config_option", "params": { "sessionId": sid, "configId": "thinking", "value": false } }),
    )
    .await;
    assert!(recv_json(&mut r).await["result"]["configOptions"].is_array());
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 22, "method": "session/set_config_option", "params": { "sessionId": sid, "configId": "num_ctx", "value": 40000 } }),
    )
    .await;
    assert!(recv_json(&mut r).await["result"]["configOptions"].is_array());
    for (id, cid, val) in [
        (23, "num_ctx", json!([])),
        (24, "num_ctx", json!("abc")),
        (25, "num_ctx", json!(0)),
        (26, "num_ctx", json!(999999)),
        (27, "thinking", json!("unsupported")),
        (28, "unknown_opt", json!("x")),
    ] {
        send_line(
            &mut w,
            json!({ "jsonrpc": "2.0", "id": id, "method": "session/set_config_option", "params": { "sessionId": sid, "configId": cid, "value": val } }),
        )
        .await;
        assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_INTERNAL);
    }

    // Switching model via config option and verifying thinking error on plain:7b + missing model error.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 29, "method": "session/set_config_option", "params": { "sessionId": sid, "configId": "model", "value": "plain:7b" } }),
    )
    .await;
    let _upd = recv_json(&mut r).await;
    assert!(recv_json(&mut r).await["result"]["configOptions"].is_array());
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 30, "method": "session/set_config_option", "params": { "sessionId": sid, "configId": "thinking", "value": "low" } }),
    )
    .await;
    assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_INTERNAL);
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 31, "method": "session/set_model", "params": { "sessionId": sid, "modelId": "missing" } }),
    )
    .await;
    assert_eq!(recv_json(&mut r).await["error"]["code"], ERR_INTERNAL);

    // Run a prompt to completion.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 40, "method": "session/prompt", "params": { "sessionId": sid, "prompt": [{ "type": "text", "text": "hi" }] } }),
    )
    .await;
    loop {
        let msg = recv_json(&mut r).await;
        if msg.get("id") == Some(&json!(40)) {
            assert_eq!(msg["result"]["stopReason"], "end_turn");
            break;
        }
    }

    // Trigger concurrent prompt busy error + session/cancel notification + session/close.
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 41, "method": "session/prompt", "params": { "sessionId": sid, "prompt": [{ "type": "text", "text": "slow" }] } }),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 42, "method": "session/prompt", "params": { "sessionId": sid, "prompt": [{ "type": "text", "text": "second" }] } }),
    )
    .await;
    loop {
        let msg = recv_json(&mut r).await;
        if msg.get("id") == Some(&json!(42)) {
            assert_eq!(msg["error"]["code"], ERR_BUSY);
            break;
        }
    }
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": sid } }),
    )
    .await;
    loop {
        let msg = recv_json(&mut r).await;
        if msg.get("id") == Some(&json!(41)) {
            assert_eq!(msg["result"]["stopReason"], "cancelled");
            break;
        }
    }
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 50, "method": "session/close", "params": { "sessionId": sid } }),
    )
    .await;
    assert_eq!(recv_json(&mut r).await["id"], 50);

    drop(w);
    srv_task.await.unwrap().unwrap();
}

#[test]
fn select_default_model_covers_fallback_and_empty() {
    let plain = OllamaTagModel {
        name: "plain:7b".to_string(),
        model: None,
        details: super::super::ollama::OllamaTagDetails::default(),
        capabilities: vec!["completion".to_string()],
    };
    assert_eq!(
        select_default_model(None, std::slice::from_ref(&plain)).unwrap(),
        "plain:7b"
    );
    assert!(select_default_model(None, &[]).is_err());
}

#[tokio::test]
async fn acp_server_returns_busy_and_cancels_prompt_without_deadlock() {
    use axum::body::Body;
    use axum::response::Response;

    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "models": [{
                            "name": "qwen4:35b-a3b",
                            "capabilities": ["completion", "tools", "thinking"]
                        }]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/show",
            post(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "capabilities": ["completion", "tools", "thinking"],
                        "serving_context_length": 65536,
                        "model_info": { "qwen.context_length": 131072 }
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/chat",
            post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(Body::from("{\"done\":true,\"done_reason\":\"stop\"}\n"))
                    .unwrap()
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ollama = Arc::new(OllamaClient::new(format!("http://{addr}"), None).unwrap());
    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let srv_task = tokio::spawn(run_io_server(
        BufReader::new(server_in),
        server_out,
        ollama,
        ProviderDefaults::default(),
    ));

    let mut w = client_in;
    let mut r = BufReader::new(client_out);

    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "session/new", "params": { "cwd": "/tmp", "mcpServers": [] } }),
    )
    .await;
    let created = recv_json(&mut r).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_string();

    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": { "sessionId": sid, "prompt": [{ "type": "text", "text": "wait" }] } }),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    send_line(
        &mut w,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_config_option",
            "params": { "sessionId": sid, "configId": "num_ctx", "value": "32768" }
        }),
    )
    .await;
    send_line(
        &mut w,
        json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": sid } }),
    )
    .await;

    let mut saw_busy = false;
    let mut saw_cancelled = false;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !saw_busy || !saw_cancelled {
            let msg = recv_json(&mut r).await;
            if msg.get("id") == Some(&json!(3)) {
                assert_eq!(msg["error"]["code"], ERR_BUSY);
                saw_busy = true;
            } else if msg.get("id") == Some(&json!(2)) {
                assert_eq!(msg["result"]["stopReason"], "cancelled");
                saw_cancelled = true;
            }
        }
    })
    .await
    .expect("expected immediate ERR_BUSY and cancelled prompt without deadlock");

    drop(w);
    srv_task.await.unwrap().unwrap();
}
