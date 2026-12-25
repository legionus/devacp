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
