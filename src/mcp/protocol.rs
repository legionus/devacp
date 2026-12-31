// SPDX-License-Identifier: GPL-2.0-or-later

use crate::io_util::{BoundedReadError, MAX_LINE_BYTES, read_bounded_line};
use crate::mcp::tools::{McpToolContext, ToolError, ToolRegistry};
use crate::repo::RepoContext;
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
#[cfg(test)]
pub(crate) use crate::io_util::MAX_LINE_BYTES as MAX_RPC_LINE_BYTES;

fn deserialize_present_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub(crate) struct JsonRpcIncoming {
    #[serde(default, deserialize_with = "deserialize_present_value")]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

pub(crate) async fn run_mcp_stdio(repo: Arc<RepoContext>, tool_ctx: McpToolContext) -> Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    run_mcp_io_with_context(repo, tool_ctx, BufReader::new(stdin), stdout).await
}

#[cfg(test)]
pub(crate) async fn run_mcp_io<R, W>(repo: RepoContext, reader: R, writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let repo = Arc::new(repo);
    let tool_ctx = McpToolContext {
        worker: Some(crate::mcp::worker::McpRepoWorker::spawn_in_memory(
            Arc::clone(&repo),
            Arc::new(crate::refs::RefRepoRegistry::default()),
        )),
        ..Default::default()
    };
    run_mcp_io_with_context(repo, tool_ctx, reader, writer).await
}

pub(crate) async fn run_mcp_io_with_context<R, W>(
    repo: Arc<RepoContext>,
    tool_ctx: McpToolContext,
    mut reader: R,
    mut writer: W,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let registry = Arc::new(ToolRegistry::with_tool_context(repo, tool_ctx));

    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {
                        "code": -32600,
                        "message": format!("Invalid Request: line exceeds {max_bytes} bytes")
                    }
                });
                write_json_line(&mut writer, &err_resp).await?;
                continue;
            }
            Err(BoundedReadError::Io(e)) => return Err(e.into()),
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(response) = process_jsonrpc_message(Arc::clone(&registry), trimmed).await {
            write_json_line(&mut writer, &response).await?;
        }
    }

    Ok(())
}

/// Parse a raw JSON-RPC 2.0 frame once, returning a ready-to-send parse error object on failure.
pub(crate) fn parse_jsonrpc_message(raw: &str) -> std::result::Result<JsonRpcIncoming, Value> {
    serde_json::from_str(raw).map_err(|e| {
        json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "code": -32700,
                "message": format!("Parse error: {e}")
            }
        })
    })
}

/// Dispatch a previously parsed JSON-RPC 2.0 request/notification payload.
/// Returns `None` for notifications (requests without `id`), or `Some(response)` for requests/errors.
pub(crate) async fn dispatch_parsed_jsonrpc(
    registry: Arc<ToolRegistry>,
    req: JsonRpcIncoming,
) -> Option<Value> {
    let Some(id) = req.id else {
        tracing::debug!("MCP notification: {}", req.method);
        return None;
    };
    if !(id.is_string() || id.is_number()) {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "code": -32600,
                "message": "Invalid Request: request id must be a string or number"
            }
        }));
    }

    Some(handle_request(registry, id, &req.method, req.params).await)
}

/// Process a single JSON-RPC 2.0 request/notification payload.
/// Returns `None` for notifications (requests without `id`), or `Some(response)` for requests/errors.
pub(crate) async fn process_jsonrpc_message(
    registry: Arc<ToolRegistry>,
    raw: &str,
) -> Option<Value> {
    let req = match parse_jsonrpc_message(raw) {
        Ok(r) => r,
        Err(err) => return Some(err),
    };
    dispatch_parsed_jsonrpc(registry, req).await
}

/// Extract `params._meta.progressToken` from an already-parsed `tools/call`
/// JSON-RPC request when present as a string or number.
pub(crate) fn extract_tools_call_progress_token_from(req: &JsonRpcIncoming) -> Option<Value> {
    req.id.as_ref().filter(|v| !v.is_null())?;
    if req.method != "tools/call" {
        return None;
    }
    let token = req.params.as_ref()?.get("_meta")?.get("progressToken")?;
    if token.is_string() || token.is_number() {
        Some(token.clone())
    } else {
        None
    }
}

async fn write_json_line<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) -> Result<()> {
    let serialized = serde_json::to_string(value)?;
    writer.write_all(serialized.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

async fn handle_request(
    registry: Arc<ToolRegistry>,
    id: Value,
    method: &str,
    params: Option<Value>,
) -> Value {
    match method {
        "initialize" => {
            let requested_version = params
                .as_ref()
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested_version) {
                requested_version
            } else {
                DEFAULT_PROTOCOL_VERSION
            };

            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "devacp-repo",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": registry.instructions()
                }
            })
        }
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => {
            let tools: Vec<Value> = registry
                .descriptors()
                .into_iter()
                .map(|d| {
                    json!({
                        "name": d.name,
                        "description": d.description,
                        "inputSchema": d.input_schema,
                        "annotations": d.annotations
                    })
                })
                .collect();
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": tools
                }
            })
        }
        "tools/call" => {
            let params_val = params.unwrap_or_else(|| json!({}));
            let tool_name = params_val
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = params_val
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            if tool_name.is_empty() {
                return json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32602,
                        "message": "Missing tool 'name' in tools/call"
                    }
                });
            }

            let res = registry.call_tool_async(&tool_name, args).await;

            match res {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                }),
                Err(ToolError::UnknownTool(n)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("Unknown tool: {n}")
                    }
                }),
                Err(ToolError::InvalidArgs(msg)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Invalid arguments for '{tool_name}': {msg}") }],
                        "isError": true
                    }
                }),
                Err(ToolError::Execution(msg)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }
                }),
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {other}")
            }
        }),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_protocol.rs"]
mod tests;
