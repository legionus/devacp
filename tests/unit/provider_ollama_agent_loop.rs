// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use axum::Router;
use axum::body::Body;
use axum::http::header;
use axum::response::Response;
use axum::routing::post;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;

#[test]
fn prune_context_preserves_system_and_recent_messages() {
    let mut msgs = vec![OllamaMessage::system("SYS".to_string())];
    for i in 0..8 {
        msgs.push(OllamaMessage::tool(
            "repo_read".to_string(),
            Some(format!("c{i}")),
            "x".repeat(4_000),
        ));
    }

    let pruned = prune_context_if_needed(&mut msgs, 30_000, 32_768);
    assert!(pruned);
    assert_eq!(msgs[0].role, "system");
    assert_eq!(msgs[0].content, "SYS");
    // Older tool outputs shrunk while recent tail remains intact.
    assert!(msgs.last().unwrap().content.len() == 4_000);
    assert!(msgs[1].content.contains("truncated to fit context window"));
}

#[test]
fn prompt_blocks_conversion_handles_text_resource_and_image_note() {
    let blocks = vec![
        json!({ "type": "text", "text": "hello" }),
        json!({ "type": "resource", "resource": { "uri": "file:///a.rs", "text": "fn main(){}" } }),
        json!({ "type": "image", "data": "abc", "mimeType": "image/png" }),
    ];
    let text = prompt_blocks_to_text(&blocks);
    assert!(text.contains("hello"));
    assert!(text.contains("fn main(){}"));
    assert!(text.contains("vision support is not enabled"));
}

async fn spawn_loop_servers() -> (String, String) {
    let call_step = Arc::new(AtomicUsize::new(0));
    let ollama_app = Router::new().route(
        "/api/chat",
        post({
            let call_step = Arc::clone(&call_step);
            move || {
                let step = call_step.fetch_add(1, Ordering::SeqCst);
                async move {
                    let body = if step == 0 {
                        concat!(
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"id\":\"tc1\",\"function\":{\"name\":\"repo_inspect\",\"arguments\":{\"op\":\"overview\"}}}]},\"done\":false}\n",
                            "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":50,\"eval_count\":10}\n"
                        )
                    } else {
                        concat!(
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"All done.\",\"thinking\":\"verified\"},\"done\":false}\n",
                            "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":80,\"eval_count\":15}\n"
                        )
                    };
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(Body::from(body))
                        .unwrap()
                }
            }
        }),
    );

    let mcp_app = Router::new().route(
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
                        "result": { "protocolVersion": "2025-03-26", "instructions": "MCP ready." }
                    })
                    .to_string(),
                ),
                _ => (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": "repo tree summary" }],
                            "isError": false
                        }
                    })
                    .to_string(),
                ),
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
async fn agent_loop_executes_tool_call_and_returns_final_answer() {
    let (ollama_url, mcp_url) = spawn_loop_servers().await;
    let ollama = OllamaClient::new(ollama_url, None).unwrap();
    let mut mcp = McpHttpClient::new("devacp-repo".to_string(), mcp_url, Vec::new()).unwrap();
    mcp.initialize().await.unwrap();

    let mut state = SessionState {
        session_id: "s1".to_string(),
        cwd: "/tmp/repo".to_string(),
        model: "qwen4:35b-a3b".to_string(),
        model_info: OllamaModelInfo {
            capabilities: vec![
                "completion".to_string(),
                "tools".to_string(),
                "thinking".to_string(),
            ],
            ..Default::default()
        },
        available_models: Vec::new(),
        num_ctx: 32_768,
        thinking: None,
        keep_alive: None,
        temperature: None,
        max_steps: 5,
        mcp: Some(Arc::new(mcp)),
        tools: Vec::new(),
        ollama_tools: Vec::new(),
        messages: vec![OllamaMessage::system("sys".to_string())],
        last_prompt_eval_count: 0,
    };

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let outcome = run_prompt_turn(&ollama, &mut state, "overview?".to_string(), crx, &tx)
        .await
        .unwrap();
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(outcome.input_tokens, 130);
    assert_eq!(outcome.output_tokens, 25);

    let mut updates = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        if let Some(kind) = msg
            .pointer("/params/update/sessionUpdate")
            .and_then(Value::as_str)
        {
            updates.push(kind.to_string());
        }
    }
    assert!(updates.iter().any(|u| u == "tool_call"));
    assert!(updates.iter().any(|u| u == "tool_call_update"));
    assert!(updates.iter().any(|u| u == "agent_thought_chunk"));
    assert!(updates.iter().any(|u| u == "agent_message_chunk"));
    assert!(updates.iter().any(|u| u == "usage_update"));
}

#[test]
fn system_prompt_tool_kinds_and_prompt_blocks_cover_all_variants() {
    let with_instr = build_system_prompt("/repo", Some("Custom instr."), true);
    assert!(with_instr.contains("Custom instr."));
    let no_instr = build_system_prompt("/repo", Some("  "), true);
    assert!(no_instr.contains("Use the provided MCP tools"));
    let no_tools = build_system_prompt("/repo", None, false);
    assert!(!no_tools.contains("MCP tools"));

    let blocks = vec![
        json!({ "type": "text", "text": "" }),
        json!({ "type": "resource", "resource": { "uri": "file:///bin" } }),
        json!({ "type": "resource_link", "name": "spec.md" }),
        json!({ "type": "audio" }),
        json!({ "type": "unknown" }),
    ];
    let text = prompt_blocks_to_text(&blocks);
    assert!(text.contains("binary resource: file:///bin"));
    assert!(text.contains("[resource_link: spec.md]"));
    assert!(text.contains("audio support is not enabled"));

    assert_eq!(infer_tool_kind("repo_inspect"), "read");
    assert_eq!(infer_tool_kind("repo_search"), "search");
    assert_eq!(infer_tool_kind("repo_edit"), "edit");
    assert_eq!(infer_tool_kind("sandbox_exec"), "execute");
    assert_eq!(infer_tool_kind("custom_tool"), "other");

    // Zero context threshold and below-threshold branches + pass-2 message eviction.
    let mut small = vec![OllamaMessage::system("sys".to_string())];
    assert!(!prune_context_if_needed(&mut small, 0, 0));
    assert!(!prune_context_if_needed(&mut small, 100, 10_000));
    for i in 0..12 {
        small.push(OllamaMessage::user(format!("msg-{i}-{}", "a".repeat(600))));
    }
    assert!(prune_context_if_needed(&mut small, 10_000, 500));
    assert!(small.len() < 13);
    assert_eq!(small[0].role, "system");
}

#[tokio::test]
async fn agent_loop_handles_no_tool_support_bad_args_no_mcp_cancel_and_max_steps() {
    let call_step = Arc::new(AtomicUsize::new(0));
    let ollama_app = Router::new().route(
        "/api/chat",
        post({
            let call_step = Arc::clone(&call_step);
            move || {
                let step = call_step.fetch_add(1, Ordering::SeqCst);
                async move {
                    let body = if step == 0 {
                        concat!(
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"repo_edit\",\"arguments\":\"not-an-obj\"}},{\"function\":{\"name\":\"repo_inspect\",\"arguments\":{\"op\":\"overview\"}}}]},\"done\":false}\n",
                            "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n"
                        )
                    } else {
                        concat!(
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"repo_inspect\",\"arguments\":{\"op\":\"overview\"}}}]},\"done\":false}\n",
                            "{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n"
                        )
                    };
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(Body::from(body))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ollama_app).await;
    });
    let ollama = OllamaClient::new(format!("http://{addr}"), None).unwrap();

    // 1. Pre-cancelled turn.
    let mut state = SessionState {
        session_id: "s-cancel".to_string(),
        cwd: "/tmp".to_string(),
        model: "plain:7b".to_string(),
        model_info: OllamaModelInfo {
            capabilities: vec!["completion".to_string()],
            ..Default::default()
        },
        available_models: Vec::new(),
        num_ctx: 32_768,
        thinking: None,
        keep_alive: None,
        temperature: None,
        max_steps: 2,
        mcp: None,
        tools: vec![McpToolDef {
            name: "repo_overview".to_string(),
            description: "ov".to_string(),
            parameters: json!({}),
        }],
        ollama_tools: Vec::new(),
        messages: Vec::new(),
        last_prompt_eval_count: 0,
    };
    state.rebuild_system_prompt(None);
    state.rebuild_system_prompt(Some("Updated."));
    assert!(state.messages[0].content.contains("Updated."));

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (ctx, crx) = watch::channel(true);
    let cancelled = run_prompt_turn(&ollama, &mut state, "hi".to_string(), crx, &tx)
        .await
        .unwrap();
    assert_eq!(cancelled.stop_reason, "cancelled");
    drop(ctx);

    // 2. Non-object tool args + no MCP server attached + max_steps hit.
    state.model_info.capabilities.push("tools".to_string());
    let (_ctx2, crx2) = watch::channel(false);
    let maxed = run_prompt_turn(&ollama, &mut state, "go".to_string(), crx2, &tx)
        .await
        .unwrap();
    assert_eq!(maxed.stop_reason, "max_turn_requests");
    let mut saw_warning = false;
    let mut saw_max = false;
    while let Ok(msg) = rx.try_recv() {
        let s = msg.to_string();
        if s.contains("does not advertise tool-calling") {
            saw_warning = true;
        }
        if s.contains("Reached max_steps limit") {
            saw_max = true;
        }
    }
    assert!(saw_warning);
    assert!(saw_max);
}
