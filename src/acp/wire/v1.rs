// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::AcpVersion;
use crate::acp::rpc::IncomingRpc;
use crate::acp::types::{
    AcpDiffContent, AgentCapabilities, AgentInfo, AuthMethod, AvailableCommand, ConfigOptionValue,
    EmbeddedResourceContent, InitializeResult, JSON_RPC_METHOD_NOT_FOUND, McpCapabilities,
    McpHttpHeader, McpServerSpec, ModeInfo, ModelInfo, PermissionOption, PermissionOutcome,
    PermissionRequest, PermissionToolCall, PlanEntry, PromptAnnotations, PromptBlock,
    PromptCapabilities, PromptUsage, SessionCapabilities, SessionConfigOption, SessionInitState,
    SessionUpdate, SetSessionConfigOptionResult, ToolCallLocation, TurnOutcome, UsageCost,
    deserialize_config_options, find_select_config_option, parse_config_options, parse_json_u64,
};
use crate::acp::wire::DecodedIncoming;
use crate::mcp::tools::canonical_mcp_tool_name;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// ACP wire protocol versions supported by this client.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[AcpVersion::V1.as_u32()];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub client_capabilities: ClientCapabilities,
    pub client_info: ClientInfo,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    pub fs: FsCapabilities,
    pub terminal: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireInitializeResult {
    protocol_version: u32,
    #[serde(default)]
    agent_info: Option<AgentInfo>,
    #[serde(default)]
    agent_capabilities: Value,
    #[serde(default)]
    auth_methods: Vec<AuthMethod>,
}

fn cap_bool(v: Option<&Value>) -> bool {
    v.and_then(Value::as_bool).unwrap_or(false)
}

fn cap_present(v: Option<&Value>) -> bool {
    matches!(v, Some(val) if !val.is_null() && val.as_bool() != Some(false))
}

pub fn parse_agent_capabilities(raw: &Value) -> AgentCapabilities {
    let mcp = raw.get("mcpCapabilities");
    let prompt = raw.get("promptCapabilities");
    let session = raw.get("sessionCapabilities");
    AgentCapabilities {
        load_session: cap_bool(raw.get("loadSession")),
        mcp: McpCapabilities {
            http: cap_bool(mcp.and_then(|m| m.get("http"))),
            sse: cap_bool(mcp.and_then(|m| m.get("sse"))),
        },
        prompt: PromptCapabilities {
            image: cap_bool(prompt.and_then(|p| p.get("image"))),
            audio: cap_bool(prompt.and_then(|p| p.get("audio"))),
            embedded_context: cap_bool(prompt.and_then(|p| p.get("embeddedContext"))),
        },
        session: SessionCapabilities {
            list: cap_present(session.and_then(|s| s.get("list"))),
            fork: cap_present(session.and_then(|s| s.get("fork"))),
            resume: cap_present(session.and_then(|s| s.get("resume"))),
            close: cap_present(session.and_then(|s| s.get("close"))),
            delete: cap_present(session.and_then(|s| s.get("delete"))),
            title: cap_present(session.and_then(|s| s.get("title"))),
        },
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WireMcpServerStdio {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// ACP requires `env` as an array of `{name, value}` objects.
    pub env: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WireMcpHttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WireMcpServerHttp {
    #[serde(rename = "type")]
    pub transport_type: String,
    pub name: String,
    pub url: String,
    pub headers: Vec<WireMcpHttpHeader>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum WireMcpServerConfig {
    Stdio(WireMcpServerStdio),
    Http(WireMcpServerHttp),
}

pub fn encode_mcp_server(spec: McpServerSpec) -> WireMcpServerConfig {
    match spec {
        McpServerSpec::Stdio {
            name,
            command,
            args,
        } => WireMcpServerConfig::Stdio(WireMcpServerStdio {
            name,
            command,
            args,
            env: Vec::new(),
        }),
        McpServerSpec::Http {
            name,
            url,
            headers,
        } => WireMcpServerConfig::Http(WireMcpServerHttp {
            transport_type: "http".to_string(),
            name,
            url,
            headers: headers
                .into_iter()
                .map(|McpHttpHeader { name, value }| WireMcpHttpHeader { name, value })
                .collect(),
        }),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateParams {
    pub method_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNewParams {
    pub cwd: String,
    pub mcp_servers: Vec<WireMcpServerConfig>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionAttachParams {
    session_id: String,
    cwd: String,
    mcp_servers: Vec<WireMcpServerConfig>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIdParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSetTitleParams {
    session_id: String,
    title: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireSessionModelsState {
    #[serde(default)]
    pub available_models: Vec<ModelInfo>,
    #[serde(default)]
    pub current_model_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireSessionModesState {
    #[serde(default)]
    pub current_mode_id: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<ModeInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSessionNewResult {
    session_id: String,
    #[serde(default)]
    models: Option<WireSessionModelsState>,
    #[serde(default)]
    modes: Option<WireSessionModesState>,
    #[serde(default, deserialize_with = "deserialize_config_options")]
    config_options: Vec<SessionConfigOption>,
    #[serde(default)]
    available_commands: Vec<AvailableCommand>,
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
        return (
            m.current_model_id.unwrap_or_default(),
            m.available_models,
        );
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

pub fn normalize_session_init(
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WirePromptAnnotations {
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
enum WireEmbeddedResource {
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
enum WirePromptContentBlock {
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

fn encode_prompt_block(block: PromptBlock) -> WirePromptContentBlock {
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionPromptParams {
    session_id: String,
    prompt: Vec<WirePromptContentBlock>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSessionPromptResult {
    stop_reason: String,
    #[serde(default)]
    usage: Option<PromptUsage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCancelParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetModeParams {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetModelParams {
    pub session_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetConfigOptionParams {
    pub session_id: String,
    pub config_id: String,
    pub value: ConfigOptionValue,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePermissionToolCall {
    #[serde(default)]
    tool_call_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    raw_input: Option<Value>,
    #[serde(default)]
    locations: Option<Value>,
    #[serde(default)]
    content: Option<Value>,
}

impl WirePermissionToolCall {
    fn into_domain(self) -> PermissionToolCall {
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
struct PermissionRequestParams {
    #[serde(default)]
    pub session_id: Option<String>,
    pub tool_call: WirePermissionToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

fn to_value_unchecked<T: Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

pub fn encode_initialize() -> (&'static str, Value) {
    let params = InitializeParams {
        protocol_version: AcpVersion::V1.as_u32(),
        client_capabilities: ClientCapabilities {
            fs: FsCapabilities {
                read_text_file: false,
                write_text_file: false,
            },
            terminal: false,
        },
        client_info: ClientInfo {
            name: "devacp".to_string(),
            title: Some("devacp".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
    };
    ("initialize", to_value_unchecked(params))
}

pub fn decode_initialize(val: Value) -> Result<(AcpVersion, InitializeResult)> {
    let wire: WireInitializeResult =
        serde_json::from_value(val).context("Failed to decode response for 'initialize'")?;
    let Some(version) = AcpVersion::from_u32(wire.protocol_version) else {
        let supported = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "Unsupported ACP protocol version {} negotiated by agent (supported: [{}])",
            wire.protocol_version,
            supported
        );
    };
    let capabilities = parse_agent_capabilities(&wire.agent_capabilities);
    Ok((
        version,
        InitializeResult {
            protocol_version: wire.protocol_version,
            agent_info: wire.agent_info,
            agent_capabilities: capabilities,
            auth_methods: wire.auth_methods,
        },
    ))
}

pub fn encode_authenticate(method_id: String) -> (&'static str, Value) {
    ("authenticate", to_value_unchecked(AuthenticateParams { method_id }))
}

pub fn encode_session_new(cwd: String, mcp_servers: Vec<McpServerSpec>) -> (&'static str, Value) {
    let params = SessionNewParams {
        cwd,
        mcp_servers: mcp_servers.into_iter().map(encode_mcp_server).collect(),
    };
    ("session/new", to_value_unchecked(params))
}

pub fn decode_session_new(val: Value) -> Result<SessionInitState> {
    let wire: WireSessionNewResult =
        serde_json::from_value(val).context("Failed to decode response for 'session/new'")?;
    Ok(normalize_session_init(
        wire.session_id,
        wire.modes,
        wire.models,
        wire.config_options,
        wire.available_commands,
    ))
}

fn encode_session_attach(
    method: &'static str,
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    let params = SessionAttachParams {
        session_id,
        cwd,
        mcp_servers: mcp_servers.into_iter().map(encode_mcp_server).collect(),
    };
    (method, to_value_unchecked(params))
}

fn decode_session_attach_result(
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

pub fn encode_session_load(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    encode_session_attach("session/load", session_id, cwd, mcp_servers)
}

pub fn decode_session_load(requested_session_id: &str, val: Value) -> Result<SessionInitState> {
    decode_session_attach_result("session/load", requested_session_id, val)
}

pub fn encode_session_resume(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    encode_session_attach("session/resume", session_id, cwd, mcp_servers)
}

pub fn decode_session_resume(requested_session_id: &str, val: Value) -> Result<SessionInitState> {
    decode_session_attach_result("session/resume", requested_session_id, val)
}

pub fn encode_session_delete(session_id: String) -> (&'static str, Value) {
    (
        "session/delete",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

pub fn encode_session_close(session_id: String) -> (&'static str, Value) {
    (
        "session/close",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

pub fn encode_session_set_title(session_id: String, title: String) -> (&'static str, Value) {
    (
        "session/set_title",
        to_value_unchecked(SessionSetTitleParams { session_id, title }),
    )
}

pub fn encode_prompt(session_id: String, prompt: Vec<PromptBlock>) -> (&'static str, Value) {
    let params = SessionPromptParams {
        session_id,
        prompt: prompt.into_iter().map(encode_prompt_block).collect(),
    };
    ("session/prompt", to_value_unchecked(params))
}

pub fn decode_prompt_result(val: Value) -> Result<TurnOutcome> {
    let wire: WireSessionPromptResult =
        serde_json::from_value(val).context("Failed to decode response for 'session/prompt'")?;
    Ok(TurnOutcome {
        stop_reason: wire.stop_reason,
        usage: wire.usage,
    })
}

pub fn encode_cancel(session_id: String) -> (&'static str, Value) {
    (
        "session/cancel",
        to_value_unchecked(SessionCancelParams { session_id }),
    )
}

pub fn encode_set_mode(session_id: String, mode_id: String) -> (&'static str, Value) {
    (
        "session/set_mode",
        to_value_unchecked(SessionSetModeParams {
            session_id,
            mode_id,
        }),
    )
}

pub fn encode_set_model(session_id: String, model_id: String) -> (&'static str, Value) {
    (
        "session/set_model",
        to_value_unchecked(SessionSetModelParams {
            session_id,
            model_id,
        }),
    )
}

pub fn encode_set_config_option(
    session_id: String,
    config_id: String,
    value: ConfigOptionValue,
) -> (&'static str, Value) {
    (
        "session/set_config_option",
        to_value_unchecked(SessionSetConfigOptionParams {
            session_id,
            config_id,
            value,
        }),
    )
}

pub fn decode_set_config_option(val: Value) -> Result<SetSessionConfigOptionResult> {
    if val.is_null() {
        return Ok(SetSessionConfigOptionResult::default());
    }
    serde_json::from_value(val).context("Failed to decode response for 'session/set_config_option'")
}

pub fn encode_permission_outcome(outcome: &PermissionOutcome) -> Value {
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

pub fn decode_incoming(rpc: IncomingRpc) -> DecodedIncoming {
    match rpc {
        IncomingRpc::Request { id, method, params } => {
            if method == "session/request_permission" {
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
            } else {
                DecodedIncoming::InvalidIncomingRequest {
                    rpc_id: id,
                    code: JSON_RPC_METHOD_NOT_FOUND,
                    message: format!("Method not implemented by devacp client: {method}"),
                }
            }
        }
        IncomingRpc::Notification { method, params } => {
            if method == "session/update" {
                let session_id = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let update_val = params
                    .get("update")
                    .or_else(|| params.get("sessionUpdate").map(|_| &params));
                if let Some(update_val) = update_val {
                    let parsed = parse_session_update(update_val);
                    if matches!(parsed, SessionUpdate::UsageUpdate { .. }) {
                        tracing::debug!(
                            "ACP usage_update (session={:?}): {}",
                            session_id,
                            update_val
                        );
                    } else if matches!(parsed, SessionUpdate::Unknown) {
                        tracing::debug!(
                            "ACP unknown session/update (session={:?}): {:?}",
                            session_id,
                            update_val.get("sessionUpdate")
                        );
                    }
                    return DecodedIncoming::SessionUpdate {
                        session_id,
                        update: parsed,
                    };
                }
            } else {
                tracing::debug!("ACP notification '{}': {}", method, params);
            }
            DecodedIncoming::Ignored
        }
    }
}

pub fn parse_session_update(update: &Value) -> SessionUpdate {
    let kind = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    match kind {
        "agent_message_chunk" => {
            let text = extract_chunk_text(update);
            SessionUpdate::AgentMessageChunk(text)
        }
        "agent_thought_chunk" => {
            let text = extract_chunk_text(update);
            SessionUpdate::AgentThoughtChunk(text)
        }
        "user_message_chunk" => SessionUpdate::UserMessageChunk,
        "tool_call" => {
            let (text_content, diffs, mime_types) = extract_tool_content(update.get("content"));
            SessionUpdate::ToolCall {
                tool_call_id: str_field(update, "toolCallId").unwrap_or_default(),
                title: resolve_tool_call_title(update).unwrap_or_else(|| "tool".to_string()),
                kind: str_field(update, "kind"),
                status: str_field(update, "status"),
                raw_input: update.get("rawInput").cloned(),
                raw_output: update.get("rawOutput").cloned(),
                text_content,
                locations: extract_tool_locations(update.get("locations")),
                diffs,
                mime_types,
            }
        }
        "tool_call_update" => {
            let (text_content, diffs, mime_types) =
                extract_tool_content(update.get("content"));
            SessionUpdate::ToolCallUpdate {
                tool_call_id: str_field(update, "toolCallId").unwrap_or_default(),
                title: resolve_tool_call_title(update),
                kind: str_field(update, "kind"),
                status: str_field(update, "status"),
                raw_input: update.get("rawInput").cloned(),
                raw_output: update.get("rawOutput").cloned(),
                text_content,
                locations: extract_tool_locations(update.get("locations")),
                diffs,
                mime_types,
            }
        }
        "plan" => {
            let entries = update
                .get("entries")
                .and_then(|v| serde_json::from_value::<Vec<PlanEntry>>(v.clone()).ok())
                .unwrap_or_default();
            SessionUpdate::Plan(entries)
        }
        "usage_update" => SessionUpdate::UsageUpdate {
            used: update.get("used").and_then(parse_json_u64),
            size: update.get("size").and_then(parse_json_u64),
            cost: parse_usage_cost(update.get("cost")),
        },
        "available_commands_update" => {
            let cmds = update
                .get("availableCommands")
                .and_then(|v| serde_json::from_value::<Vec<AvailableCommand>>(v.clone()).ok())
                .unwrap_or_default();
            SessionUpdate::AvailableCommandsUpdate(cmds)
        }
        "session_info_update" => SessionUpdate::SessionInfoUpdate {
            title: match update.get("title") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => None,
            },
            updated_at: str_field(update, "updatedAt"),
        },
        "current_mode_update" => SessionUpdate::CurrentModeUpdate {
            current_mode_id: str_field(update, "currentModeId").unwrap_or_default(),
        },
        "config_option_update" => {
            let opts = update
                .get("configOptions")
                .map(|v| parse_config_options(v, "config_option_update"))
                .unwrap_or_default();
            SessionUpdate::ConfigOptionUpdate(opts)
        }
        _ => SessionUpdate::Unknown,
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn extract_tool_meta_name(update: &Value) -> Option<&str> {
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

fn resolve_tool_call_title(update: &Value) -> Option<String> {
    if let Some(canonical) = extract_tool_meta_name(update).and_then(canonical_mcp_tool_name) {
        return Some(canonical.to_string());
    }
    str_field(update, "title").map(|t| canonical_mcp_tool_name(&t).map_or(t, str::to_string))
}

fn extract_chunk_text(update: &Value) -> String {
    let Some(content) = update.get("content") else {
        return String::new();
    };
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
        Some(ty @ ("image" | "audio")) => {
            match clean_non_empty(content.get("mimeType")) {
                Some(mime) => format!("[{ty}: {mime}]"),
                None => format!("[{ty}]"),
            }
        }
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

fn parse_usage_cost(raw: Option<&Value>) -> Option<UsageCost> {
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
    Some(UsageCost { amount, currency })
}

fn extract_tool_locations(locations: Option<&Value>) -> Vec<ToolCallLocation> {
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

fn push_unique_mime(mime_types: &mut Vec<String>, raw: Option<&str>) {
    if let Some(m) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let owned = m.to_string();
        if !mime_types.contains(&owned) {
            mime_types.push(owned);
        }
    }
}

fn extract_tool_content(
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

#[cfg(test)]
#[path = "../../../tests/unit/acp_v1.rs"]
mod tests;
