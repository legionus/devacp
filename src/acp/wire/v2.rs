// SPDX-License-Identifier: GPL-2.0-or-later

//! ACP v2 wire codec.
//!
//! Shares JSON-RPC payload helpers with `v1` via `super::common` while implementing
//! v2-specific handshake negotiation (`info` / `capabilities`, no `fs`/`terminal`),
//! capability parsing, and protocol changes.

use crate::acp::AcpVersion;
use crate::acp::rpc::IncomingRpc;
use crate::acp::types::{
    AgentCapabilities, AgentInfo, AuthMethod, InitializeResult, McpCapabilities, McpServerSpec,
    NoticeSeverity, PlanContent, PlanEntry, PlanUpdate, PromptBlock, PromptCapabilities,
    PromptUsage, SessionCapabilities, SessionInitState, SessionReplayFrom, SessionUpdate,
    V2SessionState,
};
use crate::acp::wire::DecodedIncoming;
use crate::acp::wire::common::{
    SessionIdParams, WireMcpServerHttp, WirePromptContentBlock, cap_present,
    decode_elicitation_complete, decode_incoming_request, decode_session_attach_result,
    encode_mcp_http, encode_prompt_block, extract_chunk_text, extract_content_blocks_text,
    parse_json_rpc_error_value, parse_quota_snapshot, str_field, to_value_unchecked,
    unsupported_protocol_version_error,
};
use crate::acp::wire::v1;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeParamsV2 {
    protocol_version: u32,
    capabilities: Value,
    info: ClientInfoV2,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientInfoV2 {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireInitializeResultV2 {
    protocol_version: u32,
    #[serde(default, alias = "agentInfo")]
    info: Option<AgentInfo>,
    #[serde(default, alias = "agentCapabilities")]
    capabilities: Value,
    #[serde(default)]
    auth_methods: Vec<AuthMethod>,
}

fn cap_default_true(v: Option<&Value>) -> bool {
    !matches!(v, Some(Value::Bool(false)))
}

pub(crate) fn parse_agent_capabilities(raw: &Value) -> AgentCapabilities {
    let mcp = raw
        .pointer("/session/mcp")
        .or_else(|| raw.get("mcp"))
        .or_else(|| raw.get("mcpCapabilities"));
    let prompt = raw
        .pointer("/session/prompt")
        .or_else(|| raw.get("prompt"))
        .or_else(|| raw.get("promptCapabilities"));
    let session = raw
        .get("session")
        .or_else(|| raw.get("sessionCapabilities"));
    AgentCapabilities {
        // v1 `session/load` was removed in ACP v2; history replay lives on `session/resume`.
        load_session: false,
        mcp: McpCapabilities {
            http: cap_present(mcp.and_then(|m| m.get("http"))),
            sse: cap_present(mcp.and_then(|m| m.get("sse"))),
        },
        prompt: PromptCapabilities {
            image: cap_present(prompt.and_then(|p| p.get("image"))),
            audio: cap_present(prompt.and_then(|p| p.get("audio"))),
            embedded_context: cap_present(prompt.and_then(|p| p.get("embeddedContext"))),
        },
        session: SessionCapabilities {
            list: cap_present(session.and_then(|s| s.get("list"))),
            fork: cap_present(session.and_then(|s| s.get("fork"))),
            resume: cap_present(session.and_then(|s| s.get("resume"))),
            // `session/close` and `session/delete` are baseline in ACP v2 unless explicitly false.
            close: cap_default_true(session.and_then(|s| s.get("close"))),
            delete: cap_default_true(session.and_then(|s| s.get("delete"))),
            title: cap_present(session.and_then(|s| s.get("title"))),
        },
        quota: cap_present(raw.get("quota").or_else(|| raw.get("quotaCapabilities"))),
    }
}

pub(crate) fn encode_initialize() -> (&'static str, Value) {
    let params = InitializeParamsV2 {
        protocol_version: AcpVersion::V2.as_u32(),
        capabilities: json!({
            "elicitation": {
                "form": {},
                "url": {},
            }
        }),
        info: ClientInfoV2 {
            name: "devacp".to_string(),
            title: Some("devacp".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
    };
    ("initialize", to_value_unchecked(params))
}

pub(crate) fn encode_authenticate(method_id: String) -> (&'static str, Value) {
    ("auth/login", json!({ "methodId": method_id }))
}

pub(crate) fn encode_logout() -> (&'static str, Value) {
    ("auth/logout", json!({}))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMcpServerStdioV2 {
    #[serde(rename = "type")]
    pub transport_type: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum WireMcpServerConfigV2 {
    Stdio(WireMcpServerStdioV2),
    Http(WireMcpServerHttp),
}

pub(crate) fn encode_mcp_server(spec: McpServerSpec) -> WireMcpServerConfigV2 {
    match spec {
        McpServerSpec::Stdio {
            name,
            command,
            args,
        } => WireMcpServerConfigV2::Stdio(WireMcpServerStdioV2 {
            transport_type: "stdio".to_string(),
            name,
            command,
            args,
            env: Vec::new(),
        }),
        McpServerSpec::Http { name, url, headers } => {
            WireMcpServerConfigV2::Http(encode_mcp_http(name, url, headers))
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionNewParamsV2 {
    cwd: String,
    mcp_servers: Vec<WireMcpServerConfigV2>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireReplayFrom {
    Start,
}

impl From<SessionReplayFrom> for WireReplayFrom {
    fn from(value: SessionReplayFrom) -> Self {
        match value {
            SessionReplayFrom::Start => Self::Start,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionResumeParamsV2 {
    session_id: String,
    cwd: String,
    mcp_servers: Vec<WireMcpServerConfigV2>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay_from: Option<WireReplayFrom>,
}

pub(crate) fn encode_session_new(
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    let params = SessionNewParamsV2 {
        cwd,
        mcp_servers: mcp_servers.into_iter().map(encode_mcp_server).collect(),
    };
    ("session/new", to_value_unchecked(params))
}

pub(crate) fn decode_session_new(val: Value) -> Result<SessionInitState> {
    v1::decode_session_new(val)
}

pub(crate) fn encode_session_resume(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
    replay_from: Option<SessionReplayFrom>,
) -> (&'static str, Value) {
    let params = SessionResumeParamsV2 {
        session_id,
        cwd,
        mcp_servers: mcp_servers.into_iter().map(encode_mcp_server).collect(),
        replay_from: replay_from.map(Into::into),
    };
    ("session/resume", to_value_unchecked(params))
}

pub(crate) fn decode_session_resume(
    requested_session_id: &str,
    val: Value,
) -> Result<SessionInitState> {
    decode_session_attach_result("session/resume", requested_session_id, val)
}

/// ACP v2 removes `session/load`; map it to `session/resume` with `replayFrom: {"type": "start"}`.
pub(crate) fn encode_session_load(
    session_id: String,
    cwd: String,
    mcp_servers: Vec<McpServerSpec>,
) -> (&'static str, Value) {
    encode_session_resume(session_id, cwd, mcp_servers, Some(SessionReplayFrom::Start))
}

pub(crate) fn decode_session_load(
    requested_session_id: &str,
    val: Value,
) -> Result<SessionInitState> {
    decode_session_resume(requested_session_id, val)
}

pub(crate) fn encode_session_close(session_id: String) -> (&'static str, Value) {
    (
        "session/close",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

pub(crate) fn encode_session_delete(session_id: String) -> (&'static str, Value) {
    (
        "session/delete",
        to_value_unchecked(SessionIdParams { session_id }),
    )
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionPromptParamsV2 {
    session_id: String,
    prompt: Vec<WirePromptContentBlock>,
    idempotency_key: String,
}

pub(crate) fn encode_prompt(session_id: String, prompt: Vec<PromptBlock>) -> (&'static str, Value) {
    let params = SessionPromptParamsV2 {
        session_id,
        prompt: prompt.into_iter().map(encode_prompt_block).collect(),
        idempotency_key: Uuid::new_v4().to_string(),
    };
    ("session/prompt", to_value_unchecked(params))
}

pub(crate) fn decode_prompt_ack(val: Value) -> Result<Option<String>> {
    match val {
        Value::Null => Ok(None),
        Value::Object(map) => Ok(map
            .get("messageId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)),
        other => Err(anyhow!(
            "Invalid ACP v2 session/prompt response (expected object or null, got {other})"
        )),
    }
}

pub(crate) fn parse_state_update(update: &Value) -> V2SessionState {
    let (state_kind, container) = match update.get("state") {
        Some(Value::String(s)) => (s.as_str(), update),
        Some(obj @ Value::Object(_)) => (
            obj.get("type")
                .or_else(|| obj.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
            obj,
        ),
        _ => ("unknown", update),
    };

    match state_kind {
        "running" => V2SessionState::Running,
        "requires_action" => V2SessionState::RequiresAction,
        "idle" => {
            let stop_reason = str_field(container, "stopReason")
                .or_else(|| str_field(update, "stopReason"))
                .unwrap_or_else(|| "end_turn".to_string());
            let usage = container
                .get("usage")
                .or_else(|| update.get("usage"))
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value::<PromptUsage>(v.clone()).ok());
            let error = container
                .get("error")
                .or_else(|| update.get("error"))
                .filter(|v| v.is_object())
                .map(parse_json_rpc_error_value);
            V2SessionState::Idle {
                stop_reason,
                usage,
                error,
            }
        }
        _ => V2SessionState::Unknown,
    }
}

fn parse_notice_severity(raw: Option<&str>) -> NoticeSeverity {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("info") | None => NoticeSeverity::Info,
        Some("warning") | Some("warn") => NoticeSeverity::Warning,
        Some("error") => NoticeSeverity::Error,
        Some(_) => NoticeSeverity::Other,
    }
}

fn parse_plan_update(update: &Value) -> PlanUpdate {
    let plan = update
        .get("plan")
        .filter(|v| v.is_object())
        .unwrap_or(update);
    let plan_id = str_field(plan, "planId")
        .or_else(|| str_field(update, "planId"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".to_string());
    let plan_type = plan
        .get("type")
        .or_else(|| update.get("type"))
        .and_then(Value::as_str);
    if plan_type == Some("markdown") {
        let path = str_field(plan, "path")
            .or_else(|| str_field(update, "path"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let content = plan
            .get("content")
            .or_else(|| plan.get("markdown"))
            .or_else(|| update.get("content"))
            .or_else(|| update.get("markdown"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        return PlanUpdate {
            plan_id,
            content: PlanContent::Markdown { content, path },
        };
    }

    let entries = plan
        .get("entries")
        .or_else(|| plan.get("items"))
        .or_else(|| update.get("entries"))
        .or_else(|| update.get("items"))
        .and_then(|v| serde_json::from_value::<Vec<PlanEntry>>(v.clone()).ok())
        .unwrap_or_default();
    PlanUpdate {
        plan_id,
        content: PlanContent::Items { entries },
    }
}

pub(crate) fn parse_session_update(update: &Value) -> SessionUpdate {
    let kind = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    let non_empty_id = |key: &str| str_field(update, key).filter(|s| !s.trim().is_empty());

    match kind {
        "agent_message_chunk" => {
            let text = extract_chunk_text(update);
            match non_empty_id("messageId") {
                Some(message_id) => SessionUpdate::AgentMessageChunkWithId { message_id, text },
                None => SessionUpdate::AgentMessageChunk(text),
            }
        }
        "agent_thought_chunk" => {
            let text = extract_chunk_text(update);
            match non_empty_id("messageId") {
                Some(message_id) => SessionUpdate::AgentThoughtChunkWithId { message_id, text },
                None => SessionUpdate::AgentThoughtChunk(text),
            }
        }
        "agent_message" => SessionUpdate::AgentMessageUpsert {
            message_id: non_empty_id("messageId").unwrap_or_default(),
            text: extract_content_blocks_text(update.get("content")),
        },
        "agent_thought" => SessionUpdate::AgentThoughtUpsert {
            message_id: non_empty_id("messageId").unwrap_or_default(),
            text: extract_content_blocks_text(update.get("content")),
        },
        "user_message" => SessionUpdate::UserMessageUpsert {
            message_id: non_empty_id("messageId").unwrap_or_default(),
            text: extract_content_blocks_text(update.get("content")),
        },
        "plan_update" => SessionUpdate::PlanUpdate(parse_plan_update(update)),
        "plan_removed" => SessionUpdate::PlanRemoved {
            plan_id: str_field(update, "planId")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "default".to_string()),
        },
        "session_notice" => SessionUpdate::SessionNotice {
            title: str_field(update, "title").unwrap_or_default(),
            severity: parse_notice_severity(update.get("severity").and_then(Value::as_str)),
            description: str_field(update, "description"),
        },
        "compaction" | "compaction_update" | "compaction_summary_chunk" => {
            let raw_summary = extract_content_blocks_text(
                update.get("summary").or_else(|| update.get("content")),
            );
            let error = str_field(update, "error").or_else(|| {
                update
                    .get("error")
                    .filter(|v| v.is_object())
                    .map(|v| parse_json_rpc_error_value(v).message)
            });
            SessionUpdate::Compaction {
                status: str_field(update, "status"),
                summary: (!raw_summary.trim().is_empty()).then_some(raw_summary),
                error,
            }
        }
        "replay_complete" => SessionUpdate::ReplayComplete,
        _ => v1::parse_session_update(update),
    }
}

pub(crate) fn decode_incoming(rpc: IncomingRpc) -> DecodedIncoming {
    match rpc {
        IncomingRpc::Request { id, method, params } => decode_incoming_request(id, method, params),
        IncomingRpc::Notification { method, params } => {
            if method == "$/cancel_request" {
                let request_id = params
                    .get("requestId")
                    .or_else(|| params.get("id"))
                    .cloned()
                    .filter(|v| !v.is_null());
                if let Some(request_id) = request_id {
                    return DecodedIncoming::CancelRequest { request_id };
                }
                tracing::debug!("Ignoring $/cancel_request with missing or null requestId");
                return DecodedIncoming::Ignored;
            }
            if matches!(
                method.as_str(),
                "elicitation/complete" | "notifications/elicitation/complete"
            ) {
                if let Some(elicitation_id) = decode_elicitation_complete(&params) {
                    return DecodedIncoming::ElicitationComplete { elicitation_id };
                }
                tracing::debug!("Ignoring ACP v2 {method} with missing or empty elicitationId");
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
                    if update_val.get("sessionUpdate").and_then(Value::as_str)
                        == Some("state_update")
                    {
                        return DecodedIncoming::TurnState {
                            session_id,
                            state: parse_state_update(update_val),
                        };
                    }
                    let parsed = parse_session_update(update_val);
                    if matches!(parsed, SessionUpdate::UsageUpdate { .. }) {
                        tracing::debug!(
                            "ACP v2 usage_update (session={:?}): {}",
                            session_id,
                            update_val
                        );
                    } else if matches!(parsed, SessionUpdate::Unknown) {
                        tracing::debug!(
                            "ACP v2 unknown session/update (session={:?}): {:?}",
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
                tracing::debug!("ACP v2 notification '{}': {}", method, params);
            }
            DecodedIncoming::Ignored
        }
    }
}

pub(crate) fn decode_initialize(val: Value) -> Result<(AcpVersion, InitializeResult)> {
    if let Some(ver) = val
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        && ver == AcpVersion::V1.as_u32()
    {
        return v1::decode_initialize(val);
    }

    let wire: WireInitializeResultV2 =
        serde_json::from_value(val).context("Failed to decode response for 'initialize'")?;
    let Some(version) = AcpVersion::from_u32(wire.protocol_version) else {
        return Err(unsupported_protocol_version_error(wire.protocol_version));
    };
    let capabilities = parse_agent_capabilities(&wire.capabilities);
    Ok((
        version,
        InitializeResult {
            protocol_version: wire.protocol_version,
            agent_info: wire.info,
            agent_capabilities: capabilities,
            auth_methods: wire.auth_methods,
        },
    ))
}

#[cfg(test)]
#[path = "../../../tests/unit/acp_v2.rs"]
mod tests;
