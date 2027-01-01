// SPDX-License-Identifier: GPL-2.0-or-later

//! Native HTTP client for Ollama `/api/tags`, `/api/show`, and streaming `/api/chat`.

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::sync::watch;

pub(crate) const MIN_DEFAULT_NUM_CTX: u32 = 32_768;
pub(crate) const MAX_NDJSON_LINE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_ACCUMULATED_TEXT_BYTES: usize = 2 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct OllamaClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct OllamaTagDetails {
    #[serde(default)]
    pub parameter_size: Option<String>,
    #[serde(default)]
    pub quantization_level: Option<String>,
    #[serde(default)]
    pub context_length: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct OllamaTagModel {
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub details: OllamaTagDetails,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl OllamaTagModel {
    pub(crate) fn supports_tools(&self) -> bool {
        self.capabilities.iter().any(|c| c == "tools")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThinkingSpec {
    pub values: Vec<Value>,
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OllamaModelInfo {
    pub capabilities: Vec<String>,
    pub thinking: Option<ThinkingSpec>,
    pub serving_context_length: Option<u32>,
    pub max_context_length: Option<u32>,
}

impl OllamaModelInfo {
    pub(crate) fn supports_tools(&self) -> bool {
        self.capabilities.iter().any(|c| c == "tools")
    }

    pub(crate) fn supports_thinking(&self) -> bool {
        self.thinking.is_some() || self.capabilities.iter().any(|c| c == "thinking")
    }

    pub(crate) fn from_show_json(val: &Value) -> Self {
        let capabilities = val
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let thinking = if let Some(obj) = val.get("thinking").and_then(Value::as_object) {
            let values = obj
                .get("values")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if values.is_empty() {
                None
            } else {
                Some(ThinkingSpec {
                    values,
                    default: obj.get("default").cloned().filter(|v| !v.is_null()),
                })
            }
        } else if capabilities.iter().any(|c| c == "thinking") {
            Some(ThinkingSpec {
                values: vec![Value::Bool(false), Value::Bool(true)],
                default: Some(Value::Bool(true)),
            })
        } else {
            None
        };

        let serving_context_length = val
            .get("serving_context_length")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);

        let max_context_length =
            val.get("model_info")
                .and_then(Value::as_object)
                .and_then(|info| {
                    info.iter()
                        .filter(|(k, _)| k.ends_with(".context_length"))
                        .filter_map(|(_, v)| v.as_u64())
                        .filter_map(|n| u32::try_from(n).ok())
                        .find(|&n| n > 0)
                });

        Self {
            capabilities,
            thinking,
            serving_context_length,
            max_context_length,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThinkingChoice {
    pub id: String,
    pub label: String,
}

/// Build deduplicated ACP select options for `thought_level` from model metadata.
pub(crate) fn build_thinking_choices(info: &OllamaModelInfo) -> Vec<ThinkingChoice> {
    let Some(spec) = &info.thinking else {
        return Vec::new();
    };
    let has_str_off = spec
        .values
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("off")));

    let mut out = Vec::new();
    for val in &spec.values {
        let (id, label) = match val {
            Value::Bool(false) if has_str_off => continue,
            Value::Bool(false) => ("off".to_string(), "Off".to_string()),
            Value::Bool(true) => ("on".to_string(), "On".to_string()),
            Value::String(s) => {
                let id = s.trim().to_ascii_lowercase();
                if id.is_empty() {
                    continue;
                }
                let label = capitalize(&id);
                (id, label)
            }
            _ => continue,
        };
        if !out.iter().any(|c: &ThinkingChoice| c.id == id) {
            out.push(ThinkingChoice { id, label });
        }
    }
    out
}

pub(crate) fn default_thinking_choice_id(info: &OllamaModelInfo) -> Option<String> {
    let spec = info.thinking.as_ref()?;
    if let Some(def) = &spec.default {
        match def {
            Value::Bool(false) => return Some("off".to_string()),
            Value::Bool(true) => return Some("on".to_string()),
            Value::String(s) => return Some(s.trim().to_ascii_lowercase()),
            _ => {}
        }
    }
    build_thinking_choices(info).first().map(|c| c.id.clone())
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Resolve effective `num_ctx` for a session.
///
/// Explicit user choices are respected as-is (with warnings if small/large).
/// When omitted, defaults to at least `MIN_DEFAULT_NUM_CTX` (32768) or the
/// model's `serving_context_length` if higher, capped at `max_context_length`.
pub(crate) fn resolve_effective_num_ctx(explicit: Option<u32>, info: &OllamaModelInfo) -> u32 {
    if let Some(n) = explicit {
        if n < MIN_DEFAULT_NUM_CTX {
            tracing::warn!(
                "Configured num_ctx={n} is below recommended minimum {MIN_DEFAULT_NUM_CTX}"
            );
        }
        if let Some(max) = info.max_context_length
            && n > max
        {
            tracing::warn!("Configured num_ctx={n} exceeds model context_length={max}");
        }
        return n;
    }

    let base = info
        .serving_context_length
        .unwrap_or(MIN_DEFAULT_NUM_CTX)
        .max(MIN_DEFAULT_NUM_CTX);
    match info.max_context_length {
        Some(max) if max > 0 => base.min(max),
        _ => base,
    }
}

/// Map a user-facing thinking setting onto the exact JSON value supported by
/// the model's `/api/show` `thinking.values` list.
pub(crate) fn resolve_thinking_wire_value(
    requested: Option<&str>,
    info: &OllamaModelInfo,
) -> Option<Value> {
    let spec = info.thinking.as_ref()?;
    let norm = requested.map(|s| s.trim().to_ascii_lowercase());

    let Some(req) = norm else {
        return spec.default.clone();
    };

    let has_bool_false = spec.values.iter().any(|v| v == &Value::Bool(false));
    let has_bool_true = spec.values.iter().any(|v| v == &Value::Bool(true));
    let find_str = |target: &str| {
        spec.values
            .iter()
            .find(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(target)))
            .cloned()
    };

    match req.as_str() {
        "off" | "false" => find_str("off")
            .or_else(|| has_bool_false.then_some(Value::Bool(false)))
            .or_else(|| spec.default.clone()),
        "on" | "true" => {
            if has_bool_true {
                Some(Value::Bool(true))
            } else if let Some(def) = spec.default.as_ref().filter(|d| !is_thinking_off(d)) {
                Some(def.clone())
            } else {
                spec.values.iter().find(|v| !is_thinking_off(v)).cloned()
            }
        }
        level @ ("low" | "medium" | "high" | "xhigh") => {
            if let Some(exact) = find_str(level) {
                Some(exact)
            } else if has_bool_true {
                Some(Value::Bool(true))
            } else {
                // Closest available fallback for models with a subset of levels.
                let fallbacks: &[&str] = match level {
                    "medium" => &["high", "low"],
                    "xhigh" => &["high", "medium"],
                    "low" => &["medium", "high"],
                    _ => &["medium", "xhigh", "low"],
                };
                fallbacks
                    .iter()
                    .find_map(|f| find_str(f))
                    .or_else(|| spec.default.clone())
            }
        }
        _ => spec.default.clone(),
    }
}

fn is_thinking_off(v: &Value) -> bool {
    matches!(v, Value::Bool(false))
        || v.as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false"))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct OllamaToolFunction {
    pub name: String,
    #[serde(default = "empty_object")]
    pub arguments: Value,
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct OllamaToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub function: OllamaToolFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct OllamaMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<OllamaToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl OllamaMessage {
    pub(crate) fn system(content: String) -> Self {
        Self {
            role: "system".to_string(),
            content,
            thinking: None,
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
        }
    }

    pub(crate) fn user(content: String) -> Self {
        Self {
            role: "user".to_string(),
            content,
            thinking: None,
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
        }
    }

    pub(crate) fn assistant(
        content: String,
        thinking: Option<String>,
        tool_calls: Vec<OllamaToolCall>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content,
            thinking: thinking.filter(|s| !s.is_empty()),
            tool_calls,
            tool_name: None,
            tool_call_id: None,
        }
    }

    pub(crate) fn tool(tool_name: String, tool_call_id: Option<String>, content: String) -> Self {
        Self {
            role: "tool".to_string(),
            content,
            thinking: None,
            tool_calls: Vec::new(),
            tool_name: Some(tool_name),
            tool_call_id,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OllamaChatRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [OllamaMessage],
    pub tools: &'a [Value],
    pub num_ctx: u32,
    pub thinking: Option<Value>,
    pub keep_alive: Option<&'a str>,
    pub temperature: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamDelta {
    Thinking(String),
    Text(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct OllamaTurnResult {
    pub content: String,
    pub thinking: String,
    pub tool_calls: Vec<OllamaToolCall>,
    pub prompt_eval_count: u64,
    pub eval_count: u64,
    pub done_reason: Option<String>,
    pub cancelled: bool,
}

#[derive(Debug, Deserialize)]
struct TagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagModel>,
}

#[derive(Debug, Deserialize)]
struct ChatStreamChunk {
    #[serde(default)]
    message: Option<ChatStreamMessage>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChatStreamMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<RawToolCall>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    id: Option<String>,
    function: RawToolFunction,
}

#[derive(Debug, Deserialize)]
struct RawToolFunction {
    name: String,
    #[serde(default)]
    arguments: Value,
}

fn normalize_raw_tool_call(raw: RawToolCall, seq: usize) -> OllamaToolCall {
    // Ollama expects object arguments in history; if a server/model sends a
    // JSON-encoded string, parse it when valid and preserve raw string otherwise
    // so the tool loop can emit a clear error back to the model.
    let arguments = match raw.function.arguments {
        Value::String(s) => match serde_json::from_str::<Value>(&s) {
            Ok(parsed) if parsed.is_object() => parsed,
            _ => Value::String(s),
        },
        Value::Null => Value::Object(Map::new()),
        other => other,
    };
    let id = raw
        .id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(format!("call_{seq}")));
    OllamaToolCall {
        id,
        function: OllamaToolFunction {
            name: raw.function.name,
            arguments,
        },
    }
}

/// Stateful splitter for models that emit `<think>...</think>` inside
/// `message.content` instead of a dedicated `message.thinking` field.
#[derive(Debug, Default)]
pub(crate) struct ThinkTagParser {
    in_think: bool,
    pending: String,
}

const OPEN_TAG: &str = "<think>";
const CLOSE_TAG: &str = "</think>";

impl ThinkTagParser {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, chunk: &str) -> Vec<StreamDelta> {
        self.pending.push_str(chunk);
        let mut out = Vec::new();

        loop {
            let tag = if self.in_think { CLOSE_TAG } else { OPEN_TAG };
            if let Some(pos) = self.pending.find(tag) {
                if pos > 0
                    && let Some(seg) = self.pending.get(..pos)
                {
                    let seg = seg.to_string();
                    out.push(if self.in_think {
                        StreamDelta::Thinking(seg)
                    } else {
                        StreamDelta::Text(seg)
                    });
                }
                self.pending.drain(..pos + tag.len());
                self.in_think = !self.in_think;
                continue;
            }

            let hold = partial_tag_suffix_len(&self.pending, tag);
            let flush_len = self.pending.len().saturating_sub(hold);
            if flush_len > 0
                && let Some(seg) = self.pending.get(..flush_len)
            {
                let seg = seg.to_string();
                self.pending.drain(..flush_len);
                out.push(if self.in_think {
                    StreamDelta::Thinking(seg)
                } else {
                    StreamDelta::Text(seg)
                });
            }
            break;
        }

        out
    }

    pub(crate) fn finish(mut self) -> Option<StreamDelta> {
        if self.pending.is_empty() {
            return None;
        }
        let seg = std::mem::take(&mut self.pending);
        Some(if self.in_think {
            StreamDelta::Thinking(seg)
        } else {
            StreamDelta::Text(seg)
        })
    }
}

fn partial_tag_suffix_len(buf: &str, tag: &str) -> usize {
    let max_len = buf.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_len).rev() {
        if let Some(suffix) = buf.get(buf.len() - len..)
            && tag.starts_with(suffix)
        {
            return len;
        }
    }
    0
}

impl OllamaClient {
    pub(crate) fn new(base_url: String, bearer_token: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .context("Failed to build HTTP client for Ollama")?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            bearer_token,
        })
    }

    fn auth_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(tok) = &self.bearer_token {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .context("Invalid characters in bearer token header")?;
            headers.insert(AUTHORIZATION, val);
        }
        Ok(headers)
    }

    pub(crate) async fn list_models(&self) -> Result<Vec<OllamaTagModel>> {
        let url = format!("{}/api/tags", self.base_url);
        let resp = self
            .http
            .get(&url)
            .headers(self.auth_headers()?)
            .timeout(METADATA_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("Failed to connect to Ollama at {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Ollama /api/tags returned HTTP {status}: {body}"));
        }
        let parsed: TagsResponse = resp
            .json()
            .await
            .context("Failed to decode Ollama /api/tags response")?;
        Ok(parsed.models)
    }

    pub(crate) async fn show_model(&self, model: &str) -> Result<OllamaModelInfo> {
        let url = format!("{}/api/show", self.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .timeout(METADATA_TIMEOUT)
            .json(&json!({ "model": model }))
            .send()
            .await
            .with_context(|| format!("Failed to query Ollama /api/show for '{model}'"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Ollama /api/show for '{model}' returned HTTP {status}: {body}"
            ));
        }
        let val: Value = resp
            .json()
            .await
            .context("Failed to decode Ollama /api/show response")?;
        Ok(OllamaModelInfo::from_show_json(&val))
    }

    pub(crate) async fn chat_stream(
        &self,
        req: OllamaChatRequest<'_>,
        mut cancel_rx: watch::Receiver<bool>,
        mut on_delta: impl FnMut(StreamDelta),
    ) -> Result<OllamaTurnResult> {
        #[derive(Serialize)]
        struct OllamaWireOptions {
            num_ctx: u32,
            #[serde(skip_serializing_if = "Option::is_none")]
            temperature: Option<f32>,
        }
        #[derive(Serialize)]
        struct OllamaChatWireRequest<'a> {
            model: &'a str,
            messages: &'a [OllamaMessage],
            stream: bool,
            options: OllamaWireOptions,
            #[serde(skip_serializing_if = "<[Value]>::is_empty")]
            tools: &'a [Value],
            #[serde(skip_serializing_if = "Option::is_none")]
            think: Option<&'a Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            keep_alive: Option<&'a str>,
        }

        let url = format!("{}/api/chat", self.base_url);
        let wire_req = OllamaChatWireRequest {
            model: req.model,
            messages: req.messages,
            stream: true,
            options: OllamaWireOptions {
                num_ctx: req.num_ctx,
                temperature: req.temperature,
            },
            tools: req.tools,
            think: req.thinking.as_ref(),
            keep_alive: req.keep_alive,
        };

        if *cancel_rx.borrow() {
            return Ok(OllamaTurnResult {
                cancelled: true,
                ..Default::default()
            });
        }

        let headers = self.auth_headers()?;
        let send_fut = self.http.post(&url).headers(headers).json(&wire_req).send();

        let resp = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Ok(OllamaTurnResult {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                return Err(anyhow!("Ollama /api/chat cancelled"));
            }
            res = send_fut => res.with_context(|| format!("Failed to reach Ollama at {url}"))?,
        };

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Ollama /api/chat returned HTTP {status}: {body}"));
        }

        let mut result = OllamaTurnResult::default();
        if *cancel_rx.borrow() {
            result.cancelled = true;
            return Ok(result);
        }
        let mut cancel_open = true;
        let mut line_buf: Vec<u8> = Vec::new();
        let mut think_parser = ThinkTagParser::new();
        let mut stream = resp.bytes_stream();
        let mut tool_seq: usize = 0;

        loop {
            let maybe_chunk = tokio::select! {
                biased;
                changed = cancel_rx.changed(), if cancel_open => {
                    match changed {
                        Ok(()) if *cancel_rx.borrow() => {
                            result.cancelled = true;
                            break;
                        }
                        Ok(()) => continue,
                        Err(_) => {
                            if *cancel_rx.borrow() {
                                result.cancelled = true;
                                break;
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
            let chunk = chunk_res.context("Error reading Ollama /api/chat NDJSON stream")?;

            let mut slice = &chunk[..];
            while let Some((piece, rest)) = slice
                .iter()
                .position(|&b| b == b'\n')
                .and_then(|nl| Some((slice.get(..nl)?, slice.get(nl + 1..)?)))
            {
                if line_buf.len() + piece.len() > MAX_NDJSON_LINE_BYTES {
                    return Err(anyhow!(
                        "Ollama NDJSON line exceeded {MAX_NDJSON_LINE_BYTES} bytes"
                    ));
                }
                line_buf.extend_from_slice(piece);
                let line = String::from_utf8_lossy(&line_buf).trim().to_string();
                line_buf.clear();
                slice = rest;

                if !line.is_empty() {
                    process_chat_line(
                        &line,
                        &mut result,
                        &mut think_parser,
                        &mut tool_seq,
                        &mut on_delta,
                    )?;
                }
            }

            if !slice.is_empty() {
                if line_buf.len() + slice.len() > MAX_NDJSON_LINE_BYTES {
                    return Err(anyhow!(
                        "Ollama NDJSON line exceeded {MAX_NDJSON_LINE_BYTES} bytes"
                    ));
                }
                line_buf.extend_from_slice(slice);
            }
        }

        if !result.cancelled && !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).trim().to_string();
            if !line.is_empty() {
                process_chat_line(
                    &line,
                    &mut result,
                    &mut think_parser,
                    &mut tool_seq,
                    &mut on_delta,
                )?;
            }
        }

        if !result.cancelled
            && let Some(delta) = think_parser.finish()
        {
            apply_delta(&delta, &mut result);
            on_delta(delta);
        }

        Ok(result)
    }
}

fn push_bounded(dst: &mut String, chunk: &str, max_bytes: usize) {
    if dst.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes - dst.len();
    if chunk.len() <= remaining {
        dst.push_str(chunk);
        return;
    }
    let mut end = remaining;
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(prefix) = chunk.get(..end) {
        dst.push_str(prefix);
    }
}

fn apply_delta(delta: &StreamDelta, result: &mut OllamaTurnResult) {
    match delta {
        StreamDelta::Thinking(t) => {
            push_bounded(&mut result.thinking, t, MAX_ACCUMULATED_TEXT_BYTES);
        }
        StreamDelta::Text(t) => push_bounded(&mut result.content, t, MAX_ACCUMULATED_TEXT_BYTES),
    }
}

fn process_chat_line(
    line: &str,
    result: &mut OllamaTurnResult,
    think_parser: &mut ThinkTagParser,
    tool_seq: &mut usize,
    on_delta: &mut impl FnMut(StreamDelta),
) -> Result<()> {
    let chunk: ChatStreamChunk = serde_json::from_str(line)
        .with_context(|| format!("Failed to parse Ollama NDJSON chunk: {line}"))?;

    if let Some(err) = chunk.error {
        return Err(anyhow!("Ollama stream error: {err}"));
    }

    if let Some(msg) = chunk.message {
        if let Some(thinking) = msg.thinking
            && !thinking.is_empty()
        {
            let delta = StreamDelta::Thinking(thinking);
            apply_delta(&delta, result);
            on_delta(delta);
        }

        if !msg.content.is_empty() {
            for delta in think_parser.push(&msg.content) {
                apply_delta(&delta, result);
                on_delta(delta);
            }
        }

        for raw_tc in msg.tool_calls {
            *tool_seq += 1;
            result
                .tool_calls
                .push(normalize_raw_tool_call(raw_tc, *tool_seq));
        }
    }

    if chunk.done {
        result.done_reason = chunk.done_reason;
        if let Some(p) = chunk.prompt_eval_count {
            result.prompt_eval_count = p;
        }
        if let Some(e) = chunk.eval_count {
            result.eval_count = e;
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/provider_ollama_ollama.rs"]
mod tests;
