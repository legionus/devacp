// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared JSON-RPC wire structs and payload helpers reused by ACP v1 and v2 codecs.

use crate::acp::SUPPORTED_PROTOCOL_VERSIONS;
use crate::acp::elicitation::{parse_elicitation_request, sanitize_elicitation_id};
use crate::acp::types::{
    ACP_ERROR_QUOTA_EXCEEDED, AcpDiffContent, AvailableCommand, ConfigOptionValue,
    EmbeddedResourceContent, JSON_RPC_METHOD_NOT_FOUND, JsonRpcError, ModeInfo, ModelInfo,
    PermissionOption, PermissionOutcome, PermissionRequest, PermissionToolCall, PromptAnnotations,
    PromptBlock, QuotaExceededInfo, QuotaMeter, QuotaPool, QuotaSnapshot, RateLimitInfo,
    SessionConfigOption, SessionInitState, ToolCallLocation, find_select_config_option,
    parse_config_options, parse_json_u64,
};
use crate::acp::wire::DecodedIncoming;
use crate::mcp::tools::canonical_mcp_tool_name;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) fn to_value_unchecked<T: Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

pub(super) fn unsupported_protocol_version_error(version: u32) -> anyhow::Error {
    let supported = SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::anyhow!(
        "Unsupported ACP protocol version {version} negotiated by agent (supported: [{supported}])"
    )
}

pub(super) fn cap_bool(v: Option<&Value>) -> bool {
    v.and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn cap_present(v: Option<&Value>) -> bool {
    matches!(v, Some(val) if !val.is_null() && val.as_bool() != Some(false))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMcpHttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMcpServerHttp {
    #[serde(rename = "type")]
    pub transport_type: String,
    pub name: String,
    pub url: String,
    pub headers: Vec<WireMcpHttpHeader>,
}

pub(super) fn encode_mcp_http(
    name: String,
    url: String,
    headers: Vec<crate::acp::types::McpHttpHeader>,
) -> WireMcpServerHttp {
    WireMcpServerHttp {
        transport_type: "http".to_string(),
        name,
        url,
        headers: headers
            .into_iter()
            .map(
                |crate::acp::types::McpHttpHeader { name, value }| WireMcpHttpHeader {
                    name,
                    value,
                },
            )
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionIdParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionSetTitleParams {
    pub session_id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionCancelParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionSetModeParams {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionSetModelParams {
    pub session_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionSetConfigOptionParams {
    pub session_id: String,
    pub config_id: String,
    pub value: ConfigOptionValue,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireSessionModelsState {
    #[serde(default)]
    pub available_models: Vec<ModelInfo>,
    #[serde(default)]
    pub current_model_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireSessionModesState {
    #[serde(default)]
    pub current_mode_id: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<ModeInfo>,
}

fn resolve_modes_from_wire(
    modes: Option<WireSessionModesState>,
    config_options: &[SessionConfigOption],
) -> (String, Vec<ModeInfo>) {
    if let Some(m) = modes
        && !m.available_modes.is_empty()
    {
        return (
            m.current_mode_id.unwrap_or_else(|| "default".to_string()),
            m.available_modes,
        );
    }
    if let Some(opt) = find_select_config_option(config_options, "mode") {
        return (
            opt.current_value
                .as_ref()
                .and_then(ConfigOptionValue::as_str)
                .unwrap_or("default")
                .to_string(),
            opt.to_mode_infos(),
        );
    }
    ("default".to_string(), Vec::new())
}

fn resolve_models_from_wire(
    models: Option<WireSessionModelsState>,
    config_options: &[SessionConfigOption],
) -> (String, Vec<ModelInfo>) {
    if let Some(m) = models
        && !m.available_models.is_empty()
    {
        return (m.current_model_id.unwrap_or_default(), m.available_models);
    }
    if let Some(opt) = find_select_config_option(config_options, "model") {
        return (
            opt.current_value
                .as_ref()
                .and_then(ConfigOptionValue::as_str)
                .unwrap_or_default()
                .to_string(),
            opt.to_model_infos(),
        );
    }
    (String::new(), Vec::new())
}

pub(crate) fn normalize_session_init(
    session_id: String,
    modes: Option<WireSessionModesState>,
    models: Option<WireSessionModelsState>,
    config_options: Vec<SessionConfigOption>,
    available_commands: Vec<AvailableCommand>,
) -> SessionInitState {
    let (current_mode, available_modes) = resolve_modes_from_wire(modes, &config_options);
    let (current_model, available_models) = resolve_models_from_wire(models, &config_options);
    SessionInitState {
        session_id,
        current_mode,
        available_modes,
        current_model,
        available_models,
        config_options,
        available_commands,
    }
}

pub(super) fn decode_session_attach_result(
    method: &str,
    requested_session_id: &str,
    val: Value,
) -> Result<SessionInitState> {
    let resolved_id = val
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(requested_session_id)
        .to_string();
    let models: Option<WireSessionModelsState> = val
        .get("models")
        .cloned()
        .filter(|v| !v.is_null())
        .map(serde_json::from_value)
        .transpose()
        .with_context(|| format!("Failed to decode 'models' in '{method}'"))?;
    let modes: Option<WireSessionModesState> = val
        .get("modes")
        .cloned()
        .filter(|v| !v.is_null())
        .map(serde_json::from_value)
        .transpose()
        .with_context(|| format!("Failed to decode 'modes' in '{method}'"))?;
    let config_options = val
        .get("configOptions")
        .map(|v| parse_config_options(v, method))
        .unwrap_or_default();
    let available_commands = val
        .get("availableCommands")
        .and_then(|v| serde_json::from_value::<Vec<AvailableCommand>>(v.clone()).ok())
        .unwrap_or_default();
    Ok(normalize_session_init(
        resolved_id,
        modes,
        models,
        config_options,
        available_commands,
    ))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WirePromptAnnotations {
    #[serde(skip_serializing_if = "Option::is_none")]
    audience: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

impl From<PromptAnnotations> for WirePromptAnnotations {
    fn from(a: PromptAnnotations) -> Self {
        Self {
            audience: a.audience,
            priority: a.priority,
            last_modified: a.last_modified,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(super) enum WireEmbeddedResource {
    Text {
        uri: String,
        #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        text: String,
    },
    Blob {
        uri: String,
        #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        blob: String,
    },
}

impl From<EmbeddedResourceContent> for WireEmbeddedResource {
    fn from(r: EmbeddedResourceContent) -> Self {
        match r {
            EmbeddedResourceContent::Text {
                uri,
                mime_type,
                text,
            } => Self::Text {
                uri,
                mime_type,
                text,
            },
            EmbeddedResourceContent::Blob {
                uri,
                mime_type,
                blob,
            } => Self::Blob {
                uri,
                mime_type,
                blob,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum WirePromptContentBlock {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        annotations: Option<WirePromptAnnotations>,
    },
    ResourceLink {
        name: String,
        uri: String,
        #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        annotations: Option<WirePromptAnnotations>,
    },
    #[serde(rename = "resource")]
    EmbeddedResource {
        resource: WireEmbeddedResource,
        #[serde(skip_serializing_if = "Option::is_none")]
        annotations: Option<WirePromptAnnotations>,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        annotations: Option<WirePromptAnnotations>,
    },
    Audio {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        annotations: Option<WirePromptAnnotations>,
    },
}

pub(super) fn encode_prompt_block(block: PromptBlock) -> WirePromptContentBlock {
    match block {
        PromptBlock::Text { text, annotations } => WirePromptContentBlock::Text {
            text,
            annotations: annotations.map(Into::into),
        },
        PromptBlock::ResourceLink {
            name,
            uri,
            mime_type,
            title,
            description,
            size,
            annotations,
        } => WirePromptContentBlock::ResourceLink {
            name,
            uri,
            mime_type,
            title,
            description,
            size,
            annotations: annotations.map(Into::into),
        },
        PromptBlock::EmbeddedResource {
            resource,
            annotations,
        } => WirePromptContentBlock::EmbeddedResource {
            resource: resource.into(),
            annotations: annotations.map(Into::into),
        },
        PromptBlock::Image {
            data,
            mime_type,
            uri,
            annotations,
        } => WirePromptContentBlock::Image {
            data,
            mime_type,
            uri,
            annotations: annotations.map(Into::into),
        },
        PromptBlock::Audio {
            data,
            mime_type,
            annotations,
        } => WirePromptContentBlock::Audio {
            data,
            mime_type,
            annotations: annotations.map(Into::into),
        },
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WirePermissionToolCall {
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub locations: Option<Value>,
    #[serde(default)]
    pub content: Option<Value>,
}

impl WirePermissionToolCall {
    pub(super) fn into_domain(self) -> PermissionToolCall {
        let locations = extract_tool_locations(self.locations.as_ref());
        let (text_content, diffs, _) = extract_tool_content(self.content.as_ref());
        PermissionToolCall {
            tool_call_id: self.tool_call_id,
            title: self.title,
            kind: self.kind,
            status: self.status,
            raw_input: self.raw_input,
            locations,
            text_content,
            diffs,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionRequestParams {
    #[serde(default)]
    pub session_id: Option<String>,
    pub tool_call: WirePermissionToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

pub(super) fn decode_incoming_request(id: Value, method: String, params: Value) -> DecodedIncoming {
    match method.as_str() {
        "session/request_permission" => {
            match serde_json::from_value::<PermissionRequestParams>(params) {
                Ok(parsed) => DecodedIncoming::PermissionRequest {
                    rpc_id: id,
                    req: PermissionRequest {
                        session_id: parsed.session_id,
                        tool_call: parsed.tool_call.into_domain(),
                        options: parsed.options,
                    },
                },
                Err(e) => DecodedIncoming::InvalidIncomingRequest {
                    rpc_id: id,
                    code: -32602,
                    message: format!("Invalid permission params: {e}"),
                },
            }
        }
        "elicitation/create" => match parse_elicitation_request(params) {
            Ok(req) => DecodedIncoming::ElicitationRequest { rpc_id: id, req },
            Err(e) => DecodedIncoming::InvalidIncomingRequest {
                rpc_id: id,
                code: -32602,
                message: format!("Invalid elicitation params: {e}"),
            },
        },
        _ => DecodedIncoming::InvalidIncomingRequest {
            rpc_id: id,
            code: JSON_RPC_METHOD_NOT_FOUND,
            message: format!("Method not implemented by devacp client: {method}"),
        },
    }
}

pub(super) fn decode_elicitation_complete(params: &Value) -> Option<String> {
    let raw = params.get("elicitationId").and_then(Value::as_str)?;
    let clean = sanitize_elicitation_id(raw);
    (!clean.is_empty()).then_some(clean)
}

pub(super) fn encode_permission_outcome(outcome: &PermissionOutcome) -> Value {
    match outcome {
        PermissionOutcome::Selected(option_id) => serde_json::json!({
            "outcome": {
                "outcome": "selected",
                "optionId": option_id
            }
        }),
        PermissionOutcome::Cancelled => serde_json::json!({
            "outcome": {
                "outcome": "cancelled"
            }
        }),
    }
}

pub(super) fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

pub(super) fn parse_json_rpc_error_value(err: &Value) -> crate::acp::types::JsonRpcError {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Unknown error")
        .to_string();
    let data = err.get("data").cloned().filter(|v| !v.is_null());
    crate::acp::types::JsonRpcError {
        code,
        message,
        data,
    }
}

pub(super) fn extract_tool_meta_name(update: &Value) -> Option<&str> {
    [
        update.get("name"),
        update.pointer("/_meta/toolName"),
        update.pointer("/_meta/tool_name"),
        update.pointer("/_meta/claudeCode/toolName"),
        update.pointer("/_meta/mcp/toolName"),
        update.pointer("/_meta/mcp/name"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|s| !s.is_empty())
}

pub(super) fn resolve_tool_call_title(update: &Value) -> Option<String> {
    if let Some(canonical) = extract_tool_meta_name(update).and_then(canonical_mcp_tool_name) {
        return Some(canonical.to_string());
    }
    str_field(update, "title").map(|t| canonical_mcp_tool_name(&t).map_or(t, str::to_string))
}

pub(super) fn extract_content_block_text(content: &Value) -> String {
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    let clean_non_empty = |v: Option<&Value>| -> Option<String> {
        v.and_then(Value::as_str)
            .map(crate::sanitize::sanitize_single_line)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    match content.get("type").and_then(Value::as_str) {
        Some(ty @ ("image" | "audio")) => match clean_non_empty(content.get("mimeType")) {
            Some(mime) => format!("[{ty}: {mime}]"),
            None => format!("[{ty}]"),
        },
        Some("resource") => {
            let detail = clean_non_empty(content.pointer("/resource/uri"))
                .or_else(|| clean_non_empty(content.pointer("/resource/mimeType")))
                .or_else(|| clean_non_empty(content.get("uri")));
            match detail {
                Some(d) => format!("[resource: {d}]"),
                None => "[resource]".to_string(),
            }
        }
        Some("resource_link") => {
            let detail = clean_non_empty(content.get("name"))
                .or_else(|| clean_non_empty(content.get("uri")))
                .or_else(|| clean_non_empty(content.get("mimeType")));
            match detail {
                Some(d) => format!("[resource_link: {d}]"),
                None => "[resource_link]".to_string(),
            }
        }
        _ => String::new(),
    }
}

pub(super) fn extract_content_blocks_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(extract_content_block_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(""),
        Value::Object(_) => extract_content_block_text(val),
        _ => String::new(),
    }
}

pub(super) fn extract_chunk_text(update: &Value) -> String {
    let Some(content) = update.get("content") else {
        return String::new();
    };
    extract_content_block_text(content)
}

pub(super) fn extract_tool_locations(locations: Option<&Value>) -> Vec<ToolCallLocation> {
    let Some(arr) = locations.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let path = item
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            let line = item.get("line").and_then(parse_json_u64);
            Some(ToolCallLocation { path, line })
        })
        .collect()
}

pub(super) fn push_unique_mime(mime_types: &mut Vec<String>, raw: Option<&str>) {
    if let Some(m) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let owned = m.to_string();
        if !mime_types.contains(&owned) {
            mime_types.push(owned);
        }
    }
}

pub(super) fn extract_tool_content(
    content: Option<&Value>,
) -> (Option<String>, Vec<AcpDiffContent>, Vec<String>) {
    let Some(arr) = content.and_then(Value::as_array) else {
        return (None, Vec::new(), Vec::new());
    };
    let mut parts = Vec::new();
    let mut diffs = Vec::new();
    let mut mime_types = Vec::new();

    for item in arr {
        let item_type = item.get("type").and_then(Value::as_str);
        if item_type == Some("diff") {
            let path = str_field(item, "path").unwrap_or_else(|| "file".to_string());
            let old_text = str_field(item, "oldText");
            let new_text = str_field(item, "newText").unwrap_or_default();
            diffs.push(AcpDiffContent {
                path: path.clone(),
                old_text,
                new_text,
            });
            parts.push(format!("[diff: {path}]"));
            continue;
        }

        if item_type == Some("terminal") {
            let clean_id = str_field(item, "terminalId")
                .map(|s| crate::sanitize::sanitize_single_line(&s))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            match clean_id {
                Some(tid) => parts.push(format!("[terminal: {tid}]")),
                None => parts.push("[terminal]".to_string()),
            }
            continue;
        }

        push_unique_mime(
            &mut mime_types,
            item.get("mimeType")
                .or_else(|| item.get("content").and_then(|c| c.get("mimeType")))
                .or_else(|| item.get("resource").and_then(|r| r.get("mimeType")))
                .and_then(Value::as_str),
        );

        if let Some(text) = item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))
            .or_else(|| {
                item.get("resource")
                    .and_then(|r| r.get("text"))
                    .and_then(Value::as_str)
            })
        {
            parts.push(text.to_string());
        } else if let Some(ty) = item_type
            && matches!(ty, "image" | "audio" | "resource" | "resource_link")
        {
            let mime_note = item
                .get("mimeType")
                .or_else(|| item.get("resource").and_then(|r| r.get("mimeType")))
                .and_then(Value::as_str)
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            parts.push(format!("[{ty}{mime_note}]"));
        }
    }

    let text = (!parts.is_empty()).then(|| parts.join("\n"));
    (text, diffs, mime_types)
}

pub(super) fn parse_usage_cost(raw: Option<&Value>) -> Option<crate::acp::types::UsageCost> {
    let obj = raw?.as_object()?;
    let amount = obj.get("amount").and_then(Value::as_f64)?;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let currency = obj
        .get("currency")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("USD")
        .to_string();
    Some(crate::acp::types::UsageCost { amount, currency })
}

pub(crate) const MAX_QUOTA_POOLS: usize = 32;
pub(crate) const MAX_QUOTA_METERS_PER_POOL: usize = 16;
pub(crate) const MAX_RATE_LIMIT_ENTRIES: usize = 16;
const MAX_QUOTA_FIELD_CHARS: usize = 128;

fn clean_quota_str(raw: Option<&str>) -> Option<String> {
    let clean = crate::sanitize::sanitize_single_line(raw?);
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| crate::util::truncate_chars(trimmed, MAX_QUOTA_FIELD_CHARS))
}

fn parse_non_neg_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?.as_f64()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn parse_resets_at(val: Option<&Value>) -> Option<String> {
    let val = val?;
    match val {
        Value::String(s) => clean_quota_str(Some(s)),
        Value::Number(_) => {
            let secs = if let Some(u) = val.as_u64() {
                u
            } else {
                let f = val.as_f64()?;
                if !f.is_finite() || f < 0.0 || f > 1e15 {
                    return None;
                }
                f.trunc() as u64
            };
            let epoch_secs = if secs >= 10_000_000_000 {
                secs / 1_000
            } else {
                secs
            };
            Some(format!(
                "{} UTC",
                crate::util::format_unix_datetime(epoch_secs)
            ))
        }
        _ => None,
    }
}

fn format_window_seconds(secs: u64) -> String {
    if secs == 0 {
        return "0s".to_string();
    }
    if secs % 86_400 == 0 {
        format!("{}d", secs / 86_400)
    } else if secs % 3_600 == 0 {
        format!("{}h", secs / 3_600)
    } else if secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

fn parse_quota_meter(val: &Value, idx: usize) -> Option<QuotaMeter> {
    let obj = val.as_object()?;
    let id = clean_quota_str(
        obj.get("meterId")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str),
    )
    .unwrap_or_else(|| format!("meter-{}", idx + 1));
    let label = clean_quota_str(
        obj.get("label")
            .or_else(|| obj.get("name"))
            .or_else(|| obj.get("title"))
            .and_then(Value::as_str),
    )
    .unwrap_or_else(|| id.clone());
    let used_percent = parse_non_neg_f64(obj.get("usedPercent"))
        .map(|p| p.clamp(0.0, 100.0))
        .or_else(|| {
            parse_non_neg_f64(obj.get("remainingPercent"))
                .filter(|r| *r <= 100.0)
                .map(|r| (100.0 - r).clamp(0.0, 100.0))
        })
        .or_else(|| {
            parse_non_neg_f64(obj.get("utilization"))
                .filter(|u| *u <= 1.0)
                .map(|u| (u * 100.0).clamp(0.0, 100.0))
        });
    let used = parse_non_neg_f64(obj.get("used").or_else(|| obj.get("spent")));
    let limit = parse_non_neg_f64(
        obj.get("limit")
            .or_else(|| obj.get("cap"))
            .or_else(|| obj.get("spendCap"))
            .or_else(|| obj.get("max")),
    );
    let remaining = parse_non_neg_f64(obj.get("remaining").or_else(|| obj.get("balance")));
    let unit = clean_quota_str(obj.get("unit").and_then(Value::as_str));
    let currency = clean_quota_str(obj.get("currency").and_then(Value::as_str));
    let window = clean_quota_str(obj.get("window").and_then(Value::as_str)).or_else(|| {
        obj.get("windowSeconds")
            .and_then(parse_json_u64)
            .map(format_window_seconds)
    });
    let resets_at = parse_resets_at(obj.get("resetsAt").or_else(|| obj.get("resets_at")));
    let status = clean_quota_str(obj.get("status").and_then(Value::as_str));

    Some(QuotaMeter {
        id,
        label,
        used_percent,
        used,
        limit,
        remaining,
        unit,
        currency,
        window,
        resets_at,
        status,
    })
}

pub(super) fn parse_quota_snapshot(raw: &Value) -> QuotaSnapshot {
    let Some(arr) = raw
        .get("pools")
        .and_then(Value::as_array)
        .or_else(|| raw.as_array())
    else {
        return QuotaSnapshot::default();
    };
    let pools = arr
        .iter()
        .take(MAX_QUOTA_POOLS)
        .enumerate()
        .filter_map(|(i, val)| {
            let obj = val.as_object()?;
            let id = clean_quota_str(
                obj.get("poolId")
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str),
            )
            .unwrap_or_else(|| format!("pool-{}", i + 1));
            let label = clean_quota_str(
                obj.get("label")
                    .or_else(|| obj.get("name"))
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str),
            )
            .unwrap_or_else(|| id.clone());
            let meters = obj
                .get("meters")
                .and_then(Value::as_array)
                .map(|m_arr| {
                    m_arr
                        .iter()
                        .take(MAX_QUOTA_METERS_PER_POOL)
                        .enumerate()
                        .filter_map(|(mi, mv)| parse_quota_meter(mv, mi))
                        .collect()
                })
                .unwrap_or_default();
            Some(QuotaPool { id, label, meters })
        })
        .collect();
    QuotaSnapshot { pools }
}

pub(super) fn encode_quota_status() -> (&'static str, Value) {
    ("quota/status", json!({}))
}

pub(super) fn decode_quota_status(val: Value) -> Result<QuotaSnapshot> {
    if val.is_null() {
        return Ok(QuotaSnapshot::default());
    }
    if val.is_object() || val.is_array() {
        return Ok(parse_quota_snapshot(&val));
    }
    Err(anyhow!(
        "Invalid quota/status response (expected object, array, or null)"
    ))
}

fn parse_one_rate_limit(
    obj: &serde_json::Map<String, Value>,
    allow_loose: bool,
) -> Option<RateLimitInfo> {
    const SPECIFIC_KEYS: &[&str] = &[
        "utilization",
        "usedPercent",
        "rateLimitType",
        "rate_limit_type",
        "overageStatus",
        "isUsingOverage",
    ];
    const LOOSE_KEYS: &[&str] = &["status", "resetsAt", "resets_at"];
    let has_match = SPECIFIC_KEYS.iter().any(|k| obj.contains_key(*k))
        || (allow_loose && LOOSE_KEYS.iter().any(|k| obj.contains_key(*k)));
    if !has_match {
        return None;
    }
    let kind = clean_quota_str(
        obj.get("rateLimitType")
            .or_else(|| obj.get("rate_limit_type"))
            .or_else(|| obj.get("id"))
            .or_else(|| obj.get("type"))
            .and_then(Value::as_str),
    )
    .unwrap_or_else(|| "rate_limit".to_string());
    let status = clean_quota_str(obj.get("status").and_then(Value::as_str));
    let utilization = parse_non_neg_f64(obj.get("utilization"))
        .and_then(|u| {
            if u <= 1.0 {
                Some(u)
            } else if u <= 100.0 {
                Some(u / 100.0)
            } else {
                None
            }
        })
        .or_else(|| {
            parse_non_neg_f64(obj.get("usedPercent"))
                .filter(|p| *p <= 100.0)
                .map(|p| p / 100.0)
        });
    let resets_at = parse_resets_at(obj.get("resetsAt").or_else(|| obj.get("resets_at")));
    let using_overage = obj
        .get("isUsingOverage")
        .or_else(|| obj.get("is_using_overage"))
        .and_then(Value::as_bool);
    let overage_status = clean_quota_str(
        obj.get("overageStatus")
            .or_else(|| obj.get("overage_status"))
            .and_then(Value::as_str),
    );
    Some(RateLimitInfo {
        kind,
        status,
        utilization,
        resets_at,
        using_overage,
        overage_status,
    })
}

pub(crate) fn upsert_rate_limit(out: &mut Vec<RateLimitInfo>, entry: RateLimitInfo) {
    if let Some(existing) = out.iter_mut().find(|e| e.kind == entry.kind) {
        *existing = entry;
    } else if out.len() < MAX_RATE_LIMIT_ENTRIES {
        out.push(entry);
    }
}

fn collect_rate_limits_value(val: &Value, out: &mut Vec<RateLimitInfo>, allow_status_only: bool) {
    match val {
        Value::Object(obj) => {
            if let Some(entry) = parse_one_rate_limit(obj, allow_status_only) {
                upsert_rate_limit(out, entry);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter().take(MAX_RATE_LIMIT_ENTRIES) {
                if let Some(obj) = item.as_object()
                    && let Some(entry) = parse_one_rate_limit(obj, allow_status_only)
                {
                    upsert_rate_limit(out, entry);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn parse_rate_limits_from_value(raw: &Value) -> Vec<RateLimitInfo> {
    let mut out = Vec::new();
    collect_rate_limits_value(raw, &mut out, false);
    if let Some(obj) = raw.as_object() {
        for key in ["rate_limit_info", "rateLimitInfo", "limits"] {
            if let Some(nested) = obj.get(key) {
                collect_rate_limits_value(nested, &mut out, true);
            }
        }
        if let Some(meta) = obj.get("_meta").and_then(Value::as_object) {
            for key in [
                "_claude/rateLimit",
                "rateLimit",
                "rate_limit",
                "rateLimits",
                "_claude/rateLimits",
            ] {
                if let Some(nested) = meta.get(key) {
                    collect_rate_limits_value(nested, &mut out, true);
                }
            }
        }
    }
    out
}

pub(crate) fn extract_quota_from_rpc_error(
    err: &JsonRpcError,
) -> (Option<QuotaExceededInfo>, Vec<RateLimitInfo>) {
    let data = err.data.as_ref();
    let limits = data.map(parse_rate_limits_from_value).unwrap_or_default();
    let data_obj = data.and_then(Value::as_object);
    let error_kind = data_obj
        .and_then(|o| o.get("errorKind").or_else(|| o.get("error_kind")))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let is_rate_limit_kind = matches!(
        error_kind.as_deref(),
        Some("rate_limit" | "quota_exceeded" | "usage_limit")
    );
    let has_rate_limit_type = data_obj.is_some_and(|o| {
        o.get("rateLimitType")
            .or_else(|| o.get("rate_limit_type"))
            .is_some_and(|v| !v.is_null())
    });

    if err.code != ACP_ERROR_QUOTA_EXCEEDED && !is_rate_limit_kind && !has_rate_limit_type {
        return (None, limits);
    }

    let pool_id = data_obj.and_then(|o| {
        clean_quota_str(
            o.get("poolId")
                .or_else(|| o.get("pool_id"))
                .and_then(Value::as_str),
        )
    });
    let meter_id = data_obj.and_then(|o| {
        clean_quota_str(
            o.get("meterId")
                .or_else(|| o.get("meter_id"))
                .or_else(|| o.get("rateLimitType"))
                .or_else(|| o.get("rate_limit_type"))
                .and_then(Value::as_str),
        )
    });
    let resets_at =
        data_obj.and_then(|o| parse_resets_at(o.get("resetsAt").or_else(|| o.get("resets_at"))));
    let message =
        clean_quota_str(Some(&err.message)).unwrap_or_else(|| "Quota exceeded".to_string());

    (
        Some(QuotaExceededInfo {
            message,
            pool_id,
            meter_id,
            resets_at,
        }),
        limits,
    )
}
