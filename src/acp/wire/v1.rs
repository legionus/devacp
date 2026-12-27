// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::AcpVersion;
use crate::acp::rpc::IncomingRpc;
use crate::acp::types::{
    AgentCapabilities, AgentInfo, AuthMethod, AvailableCommand, ConfigOptionValue,
    InitializeResult, McpCapabilities, McpServerSpec, PermissionOutcome, PlanContent, PlanEntry,
    PlanUpdate, PromptBlock, PromptCapabilities, PromptUsage, SessionCapabilities,
    SessionConfigOption, SessionInitState, SessionUpdate, SetSessionConfigOptionResult,
    TurnOutcome, deserialize_config_options, parse_config_options, parse_json_u64,
};
use crate::acp::wire::DecodedIncoming;
#[cfg(test)]
use crate::acp::wire::common::PermissionRequestParams;
use crate::acp::wire::common::{
    SessionCancelParams, SessionIdParams, SessionSetConfigOptionParams, SessionSetModeParams,
    SessionSetModelParams, SessionSetTitleParams, WireMcpServerHttp, WirePromptContentBlock,
    WireSessionModelsState, WireSessionModesState, cap_bool, cap_present,
    decode_elicitation_complete, decode_incoming_request, decode_session_attach_result,
    encode_mcp_http, encode_prompt_block, extract_chunk_text, extract_tool_content,
    extract_tool_locations, normalize_session_init, parse_quota_snapshot,
    parse_rate_limits_from_value, parse_usage_cost, resolve_tool_call_title, str_field,
    to_value_unchecked, unsupported_protocol_version_error,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitializeParams {
    pub protocol_version: u32,
    pub client_capabilities: ClientCapabilities,
    pub client_info: ClientInfo,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ElicitationCapabilities {
    pub form: Value,
    pub url: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClientCapabilities {
    pub fs: FsCapabilities,
    pub terminal: bool,
    pub elicitation: ElicitationCapabilities,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FsCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClientInfo {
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

pub(crate) fn parse_agent_capabilities(raw: &Value) -> AgentCapabilities {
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
        quota: cap_present(raw.get("quota").or_else(|| raw.get("quotaCapabilities"))),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMcpServerStdio {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// ACP v1 requires `env` as an array of `{name, value}` objects.
    pub env: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum WireMcpServerConfig {
    Stdio(WireMcpServerStdio),
    Http(WireMcpServerHttp),
}

pub(crate) fn encode_mcp_server(spec: McpServerSpec) -> WireMcpServerConfig {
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
        McpServerSpec::Http { name, url, headers } => {
            WireMcpServerConfig::Http(encode_mcp_http(name, url, headers))
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuthenticateParams {
    pub method_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionNewParams {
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

pub(crate) fn encode_initialize() -> (&'static str, Value) {
    let params = InitializeParams {
        protocol_version: AcpVersion::V1.as_u32(),
        client_capabilities: ClientCapabilities {
            fs: FsCapabilities {
                read_text_file: false,
                write_text_file: false,
            },
            terminal: false,
            elicitation: ElicitationCapabilities {
                form: serde_json::json!({}),
                url: serde_json::json!({}),
            },
        },
        client_info: ClientInfo {
            name: "devacp".to_string(),
            title: Some("devacp".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
    };
    ("initialize", to_value_unchecked(params))
}

pub(crate) fn decode_initialize(val: Value) -> Result<(AcpVersion, InitializeResult)> {
    let wire: WireInitializeResult =
        serde_json::from_value(val).context("Failed to decode response for 'initialize'")?;
    let Some(version) = AcpVersion::from_u32(wire.protocol_version) else {
        return Err(unsupported_protocol_version_error(wire.protocol_version));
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

pub(crate) fn encode_authenticate(method_id: String) -> (&'static str, Value) {
    (
        "authenticate",
        to_value_unchecked(AuthenticateParams { method_id }),
    )
}

pub(crate) fn encode_session_new(
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    let params = SessionNewParams {
        cwd,
        mcp_servers: mcp_servers.into_iter().map(encode_mcp_server).collect(),
    };
    ("session/new", to_value_unchecked(params))
}

pub(crate) fn decode_session_new(val: Value) -> Result<SessionInitState> {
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

pub(crate) fn encode_session_load(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    encode_session_attach("session/load", session_id, cwd, mcp_servers)
}

pub(crate) fn decode_session_load(
    requested_session_id: &str,
    val: Value,
) -> Result<SessionInitState> {
    decode_session_attach_result("session/load", requested_session_id, val)
}

pub(crate) fn encode_session_resume(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    encode_session_attach("session/resume", session_id, cwd, mcp_servers)
}

pub(crate) fn decode_session_resume(
    requested_session_id: &str,
    val: Value,
) -> Result<SessionInitState> {
    decode_session_attach_result("session/resume", requested_session_id, val)
}

pub(crate) fn encode_session_delete(session_id: String) -> (&'static str, Value) {
    (
        "session/delete",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

pub(crate) fn encode_session_close(session_id: String) -> (&'static str, Value) {
    (
        "session/close",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

pub(crate) fn encode_session_set_title(session_id: String, title: String) -> (&'static str, Value) {
    (
        "session/set_title",
        to_value_unchecked(SessionSetTitleParams { session_id, title }),
    )
}

pub(crate) fn encode_prompt(session_id: String, prompt: Vec<PromptBlock>) -> (&'static str, Value) {
    let params = SessionPromptParams {
        session_id,
        prompt: prompt.into_iter().map(encode_prompt_block).collect(),
    };
    ("session/prompt", to_value_unchecked(params))
}

pub(crate) fn decode_prompt_result(val: Value) -> Result<TurnOutcome> {
    let wire: WireSessionPromptResult =
        serde_json::from_value(val).context("Failed to decode response for 'session/prompt'")?;
    Ok(TurnOutcome {
        stop_reason: wire.stop_reason,
        usage: wire.usage,
    })
}

pub(crate) fn encode_cancel(session_id: String) -> (&'static str, Value) {
    (
        "session/cancel",
        to_value_unchecked(SessionCancelParams { session_id }),
    )
}

pub(crate) fn encode_set_mode(session_id: String, mode_id: String) -> (&'static str, Value) {
    (
        "session/set_mode",
        to_value_unchecked(SessionSetModeParams {
            session_id,
            mode_id,
        }),
    )
}

pub(crate) fn encode_set_model(session_id: String, model_id: String) -> (&'static str, Value) {
    (
        "session/set_model",
        to_value_unchecked(SessionSetModelParams {
            session_id,
            model_id,
        }),
    )
}

pub(crate) fn encode_set_config_option(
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

pub(crate) fn decode_set_config_option(val: Value) -> Result<SetSessionConfigOptionResult> {
    if val.is_null() {
        return Ok(SetSessionConfigOptionResult::default());
    }
    serde_json::from_value(val).context("Failed to decode response for 'session/set_config_option'")
}

pub(crate) fn encode_permission_outcome(outcome: &PermissionOutcome) -> Value {
    crate::acp::wire::common::encode_permission_outcome(outcome)
}

pub(crate) fn decode_incoming(rpc: IncomingRpc) -> DecodedIncoming {
    match rpc {
        IncomingRpc::Request { id, method, params } => decode_incoming_request(id, method, params),
        IncomingRpc::Notification { method, params } => {
            if matches!(
                method.as_str(),
                "elicitation/complete" | "notifications/elicitation/complete"
            ) {
                if let Some(elicitation_id) = decode_elicitation_complete(&params) {
                    return DecodedIncoming::ElicitationComplete { elicitation_id };
                }
                tracing::debug!("Ignoring {method} with missing or empty elicitationId");
                return DecodedIncoming::Ignored;
            }
            if matches!(method.as_str(), "quota/status_update" | "quota/update") {
                return DecodedIncoming::QuotaStatusUpdate(parse_quota_snapshot(&params));
            }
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

pub(crate) fn parse_session_update(update: &Value) -> SessionUpdate {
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
            let (text_content, diffs, mime_types) = extract_tool_content(update.get("content"));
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
            SessionUpdate::PlanUpdate(PlanUpdate {
                plan_id: "default".to_string(),
                content: PlanContent::Items { entries },
            })
        }
        "usage_update" => SessionUpdate::UsageUpdate {
            used: update.get("used").and_then(parse_json_u64),
            size: update.get("size").and_then(parse_json_u64),
            cost: parse_usage_cost(update.get("cost")),
            rate_limits: parse_rate_limits_from_value(update),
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

#[cfg(test)]
#[path = "../../../tests/unit/acp_v1.rs"]
mod tests;
