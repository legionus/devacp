// SPDX-License-Identifier: GPL-2.0-or-later

//! Minimal HTTP MCP client for calling the attached `devacp-repo` server.
//!
//! Supports both immediate `application/json` replies and `text/event-stream`
//! responses carrying `notifications/progress` frames during long tool calls
//! or approval waits.

use crate::schema::normalize_tool_schema;
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_ERROR_BODY_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct McpToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl McpToolDef {
    pub(crate) fn to_ollama_tool(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct McpToolOutput {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug)]
pub(crate) enum McpCallError {
    Cancelled,
    Other(anyhow::Error),
}

impl std::fmt::Display for McpCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "MCP tool call cancelled"),
            Self::Other(err) => write!(f, "{err:#}"),
        }
    }
}

pub(crate) struct McpHttpClient {
    http: reqwest::Client,
    url: String,
    extra_headers: HeaderMap,
    next_id: AtomicU64,
    pub server_name: String,
    pub instructions: Option<String>,
}

impl McpHttpClient {
    pub(crate) fn new(name: String, url: String, headers: Vec<(String, String)>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .context("Failed to build HTTP client for MCP")?;

        let mut extra_headers = HeaderMap::new();
        for (k, v) in headers {
            let hname = HeaderName::from_bytes(k.as_bytes())
                .with_context(|| format!("Invalid MCP header name '{k}'"))?;
            let hval = HeaderValue::from_str(&v)
                .with_context(|| format!("Invalid MCP header value for '{k}'"))?;
            extra_headers.insert(hname, hval);
        }

        Ok(Self {
            http,
            url,
            extra_headers,
            next_id: AtomicU64::new(1),
            server_name: name,
            instructions: None,
        })
    }

    fn request_headers(&self) -> HeaderMap {
        let mut h = self.extra_headers.clone();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        h.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        h
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) async fn initialize(&mut self) -> Result<()> {
        let id = self.alloc_id();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "devacp-provider-ollama",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let resp = self
            .http
            .post(&self.url)
            .headers(self.request_headers())
            .timeout(CONTROL_TIMEOUT)
            .json(&payload)
            .send()
            .await
            .with_context(|| format!("Failed to initialize MCP server '{}'", self.server_name))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("MCP initialize returned HTTP {status}: {body}"));
        }
        let body: Value = resp
            .json()
            .await
            .context("Failed to decode MCP initialize response")?;
        if let Some(err) = body.get("error") {
            return Err(anyhow!("MCP initialize error: {err}"));
        }
        self.instructions = body
            .pointer("/result/instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Best-effort initialized notification.
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let _ = self
            .http
            .post(&self.url)
            .headers(self.request_headers())
            .timeout(CONTROL_TIMEOUT)
            .json(&notif)
            .send()
            .await;

        Ok(())
    }

    pub(crate) async fn list_tools(&self) -> Result<Vec<McpToolDef>> {
        let id = self.alloc_id();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/list",
            "params": {}
        });
        let resp = self
            .http
            .post(&self.url)
            .headers(self.request_headers())
            .timeout(CONTROL_TIMEOUT)
            .json(&payload)
            .send()
            .await
            .context("Failed to call MCP tools/list")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("MCP tools/list returned HTTP {status}: {body}"));
        }
        let body: Value = resp
            .json()
            .await
            .context("Failed to decode MCP tools/list response")?;
        if let Some(err) = body.get("error") {
            return Err(anyhow!("MCP tools/list error: {err}"));
        }

        let tools = body
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut out = Vec::with_capacity(tools.len());
        for t in tools {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_schema = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            out.push(McpToolDef {
                name: name.to_string(),
                description,
                parameters: normalize_tool_schema(&raw_schema),
            });
        }
        Ok(out)
    }

    pub(crate) async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> std::result::Result<McpToolOutput, McpCallError> {
        let id = self.alloc_id();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
                "_meta": {
                    "progressToken": format!("tool-{id}")
                }
            }
        });

        if *cancel_rx.borrow() {
            return Err(McpCallError::Cancelled);
        }

        let send_fut = self
            .http
            .post(&self.url)
            .headers(self.request_headers())
            .json(&payload)
            .send();

        let resp = tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    return Err(McpCallError::Cancelled);
                }
                return Err(McpCallError::Other(anyhow!("MCP tools/call cancelled")));
            }
            res = send_fut => res
                .with_context(|| format!("Failed to call MCP tool '{name}'"))
                .map_err(McpCallError::Other)?,
        };

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_http_body(resp, MAX_MCP_ERROR_BODY_BYTES, cancel_rx, true)
                .await
                .unwrap_or_default();
            return Err(McpCallError::Other(anyhow!(
                "MCP tools/call '{name}' returned HTTP {status}: {body}"
            )));
        }

        let is_sse = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

        let rpc_val = if is_sse {
            read_sse_jsonrpc_response(resp, id, cancel_rx).await?
        } else {
            let raw =
                read_bounded_http_body(resp, MAX_MCP_RESPONSE_BYTES, cancel_rx, false).await?;
            serde_json::from_str::<Value>(&raw)
                .context("Failed to decode MCP tools/call JSON response")
                .map_err(McpCallError::Other)?
        };

        if let Some(err) = rpc_val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            return Ok(McpToolOutput {
                text: format!("Tool error: {msg}"),
                is_error: true,
            });
        }

        let result = rpc_val.get("result").cloned().unwrap_or(Value::Null);
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = extract_mcp_result_text(&result);
        Ok(McpToolOutput { text, is_error })
    }
}

fn extract_mcp_result_text(result: &Value) -> String {
    let Some(items) = result.get("content").and_then(Value::as_array) else {
        return result.to_string();
    };
    let mut parts = Vec::new();
    for item in items {
        if let Some(t) = item.get("text").and_then(Value::as_str) {
            parts.push(t.to_string());
        } else if let Some(ty) = item.get("type").and_then(Value::as_str) {
            parts.push(format!("[{ty}]"));
        }
    }
    parts.join("\n")
}

async fn read_bounded_http_body(
    resp: reqwest::Response,
    max_bytes: usize,
    mut cancel_rx: watch::Receiver<bool>,
    truncate_on_cap: bool,
) -> std::result::Result<String, McpCallError> {
    if *cancel_rx.borrow() {
        return Err(McpCallError::Cancelled);
    }
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut cancel_open = true;

    loop {
        let maybe_chunk = tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => return Err(McpCallError::Cancelled),
                    Ok(()) => continue,
                    Err(_) => {
                        if *cancel_rx.borrow() {
                            return Err(McpCallError::Cancelled);
                        }
                        cancel_open = false;
                        continue;
                    }
                }
            }
            item = stream.next() => item,
        };
        let Some(chunk_res) = maybe_chunk else {
            break;
        };
        let chunk = chunk_res
            .context("Failed to read MCP tool response body")
            .map_err(McpCallError::Other)?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            if truncate_on_cap {
                let take = max_bytes.saturating_sub(buf.len());
                if let Some(prefix) = chunk.get(..take) {
                    buf.extend_from_slice(prefix);
                }
                break;
            }
            return Err(McpCallError::Other(anyhow!(
                "MCP tool response body exceeded {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn read_sse_jsonrpc_response(
    resp: reqwest::Response,
    expected_id: u64,
    mut cancel_rx: watch::Receiver<bool>,
) -> std::result::Result<Value, McpCallError> {
    let mut stream = resp.bytes_stream();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut data_bytes: usize = 0;

    let flush_event = |lines: &mut Vec<String>,
                       bytes: &mut usize|
     -> std::result::Result<Option<Value>, McpCallError> {
        if lines.is_empty() {
            return Ok(None);
        }
        let payload = lines.join("\n");
        lines.clear();
        *bytes = 0;
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let val: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("Invalid JSON in MCP SSE event: {trimmed}"))
            .map_err(McpCallError::Other)?;
        if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(Some(val));
        }
        Ok(None)
    };

    if *cancel_rx.borrow() {
        return Err(McpCallError::Cancelled);
    }
    let mut cancel_open = true;

    loop {
        let maybe_chunk = tokio::select! {
            biased;
            changed = cancel_rx.changed(), if cancel_open => {
                match changed {
                    Ok(()) if *cancel_rx.borrow() => {
                        return Err(McpCallError::Cancelled);
                    }
                    Ok(()) => continue,
                    Err(_) => {
                        if *cancel_rx.borrow() {
                            return Err(McpCallError::Cancelled);
                        }
                        cancel_open = false;
                        continue;
                    }
                }
            }
            item = stream.next() => item,
        };

        let Some(chunk_res) = maybe_chunk else {
            break;
        };
        let chunk = chunk_res
            .context("Error reading MCP SSE response stream")
            .map_err(McpCallError::Other)?;

        let mut slice = &chunk[..];
        while let Some((piece, rest)) = slice
            .iter()
            .position(|&b| b == b'\n')
            .and_then(|nl| Some((slice.get(..nl)?, slice.get(nl + 1..)?)))
        {
            if line_buf.len() + piece.len() > MAX_SSE_LINE_BYTES {
                return Err(McpCallError::Other(anyhow!(
                    "MCP SSE line exceeded {MAX_SSE_LINE_BYTES} bytes"
                )));
            }
            line_buf.extend_from_slice(piece);
            let line = String::from_utf8_lossy(&line_buf)
                .trim_end_matches('\r')
                .to_string();
            line_buf.clear();
            slice = rest;

            if line.is_empty() {
                if let Some(matched) = flush_event(&mut data_lines, &mut data_bytes)? {
                    return Ok(matched);
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                let d = data.trim_start();
                let next_bytes = data_bytes.saturating_add(d.len()).saturating_add(1);
                if next_bytes > MAX_SSE_EVENT_BYTES {
                    return Err(McpCallError::Other(anyhow!(
                        "MCP SSE event exceeded {MAX_SSE_EVENT_BYTES} bytes"
                    )));
                }
                data_bytes = next_bytes;
                data_lines.push(d.to_string());
            }
        }

        if !slice.is_empty() {
            if line_buf.len() + slice.len() > MAX_SSE_LINE_BYTES {
                return Err(McpCallError::Other(anyhow!(
                    "MCP SSE line exceeded {MAX_SSE_LINE_BYTES} bytes"
                )));
            }
            line_buf.extend_from_slice(slice);
        }
    }

    if !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf)
            .trim_end_matches('\r')
            .to_string();
        if let Some(data) = line.strip_prefix("data:") {
            let d = data.trim_start();
            let next_bytes = data_bytes.saturating_add(d.len()).saturating_add(1);
            if next_bytes > MAX_SSE_EVENT_BYTES {
                return Err(McpCallError::Other(anyhow!(
                    "MCP SSE event exceeded {MAX_SSE_EVENT_BYTES} bytes"
                )));
            }
            data_bytes = next_bytes;
            data_lines.push(d.to_string());
        }
    }
    if let Some(matched) = flush_event(&mut data_lines, &mut data_bytes)? {
        return Ok(matched);
    }

    Err(McpCallError::Other(anyhow!(
        "MCP SSE stream ended before returning JSON-RPC response for id={expected_id}"
    )))
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_mcp_client.rs"]
mod tests;
