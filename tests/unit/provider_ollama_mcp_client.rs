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

#[tokio::test]
async fn mcp_client_handles_errors_cancellation_and_header_validation() {
    assert!(
        McpHttpClient::new(
            "bad".to_string(),
            "http://127.0.0.1:1/mcp".to_string(),
            vec![("bad header".to_string(), "v".to_string())],
        )
        .is_err()
    );
    assert_eq!(
        McpCallError::Cancelled.to_string(),
        "MCP tool call cancelled"
    );
    assert!(
        McpCallError::Other(anyhow::anyhow!("boom"))
            .to_string()
            .contains("boom")
    );
    assert_eq!(
        extract_mcp_result_text(&json!({ "plain": 1 })),
        "{\"plain\":1}"
    );
    assert_eq!(
        extract_mcp_result_text(&json!({ "content": [{ "type": "image" }, { "text": "ok" }] })),
        "[image]\nok"
    );

    let app = Router::new().route(
        "/mcp",
        post(|body: String| async move {
            let req: Value = serde_json::from_str(&body).unwrap();
            let id = req.get("id").cloned();
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            match method {
                "initialize" => (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -1, "message": "denied" } })
                        .to_string(),
                )
                    .into_response(),
                "tools/list" => Response::builder()
                    .status(500)
                    .body(axum::body::Body::from("fail"))
                    .unwrap()
                    .into_response(),
                "tools/call" => {
                    let name = req
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if name == "rpc_err" {
                        (
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "bad args" } })
                                .to_string(),
                        )
                            .into_response()
                    } else if name == "sse_eof" {
                        Sse::new(futures_util::stream::iter(Vec::<Result<Event, Infallible>>::new()))
                            .into_response()
                    } else {
                        Response::builder()
                            .status(502)
                            .body(axum::body::Body::from("bad gateway"))
                            .unwrap()
                            .into_response()
                    }
                }
                _ => axum::http::StatusCode::BAD_REQUEST.into_response(),
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut client = McpHttpClient::new(
        "err-mcp".to_string(),
        format!("http://{addr}/mcp"),
        Vec::new(),
    )
    .unwrap();
    assert!(client.initialize().await.is_err());
    assert!(client.list_tools().await.is_err());

    let (_tx, rx_cancel) = watch::channel(true);
    assert!(matches!(
        client.call_tool("x", json!({}), rx_cancel).await,
        Err(McpCallError::Cancelled)
    ));

    let (_tx2, rx_ok) = watch::channel(false);
    let rpc_err = client
        .call_tool("rpc_err", json!({}), rx_ok.clone())
        .await
        .unwrap();
    assert!(rpc_err.is_error);
    assert!(rpc_err.text.contains("bad args"));
    assert!(
        client
            .call_tool("sse_eof", json!({}), rx_ok.clone())
            .await
            .is_err()
    );
    assert!(
        client
            .call_tool("http_err", json!({}), rx_ok)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn sse_call_tool_completes_when_cancel_sender_is_dropped() {
    let headers_sent = std::sync::Arc::new(tokio::sync::Notify::new());
    let headers_sent_srv = std::sync::Arc::clone(&headers_sent);
    let app = Router::new().route(
        "/mcp",
        post(move |body: String| {
            let headers_sent_srv = std::sync::Arc::clone(&headers_sent_srv);
            async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let id_val = req.get("id").cloned().unwrap_or(Value::Null);
                let stream = futures_util::stream::unfold(0u8, move |step| {
                    let id_val = id_val.clone();
                    let headers_sent_srv = std::sync::Arc::clone(&headers_sent_srv);
                    async move {
                        match step {
                            0 => {
                                headers_sent_srv.notify_one();
                                Some((
                                    Ok::<Event, Infallible>(
                                        Event::default().data(
                                            json!({
                                                "jsonrpc": "2.0",
                                                "method": "notifications/progress",
                                                "params": { "progress": 1 }
                                            })
                                            .to_string(),
                                        ),
                                    ),
                                    1,
                                ))
                            }
                            1 => {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                Some((
                                    Ok(Event::default().data(
                                        json!({
                                            "jsonrpc": "2.0",
                                            "id": id_val,
                                            "result": {
                                                "content": [{ "type": "text", "text": "delayed sse ok" }],
                                                "isError": false
                                            }
                                        })
                                        .to_string(),
                                    )),
                                    2,
                                ))
                            }
                            _ => None,
                        }
                    }
                });
                Sse::new(stream).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = McpHttpClient::new(
        "dropped-cancel".to_string(),
        format!("http://{addr}/mcp"),
        Vec::new(),
    )
    .unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    tokio::spawn(async move {
        headers_sent.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        drop(cancel_tx);
    });

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.call_tool("slow_tool", json!({}), cancel_rx),
    )
    .await
    .expect("SSE call_tool must not spin when cancel_tx is dropped")
    .unwrap();

    assert_eq!(out.text, "delayed sse ok");
    assert!(!out.is_error);
}

#[tokio::test]
async fn mcp_client_rejects_oversized_non_sse_body_and_sse_event() {
    let app = Router::new().route(
        "/mcp",
        post(|body: String| async move {
            let req: Value = serde_json::from_str(&body).unwrap();
            let name = req
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if name == "big_sse" {
                let raw = futures_util::stream::unfold(0u8, move |step| {
                    let c = "s".repeat(MAX_SSE_EVENT_BYTES / 2 + 1024);
                    async move {
                        match step {
                            0 | 1 => Some((Ok::<_, Infallible>(format!("data: {c}\n")), step + 1)),
                            2 => Some((Ok("\n".to_string()), 3)),
                            _ => None,
                        }
                    }
                });
                Response::builder()
                    .header(CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from_stream(raw))
                    .unwrap()
            } else {
                let big = "b".repeat(MAX_MCP_RESPONSE_BYTES + 128);
                Response::builder()
                    .header(CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(big))
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = McpHttpClient::new(
        "cap-mcp".to_string(),
        format!("http://{addr}/mcp"),
        Vec::new(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);

    let err_json = client
        .call_tool("big_json", json!({}), rx.clone())
        .await
        .unwrap_err();
    match err_json {
        McpCallError::Other(e) => assert!(e.to_string().contains("exceeded"), "got: {e}"),
        McpCallError::Cancelled => panic!("unexpected cancel"),
    }

    let err_sse = client
        .call_tool("big_sse", json!({}), rx)
        .await
        .unwrap_err();
    match err_sse {
        McpCallError::Other(e) => assert!(e.to_string().contains("SSE event exceeded"), "got: {e}"),
        McpCallError::Cancelled => panic!("unexpected cancel"),
    }
}
