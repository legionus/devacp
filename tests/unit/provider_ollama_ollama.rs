// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use axum::Router;
use axum::body::Body;
use axum::http::header;
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::json;
use tokio::net::TcpListener;

#[test]
fn model_info_parses_ollama_040_and_legacy_thinking() {
    let show_v040 = json!({
        "capabilities": ["completion", "vision", "tools", "thinking"],
        "thinking": {
            "values": [false, "off", "low", "high", "xhigh"],
            "default": "high"
        },
        "serving_context_length": 131072,
        "model_info": {
            "qwen35.context_length": 262144
        }
    });
    let info = OllamaModelInfo::from_show_json(&show_v040);
    assert!(info.supports_tools());
    assert!(info.supports_thinking());
    assert_eq!(info.serving_context_length, Some(131_072));
    assert_eq!(info.max_context_length, Some(262_144));

    let choices = build_thinking_choices(&info);
    let ids: Vec<&str> = choices.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["off", "low", "high", "xhigh"]);
    assert_eq!(default_thinking_choice_id(&info).as_deref(), Some("high"));

    assert_eq!(
        resolve_thinking_wire_value(Some("off"), &info),
        Some(json!("off"))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("medium"), &info),
        Some(json!("high"))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("xhigh"), &info),
        Some(json!("xhigh"))
    );
    assert_eq!(
        resolve_thinking_wire_value(None, &info),
        Some(json!("high"))
    );

    // Legacy Ollama without `thinking` object, only capability flag.
    let legacy = json!({
        "capabilities": ["completion", "tools", "thinking"],
        "model_info": { "llama.context_length": 65536 }
    });
    let legacy_info = OllamaModelInfo::from_show_json(&legacy);
    assert_eq!(
        resolve_thinking_wire_value(Some("low"), &legacy_info),
        Some(Value::Bool(true))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("off"), &legacy_info),
        Some(Value::Bool(false))
    );

    // Non-thinking model must never receive `think`.
    let plain = json!({ "capabilities": ["completion", "tools"] });
    let plain_info = OllamaModelInfo::from_show_json(&plain);
    assert!(!plain_info.supports_thinking());
    assert_eq!(resolve_thinking_wire_value(Some("high"), &plain_info), None);
}

#[test]
fn resolve_num_ctx_enforces_32k_minimum_default() {
    let small_serving = OllamaModelInfo {
        serving_context_length: Some(4096),
        max_context_length: Some(131_072),
        ..Default::default()
    };
    assert_eq!(resolve_effective_num_ctx(None, &small_serving), 32_768);

    let big_serving = OllamaModelInfo {
        serving_context_length: Some(131_072),
        max_context_length: Some(262_144),
        ..Default::default()
    };
    assert_eq!(resolve_effective_num_ctx(None, &big_serving), 131_072);

    let capped_model = OllamaModelInfo {
        serving_context_length: None,
        max_context_length: Some(16_384),
        ..Default::default()
    };
    assert_eq!(resolve_effective_num_ctx(None, &capped_model), 16_384);

    // Explicit user setting is preserved verbatim.
    assert_eq!(
        resolve_effective_num_ctx(Some(16_384), &big_serving),
        16_384
    );
}

#[test]
fn think_tag_parser_handles_split_chunk_boundaries() {
    let mut parser = ThinkTagParser::new();
    let mut out = Vec::new();
    for part in ["pre ", "<th", "ink>step", " 1</thi", "nk>post"] {
        out.extend(parser.push(part));
    }
    if let Some(last) = parser.finish() {
        out.push(last);
    }
    assert_eq!(
        out,
        vec![
            StreamDelta::Text("pre ".to_string()),
            StreamDelta::Thinking("step".to_string()),
            StreamDelta::Thinking(" 1".to_string()),
            StreamDelta::Text("post".to_string()),
        ]
    );
}

async fn spawn_mock_ollama() -> String {
    let app = Router::new()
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
                        "thinking": { "values": [false, "off", "low", "high"], "default": "high" },
                        "serving_context_length": 65536,
                        "model_info": { "qwen.context_length": 262144 }
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/chat",
            post(|| async {
                let body = concat!(
                    "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"thinking\":\"plan\"},\"done\":false}\n",
                    "{\"message\":{\"role\":\"assistant\",\"content\":\"<think>inner</think>hello \"},\"done\":false}\n",
                    "{\"message\":{\"role\":\"assistant\",\"content\":\"world\",\"tool_calls\":[{\"function\":{\"name\":\"repo_overview\",\"arguments\":\"{\\\"depth\\\":2}\"}}]},\"done\":false}\n",
                    "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":120,\"eval_count\":30}\n"
                );
                Response::builder()
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(Body::from(body))
                    .unwrap()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn client_lists_shows_and_streams_ndjson_with_tool_calls() {
    let base = spawn_mock_ollama().await;
    let client = OllamaClient::new(base, None).unwrap();

    let tags = client.list_models().await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "qwen4:35b-a3b");

    let info = client.show_model("qwen4:35b-a3b").await.unwrap();
    assert_eq!(info.serving_context_length, Some(65_536));

    let (_tx, rx) = watch::channel(false);
    let msgs = vec![OllamaMessage::user("hi".to_string())];
    let mut deltas = Vec::new();
    let turn = client
        .chat_stream(
            OllamaChatRequest {
                model: "qwen4:35b-a3b",
                messages: &msgs,
                tools: &[],
                num_ctx: 65_536,
                thinking: Some(json!("high")),
                keep_alive: Some("5m"),
                temperature: Some(0.1),
            },
            rx,
            |d| deltas.push(d),
        )
        .await
        .unwrap();

    assert!(!turn.cancelled);
    assert_eq!(turn.thinking, "planinner");
    assert_eq!(turn.content, "hello world");
    assert_eq!(turn.prompt_eval_count, 120);
    assert_eq!(turn.eval_count, 30);
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].function.name, "repo_overview");
    assert_eq!(turn.tool_calls[0].function.arguments, json!({ "depth": 2 }));
    assert!(!deltas.is_empty());
}

#[test]
fn thinking_helpers_cover_bool_fallbacks_and_edge_cases() {
    let bool_only = OllamaModelInfo::from_show_json(&json!({
        "capabilities": ["thinking"],
        "thinking": { "values": [false, true, "", 42], "default": true }
    }));
    let ids: Vec<String> = build_thinking_choices(&bool_only)
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, vec!["off", "on"]);
    assert_eq!(
        default_thinking_choice_id(&bool_only).as_deref(),
        Some("on")
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("on"), &bool_only),
        Some(Value::Bool(true))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("off"), &bool_only),
        Some(Value::Bool(false))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("bogus"), &bool_only),
        Some(Value::Bool(true))
    );

    let str_subset = OllamaModelInfo::from_show_json(&json!({
        "capabilities": ["thinking"],
        "thinking": { "values": ["off", "low", "high"], "default": "off" }
    }));
    assert_eq!(
        resolve_thinking_wire_value(Some("on"), &str_subset),
        Some(json!("low"))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("xhigh"), &str_subset),
        Some(json!("high"))
    );
    assert_eq!(
        resolve_thinking_wire_value(Some("low"), &str_subset),
        Some(json!("low"))
    );
    assert_eq!(
        resolve_effective_num_ctx(
            Some(200_000),
            &OllamaModelInfo {
                max_context_length: Some(100_000),
                ..Default::default()
            }
        ),
        200_000
    );

    // Flush trailing buffered text on ThinkTagParser::finish.
    let mut parser = ThinkTagParser::new();
    let _ = parser.push("abc<th");
    assert_eq!(parser.finish(), Some(StreamDelta::Text("<th".to_string())));
}

#[tokio::test]
async fn client_handles_http_errors_stream_error_and_pre_cancel() {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                Response::builder()
                    .status(500)
                    .body(Body::from("boom"))
                    .unwrap()
            }),
        )
        .route(
            "/api/show",
            post(|| async {
                Response::builder()
                    .status(404)
                    .body(Body::from("missing"))
                    .unwrap()
            }),
        )
        .route(
            "/api/chat",
            post(|body: String| async move {
                if body.contains("stream-err") {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(Body::from("{\"error\":\"out of memory\"}\n"))
                        .unwrap()
                } else {
                    Response::builder()
                        .status(503)
                        .body(Body::from("unavailable"))
                        .unwrap()
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = OllamaClient::new(format!("http://{addr}"), Some("tok".to_string())).unwrap();
    assert!(client.list_models().await.is_err());
    assert!(client.show_model("m").await.is_err());

    let msgs = vec![OllamaMessage::user("hi".to_string())];
    let (_tx, rx) = watch::channel(true);
    let pre = client
        .chat_stream(
            OllamaChatRequest {
                model: "m",
                messages: &msgs,
                tools: &[],
                num_ctx: 32_768,
                thinking: None,
                keep_alive: None,
                temperature: None,
            },
            rx,
            |_| {},
        )
        .await
        .unwrap();
    assert!(pre.cancelled);

    let (_tx2, rx2) = watch::channel(false);
    assert!(
        client
            .chat_stream(
                OllamaChatRequest {
                    model: "m",
                    messages: &msgs,
                    tools: &[],
                    num_ctx: 32_768,
                    thinking: None,
                    keep_alive: None,
                    temperature: None,
                },
                rx2.clone(),
                |_| {},
            )
            .await
            .is_err()
    );
    let err_msgs = vec![OllamaMessage::user("stream-err".to_string())];
    assert!(
        client
            .chat_stream(
                OllamaChatRequest {
                    model: "m",
                    messages: &err_msgs,
                    tools: &[],
                    num_ctx: 32_768,
                    thinking: None,
                    keep_alive: None,
                    temperature: None,
                },
                rx2,
                |_| {},
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("out of memory")
    );
}

#[tokio::test]
async fn chat_stream_completes_when_cancel_sender_is_dropped() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async {
            let stream = futures_util::stream::unfold(0u8, |step| async move {
                match step {
                    0 => Some((
                        Ok::<_, std::convert::Infallible>(
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"hello \"},\"done\":false}\n",
                        ),
                        1,
                    )),
                    1 => {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        Some((
                            Ok(
                                "{\"message\":{\"role\":\"assistant\",\"content\":\"world\"},\"done\":true,\"done_reason\":\"stop\"}\n",
                            ),
                            2,
                        ))
                    }
                    _ => None,
                }
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "application/x-ndjson")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = OllamaClient::new(format!("http://{addr}"), None).unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let mut cancel_tx = Some(cancel_tx);

    let msgs = vec![OllamaMessage::user("hi".to_string())];
    let turn = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.chat_stream(
            OllamaChatRequest {
                model: "m",
                messages: &msgs,
                tools: &[],
                num_ctx: 32_768,
                thinking: None,
                keep_alive: None,
                temperature: None,
            },
            cancel_rx,
            |_| {
                // Drop sender while the stream is actively waiting for the next chunk.
                let _ = cancel_tx.take();
            },
        ),
    )
    .await
    .expect("chat_stream must not spin when cancel_tx is dropped")
    .unwrap();

    assert!(!turn.cancelled);
    assert_eq!(turn.content, "hello world");
}

#[test]
fn apply_delta_caps_content_and_thinking_on_utf8_boundary() {
    let mut res = OllamaTurnResult::default();
    let near_cap = "x".repeat(MAX_ACCUMULATED_TEXT_BYTES - 2);
    apply_delta(&StreamDelta::Text(near_cap.clone()), &mut res);
    apply_delta(&StreamDelta::Text("😀extra".to_string()), &mut res);
    assert_eq!(res.content.len(), MAX_ACCUMULATED_TEXT_BYTES - 2);

    apply_delta(&StreamDelta::Thinking(near_cap), &mut res);
    apply_delta(&StreamDelta::Thinking("😀extra".to_string()), &mut res);
    assert_eq!(res.thinking.len(), MAX_ACCUMULATED_TEXT_BYTES - 2);
}
