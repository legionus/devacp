// SPDX-License-Identifier: GPL-2.0-or-later

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_info: Option<AgentInfo>,
    #[serde(default)]
    pub agent_capabilities: Value,
    #[serde(default)]
    pub auth_methods: Vec<AuthMethod>,
}

impl InitializeResult {
    pub fn supports_http_mcp(&self) -> bool {
        self.agent_capabilities
            .get("mcpCapabilities")
            .and_then(|m| m.get("http"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn supports_load_session(&self) -> bool {
        self.agent_capabilities
            .get("loadSession")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn supports_session_delete(&self) -> bool {
        matches!(
            self.agent_capabilities
                .get("sessionCapabilities")
                .and_then(|s| s.get("delete")),
            Some(v) if !v.is_null() && v.as_bool() != Some(false)
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpEnvVar {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStdio {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// ACP requires `env` as an array of `{name, value}` objects.
    pub env: Vec<McpEnvVar>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpHttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerHttp {
    #[serde(rename = "type")]
    pub transport_type: String,
    pub name: String,
    pub url: String,
    pub headers: Vec<McpHttpHeader>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum McpServerConfig {
    Stdio(McpServerStdio),
    Http(McpServerHttp),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNewParams {
    pub cwd: String,
    pub mcp_servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoadParams {
    pub session_id: String,
    pub cwd: String,
    pub mcp_servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDeleteParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNewResult {
    pub session_id: String,
    #[serde(default)]
    pub models: Option<SessionModelsState>,
    #[serde(default)]
    pub modes: Option<SessionModesState>,
    #[serde(default)]
    pub config_options: Vec<SessionConfigOption>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

impl SessionNewResult {
    /// Resolve modes from top-level `modes`, falling back to `configOptions` (used by agents like OpenCode).
    pub fn resolved_modes(&self) -> (String, Vec<ModeInfo>) {
        if let Some(m) = &self.modes
            && !m.available_modes.is_empty()
        {
            return (
                m.current_mode_id
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
                m.available_modes.clone(),
            );
        }
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|o| o.category.as_deref() == Some("mode") || o.id == "mode")
        {
            let modes = opt
                .options
                .iter()
                .map(|c| ModeInfo {
                    id: c.value.clone(),
                    name: c.name.clone(),
                    description: c.description.clone(),
                })
                .collect();
            return (
                opt.current_value
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
                modes,
            );
        }
        ("default".to_string(), Vec::new())
    }

    /// Resolve models from top-level `models`, falling back to `configOptions` (used by agents like OpenCode).
    pub fn resolved_models(&self) -> (String, Vec<ModelInfo>) {
        if let Some(m) = &self.models
            && !m.available_models.is_empty()
        {
            return (
                m.current_model_id.clone().unwrap_or_default(),
                m.available_models.clone(),
            );
        }
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|o| o.category.as_deref() == Some("model") || o.id == "model")
        {
            let models = opt
                .options
                .iter()
                .map(|c| ModelInfo {
                    model_id: c.value.clone(),
                    name: c.name.clone(),
                    description: c.description.clone(),
                })
                .collect();
            return (opt.current_value.clone().unwrap_or_default(), models);
        }
        (String::new(), Vec::new())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModelsState {
    #[serde(default)]
    pub available_models: Vec<ModelInfo>,
    #[serde(default)]
    pub current_model_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModesState {
    #[serde(default)]
    pub current_mode_id: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<ModeInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(rename = "type", default)]
    pub option_type: Option<String>,
    #[serde(default)]
    pub current_value: Option<String>,
    #[serde(default)]
    pub options: Vec<ConfigOptionChoice>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigOptionChoice {
    pub value: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptContentBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    pub text: String,
}

impl PromptContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            block_type: "text".to_string(),
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPromptParams {
    pub session_id: String,
    pub prompt: Vec<PromptContentBlock>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPromptResult {
    pub stop_reason: String,
    #[serde(default)]
    pub usage: Option<PromptUsage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_read_tokens: u64,
    #[serde(default)]
    pub thought_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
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
pub struct SessionSetConfigOptionParams {
    pub session_id: String,
    pub config_id: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
}

#[derive(Debug, Clone)]
pub enum SessionUpdate {
    AgentMessageChunk(String),
    AgentThoughtChunk(String),
    UserMessageChunk(String),
    ToolCall {
        tool_call_id: String,
        title: String,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
    },
    ToolCallUpdate {
        tool_call_id: String,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        text_content: Option<String>,
    },
    Plan(Vec<PlanEntry>),
    UsageUpdate {
        used: u64,
        size: u64,
    },
    AvailableCommandsUpdate(Vec<AvailableCommand>),
    SessionInfoUpdate {
        title: Option<String>,
    },
    CurrentModeUpdate {
        current_mode_id: String,
    },
    ConfigOptionUpdate(Vec<SessionConfigOption>),
    Unknown(String),
}

impl SessionUpdate {
    pub fn parse(update: &Value) -> Self {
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
            "user_message_chunk" => {
                let text = extract_chunk_text(update);
                SessionUpdate::UserMessageChunk(text)
            }
            "tool_call" => SessionUpdate::ToolCall {
                tool_call_id: str_field(update, "toolCallId").unwrap_or_default(),
                title: str_field(update, "title").unwrap_or_else(|| "tool".to_string()),
                kind: str_field(update, "kind"),
                status: str_field(update, "status"),
                raw_input: update.get("rawInput").cloned(),
                raw_output: update.get("rawOutput").cloned(),
            },
            "tool_call_update" => SessionUpdate::ToolCallUpdate {
                tool_call_id: str_field(update, "toolCallId").unwrap_or_default(),
                title: str_field(update, "title"),
                kind: str_field(update, "kind"),
                status: str_field(update, "status"),
                raw_input: update.get("rawInput").cloned(),
                raw_output: update.get("rawOutput").cloned(),
                text_content: extract_tool_content_text(update.get("content")),
            },
            "plan" => {
                let entries = update
                    .get("entries")
                    .and_then(|v| serde_json::from_value::<Vec<PlanEntry>>(v.clone()).ok())
                    .unwrap_or_default();
                SessionUpdate::Plan(entries)
            }
            "usage_update" => SessionUpdate::UsageUpdate {
                used: update.get("used").and_then(|v| v.as_u64()).unwrap_or(0),
                size: update.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
            },
            "available_commands_update" => {
                let cmds = update
                    .get("availableCommands")
                    .and_then(|v| serde_json::from_value::<Vec<AvailableCommand>>(v.clone()).ok())
                    .unwrap_or_default();
                SessionUpdate::AvailableCommandsUpdate(cmds)
            }
            "session_info_update" => SessionUpdate::SessionInfoUpdate {
                title: str_field(update, "title"),
            },
            "current_mode_update" => SessionUpdate::CurrentModeUpdate {
                current_mode_id: str_field(update, "currentModeId").unwrap_or_default(),
            },
            "config_option_update" => {
                let opts = update
                    .get("configOptions")
                    .and_then(|v| {
                        serde_json::from_value::<Vec<SessionConfigOption>>(v.clone()).ok()
                    })
                    .unwrap_or_default();
                SessionUpdate::ConfigOptionUpdate(opts)
            }
            other => SessionUpdate::Unknown(other.to_string()),
        }
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn extract_chunk_text(update: &Value) -> String {
    update
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

fn extract_tool_content_text(content: Option<&Value>) -> Option<String> {
    let arr = content?.as_array()?;
    let mut parts = Vec::new();
    for item in arr {
        if let Some(text) = item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
        {
            parts.push(text.to_string());
        } else if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
            parts.push(text.to_string());
        } else if item.get("type").and_then(|t| t.as_str()) == Some("diff") {
            let path = item.get("path").and_then(|p| p.as_str()).unwrap_or("file");
            parts.push(format!("[diff: {path}]"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub raw_input: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestParams {
    pub session_id: String,
    pub tool_call: PermissionToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub rpc_id: Value,
    pub session_id: String,
    pub tool_call: PermissionToolCall,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone)]
pub enum PermissionOutcome {
    Selected(String),
    Cancelled,
}

impl PermissionOutcome {
    pub fn to_response_json(&self) -> Value {
        match self {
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
}

#[derive(Debug, Clone)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for JsonRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for JsonRpcError {}

#[cfg(test)]
#[path = "../../tests/unit/acp_protocol.rs"]
mod tests;
