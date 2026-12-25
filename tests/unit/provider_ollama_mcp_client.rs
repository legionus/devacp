// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use axum::Router;
use axum::http::header;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::json;
use std::convert::Infallible;
use tokio::net::TcpListener;

async fn spawn_mock_mcp() -> String {
    let app = Router::new().route(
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
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "instructions": "Use MCP tools."
                        }
                    })
                    .to_string(),
                )
                    .into_response(),
                "notifications/initialized" => axum::http::StatusCode::ACCEPTED.into_response(),
                "tools/list" => (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "repo_overview",
                                "description": "Overview",
                                "inputSchema": {
                                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                                    "type": "object",
                                    "properties": { "depth": { "type": "integer" } }
                                }
                            }]
                        }
                    })
                    .to_string(),
                )
                    .into_response(),
                "tools/call" => {
                    let name = req
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if name == "slow_sse" {
                        let id_val = id.unwrap();
                        let events = vec![
                            Ok::<Event, Infallible>(
                                Event::default().data(
                                    json!({
                                        "jsonrpc": "2.0",
                                        "method": "notifications/progress",
                                        "params": { "progressToken": "tool-1", "progress": 1 }
                                    })
                                    .to_string(),
                                ),
                            ),
                            Ok(Event::default().data(
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {
                                        "content": [{ "type": "text", "text": "sse ok" }],
                                        "isError": false
                                    }
                                })
                                .to_string(),
                            )),
                        ];
                        Sse::new(futures_util::stream::iter(events)).into_response()
                    } else {
                        (
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": "json ok" }],
                                    "isError": false
                                }
                            })
                            .to_string(),
                        )
                            .into_response()
                    }
                }
                _ => Response::builder()
                    .status(400)
                    .body(axum::body::Body::from("unknown method"))
                    .unwrap()
                    .into_response(),
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

#[tokio::test]
async fn mcp_client_handles_init_list_json_and_sse_tool_calls() {
    let url = spawn_mock_mcp().await;
    let mut client = McpHttpClient::new(
        "devacp-repo".to_string(),
        url,
        vec![("Authorization".to_string(), "Bearer tok".to_string())],
    )
    .unwrap();

    client.initialize().await.unwrap();
    assert_eq!(client.instructions.as_deref(), Some("Use MCP tools."));

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "repo_overview");
    assert!(tools[0].parameters.get("$schema").is_none());

    let (_tx, rx) = watch::channel(false);
    let json_out = client
        .call_tool("repo_overview", json!({}), rx.clone())
        .await
        .unwrap();
    assert_eq!(json_out.text, "json ok");
    assert!(!json_out.is_error);

    let sse_out = client.call_tool("slow_sse", json!({}), rx).await.unwrap();
    assert_eq!(sse_out.text, "sse ok");
    assert!(!sse_out.is_error);
}
