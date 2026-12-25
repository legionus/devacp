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
