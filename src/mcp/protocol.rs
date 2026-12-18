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
pub use crate::io_util::MAX_LINE_BYTES as MAX_RPC_LINE_BYTES;

#[derive(Debug, Deserialize)]
struct JsonRpcIncoming {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

pub async fn run_mcp_stdio(repo: Arc<RepoContext>, tool_ctx: McpToolContext) -> Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    run_mcp_io_with_context(repo, tool_ctx, BufReader::new(stdin), stdout).await
}

#[cfg(test)]
pub async fn run_mcp_io<R, W>(repo: RepoContext, reader: R, writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    run_mcp_io_with_context(Arc::new(repo), McpToolContext::default(), reader, writer).await
}

pub async fn run_mcp_io_with_context<R, W>(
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

/// Process a single JSON-RPC 2.0 request/notification payload.
/// Returns `None` for notifications (requests without `id`), or `Some(response)` for requests/errors.
pub async fn process_jsonrpc_message(registry: Arc<ToolRegistry>, raw: &str) -> Option<Value> {
    let req: JsonRpcIncoming = match serde_json::from_str(raw) {
        Ok(r) => r,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {
                    "code": -32700,
                    "message": format!("Parse error: {e}")
                }
            }));
        }
    };

    let Some(id) = req.id else {
        tracing::debug!("MCP notification: {}", req.method);
        return None;
    };

    Some(handle_request(registry, id, &req.method, req.params).await)
}

/// Extract `params._meta.progressToken` from a `tools/call` JSON-RPC request
/// when present as a string or number (per MCP progress specification).
pub fn extract_tools_call_progress_token(raw: &str) -> Option<Value> {
    let req: JsonRpcIncoming = serde_json::from_str(raw).ok()?;
    req.id.as_ref().filter(|v| !v.is_null())?;
    if req.method != "tools/call" {
        return None;
    }
    let token = req
        .params
        .as_ref()?
        .get("_meta")?
        .get("progressToken")?;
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
                    "instructions": "MANDATORY: inspect this repository exclusively through the devacp-repo MCP tools below; do not guess repository contents. Required workflow for every task: (1) orient with repo_overview or repo_tree before any code change; (2) locate code with repo_search and repo_symbols; (3) read only targeted sections via repo_read_context; (4) inspect git state and history with repo_git_status, repo_git_diff, repo_git_show, repo_git_log, and repo_related_files; (5) call repo_refs_list and pass repo=\"<name>\" to read-only tools to inspect attached reference repositories; (6) before starting non-trivial work, consult persistent notes with repo_memory_search and repo_memory_list, and after completing significant findings, decisions, or fixes, record them with repo_memory_save so future sessions benefit; (7) search past conversations with repo_session_search and repo_session_read when prior context is relevant. Do not repeat identical read-only tool calls when files have not changed; reuse prior tool outputs already in context."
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
                        "inputSchema": d.input_schema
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
