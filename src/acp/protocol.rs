// SPDX-License-Identifier: GPL-2.0-or-later

use crate::mcp::tools::canonical_mcp_tool_name;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// ACP wire protocol versions supported by this client.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[1];
/// Highest ACP wire protocol version advertised by this client during `initialize`.
pub const LATEST_PROTOCOL_VERSION: u32 = 1;

/// ACP JSON-RPC error code: authentication is required before proceeding.
pub const ACP_ERROR_AUTH_REQUIRED: i64 = -32000;
/// ACP JSON-RPC error code: requested resource (e.g. session) was not found.
pub const ACP_ERROR_RESOURCE_NOT_FOUND: i64 = -32002;
/// Standard JSON-RPC error code: requested method does not exist / is not supported.
pub const JSON_RPC_METHOD_NOT_FOUND: i64 = -32601;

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AuthMethodKind {
    #[default]
    Agent,
    Terminal,
    Unknown(String),
}

impl<'de> Deserialize<'de> for AuthMethodKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(match value.as_str().map(str::trim) {
            None | Some("") | Some("agent") => Self::Agent,
            Some("terminal") => Self::Terminal,
            Some(other) => Self::Unknown(other.to_string()),
        })
    }
}

impl AuthMethodKind {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal)
    }

    pub fn badge(&self) -> Option<String> {
        match self {
            Self::Agent => None,
            Self::Terminal => Some("terminal".to_string()),
            Self::Unknown(raw) => {
                let clean = crate::sanitize::sanitize_single_line(raw);
                let trimmed = clean.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    #[serde(alias = "methodId")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: AuthMethodKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSelectionAction {
    RpcAuthenticate(String),
    RunTerminalLogin { method_id: String },
    NeedsTerminalLoginInstruction { method_id: String },
}

fn terminal_auth_action(method_id: String, has_terminal_login: bool) -> AuthSelectionAction {
    if has_terminal_login {
        AuthSelectionAction::RunTerminalLogin { method_id }
    } else {
        AuthSelectionAction::NeedsTerminalLoginInstruction { method_id }
    }
}

pub fn resolve_auth_action(
    requested_method: &str,
    auth_methods: &[AuthMethod],
    has_terminal_login: bool,
) -> anyhow::Result<AuthSelectionAction> {
    let trimmed = requested_method.trim();
    if !trimmed.is_empty() {
        if let Some(m) = auth_methods.iter().find(|m| m.id == trimmed)
            && m.kind.is_terminal()
        {
            return Ok(terminal_auth_action(m.id.clone(), has_terminal_login));
        }
        return Ok(AuthSelectionAction::RpcAuthenticate(trimmed.to_string()));
    }
    let first = auth_methods
        .first()
        .ok_or_else(|| anyhow::anyhow!("ACP agent did not advertise any authMethods"))?;
    if first.kind.is_terminal() {
        return Ok(terminal_auth_action(first.id.clone(), has_terminal_login));
    }
    Ok(AuthSelectionAction::RpcAuthenticate(first.id.clone()))
}

pub fn format_terminal_login_instruction(method_id: &str, agent_label: &str) -> String {
    let clean_method = crate::sanitize::sanitize_single_line(method_id);
    let clean_agent = crate::sanitize::sanitize_single_line(agent_label);
    let method_display = if clean_method.trim().is_empty() {
        "terminal".to_string()
    } else {
        clean_method
    };
    let agent_display = if clean_agent.trim().is_empty() {
        "agent".to_string()
    } else {
        clean_agent
    };
    format!(
        "Auth method '{method_display}' requires interactive terminal login and cannot run via ACP 'authenticate'. Configure 'login_args' for agent '{agent_display}' (then run 'devacp login --agent {agent_display}') or log in directly in a terminal."
    )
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
    pub fn validate_protocol_version(&self) -> anyhow::Result<()> {
        if SUPPORTED_PROTOCOL_VERSIONS.contains(&self.protocol_version) {
            return Ok(());
        }
        let supported = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "Unsupported ACP protocol version {} negotiated by agent (supported: [{}])",
            self.protocol_version,
            supported
        )
    }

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
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

impl AgentInfo {
    /// Preferred sanitized display name per ACP `Implementation`: uses `title`
    /// when non-empty after sanitization, otherwise falls back to `name`.
    pub fn display_name(&self) -> Option<String> {
        let clean_non_blank = |raw: &str| {
            let clean = crate::sanitize::sanitize_single_line(raw);
            let trimmed = clean.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        self.title
            .as_deref()
            .and_then(clean_non_blank)
            .or_else(|| clean_non_blank(&self.name))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStdio {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// ACP requires `env` as an array of `{name, value}` objects.
    pub env: Vec<Value>,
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
pub struct AuthenticateParams {
    pub method_id: String,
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
    #[serde(default, deserialize_with = "deserialize_config_options")]
    pub config_options: Vec<SessionConfigOption>,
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
        if let Some(opt) = find_select_config_option(&self.config_options, "mode") {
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
        if let Some(opt) = find_select_config_option(&self.config_options, "model") {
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

/// Discriminator for `SessionConfigOption.type` in the ACP wire protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigOptionType {
    Select,
    Boolean,
    /// Any other (or missing/non-string) `type` value; treated as a select-like option.
    #[default]
    Other,
}

impl<'de> Deserialize<'de> for ConfigOptionType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("select") => Self::Select,
            Some("boolean") => Self::Boolean,
            _ => Self::Other,
        })
    }
}

/// `currentValue` of a session config option: a string for `select`, a bool for `boolean`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOptionValue {
    String(String),
    Bool(bool),
}

fn deserialize_opt_config_option_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ConfigOptionValue>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(s) => Some(ConfigOptionValue::String(s)),
        Value::Bool(b) => Some(ConfigOptionValue::Bool(b)),
        Value::Number(n) => Some(ConfigOptionValue::String(n.to_string())),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    })
}

fn deserialize_tolerant_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(s) => s,
        _ => String::new(),
    })
}

fn deserialize_tolerant_opt_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(s) => Some(s),
        _ => None,
    })
}

impl ConfigOptionValue {
    /// Borrow the value as a string, if it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ConfigOptionValue::String(s) => Some(s),
            ConfigOptionValue::Bool(_) => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigOption {
    pub id: String,
    #[cfg(test)]
    #[serde(default, deserialize_with = "deserialize_tolerant_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub category: Option<String>,
    #[cfg(test)]
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub description: Option<String>,
    #[serde(rename = "type", default)]
    pub option_type: ConfigOptionType,
    #[serde(default, deserialize_with = "deserialize_opt_config_option_value")]
    pub current_value: Option<ConfigOptionValue>,
    #[serde(default, deserialize_with = "deserialize_config_option_entries")]
    pub options: Vec<SessionConfigOptionEntry>,
}

impl SessionConfigOption {
    /// Flat iteration over select options, flattening `SessionConfigSelectGroup`s.
    pub fn select_options(&self) -> impl Iterator<Item = &SessionConfigSelectOption> {
        self.options.iter().flat_map(|entry| match entry {
            SessionConfigOptionEntry::Option(opt) => std::slice::from_ref(opt).iter(),
            SessionConfigOptionEntry::Group(group) => group.options.iter(),
        })
    }

    /// Whether this option is a boolean toggle.
    pub fn is_boolean(&self) -> bool {
        self.option_type == ConfigOptionType::Boolean
    }

    /// Extract selectable choices as `ModeInfo` entries.
    pub fn to_mode_infos(&self) -> Vec<ModeInfo> {
        self.select_options()
            .map(|c| ModeInfo {
                id: c.value.clone(),
                name: c.name.clone(),
                description: c.description.clone(),
            })
            .collect()
    }

    /// Extract selectable choices as `ModelInfo` entries.
    pub fn to_model_infos(&self) -> Vec<ModelInfo> {
        self.select_options()
            .map(|c| ModelInfo {
                model_id: c.value.clone(),
                name: c.name.clone(),
                description: c.description.clone(),
            })
            .collect()
    }
}

/// Find the select-type config option matching `category`, falling back to
/// `id == category` only when `category` is absent or empty.
pub fn find_select_config_option<'a>(
    options: &'a [SessionConfigOption],
    category: &str,
) -> Option<&'a SessionConfigOption> {
    options
        .iter()
        .find(|o| !o.is_boolean() && o.category.as_deref() == Some(category))
        .or_else(|| {
            options.iter().find(|o| {
                !o.is_boolean()
                    && o.category.as_deref().is_none_or(str::is_empty)
                    && o.id == category
            })
        })
}

/// Return the real wire `configId` for the select config option matching `category`.
pub fn select_config_option_id<'a>(
    options: &'a [SessionConfigOption],
    category: &str,
) -> Option<&'a str> {
    find_select_config_option(options, category).map(|o| o.id.as_str())
}

/// A single selectable value of a `select`-type config option.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigSelectOption {
    pub value: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub description: Option<String>,
}

/// A named group of select options (`SessionConfigSelectGroup` in the ACP spec).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigSelectGroup {
    #[cfg(test)]
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub group: Option<String>,
    #[cfg(test)]
    #[serde(default, deserialize_with = "deserialize_tolerant_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_select_options")]
    pub options: Vec<SessionConfigSelectOption>,
}

fn parse_tolerant_vec<T: DeserializeOwned>(value: Value, context: &str) -> Vec<T> {
    match value {
        Value::Array(items) => {
            let total = items.len();
            let parsed: Vec<T> = items
                .into_iter()
                .filter_map(|item| serde_json::from_value::<T>(item).ok())
                .collect();
            let dropped = total - parsed.len();
            if dropped > 0 {
                tracing::debug!(
                    "ACP {}: dropped {} malformed config option(s)",
                    context,
                    dropped
                );
            }
            parsed
        }
        _ => Vec::new(),
    }
}

fn deserialize_select_options<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SessionConfigSelectOption>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(parse_tolerant_vec(value, "session config select options"))
}

impl SessionConfigSelectGroup {
    /// Group label for UI rendering; falls back to the `group` field when `name` is empty.
    #[cfg(test)]
    pub fn display_name(&self) -> Option<&str> {
        let name = self.name.trim();
        if !name.is_empty() {
            return Some(name);
        }
        self.group.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

/// One element of `SessionConfigOption.options`: either a flat option or a group.
#[derive(Debug, Clone)]
pub enum SessionConfigOptionEntry {
    Option(SessionConfigSelectOption),
    Group(SessionConfigSelectGroup),
}

impl<'de> Deserialize<'de> for SessionConfigOptionEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let Some(map) = value.as_object() else {
            return Err(serde::de::Error::custom(
                "session config option entry must be an object",
            ));
        };
        let looks_like_group = match map.get("options") {
            Some(Value::Array(_)) => true,
            Some(_) => map.contains_key("group") && !map.contains_key("value"),
            None => false,
        };
        if looks_like_group {
            return SessionConfigSelectGroup::deserialize(&value)
                .map(SessionConfigOptionEntry::Group)
                .map_err(serde::de::Error::custom);
        }
        SessionConfigSelectOption::deserialize(&value)
            .map(SessionConfigOptionEntry::Option)
            .map_err(serde::de::Error::custom)
    }
}

fn deserialize_config_option_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SessionConfigOptionEntry>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(parse_tolerant_vec(value, "session config options"))
}

fn deserialize_config_options<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SessionConfigOption>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(parse_tolerant_vec(value, "session config options"))
}

/// Tolerant parse of a `configOptions` array: broken elements are skipped.
pub(crate) fn parse_config_options(value: &Value, context: &str) -> Vec<SessionConfigOption> {
    parse_tolerant_vec(value.clone(), context)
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

fn parse_json_u64(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f >= 0.0
        && f <= u64::MAX as f64
    {
        return Some(f.round() as u64);
    }
    None
}

fn deserialize_opt_u64_tolerant<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(val.as_ref().and_then(parse_json_u64))
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptUsage {
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub total_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub output_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub thought_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub cached_read_tokens: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_tolerant")]
    pub cached_write_tokens: Option<u64>,
}

impl PromptUsage {
    /// Returns total used tokens reported in `PromptResponse.usage` as a fallback
    /// when no `usage_update` notification was received during the turn.
    pub fn fallback_used_tokens(&self) -> Option<u64> {
        if let Some(total) = self.total_tokens
            && total > 0
        {
            return Some(total);
        }
        let sum = self
            .input_tokens
            .unwrap_or(0)
            .saturating_add(self.cached_read_tokens.unwrap_or(0))
            .saturating_add(self.cached_write_tokens.unwrap_or(0))
            .saturating_add(self.output_tokens.unwrap_or(0))
            .saturating_add(self.thought_tokens.unwrap_or(0));
        (sum > 0).then_some(sum)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPromptResult {
    pub stop_reason: String,
    #[serde(default)]
    pub usage: Option<PromptUsage>,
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
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionConfigOptionResult {
    #[serde(default, deserialize_with = "deserialize_config_options")]
    pub config_options: Vec<SessionConfigOption>,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallLocation {
    pub path: String,
    pub line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpDiffContent {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone)]
pub enum SessionUpdate {
    AgentMessageChunk(String),
    AgentThoughtChunk(String),
    UserMessageChunk,
    ToolCall {
        tool_call_id: String,
        title: String,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        locations: Vec<ToolCallLocation>,
        diff_content: Option<AcpDiffContent>,
        mime_types: Vec<String>,
    },
    ToolCallUpdate {
        tool_call_id: String,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        text_content: Option<String>,
        locations: Vec<ToolCallLocation>,
        diff_content: Option<AcpDiffContent>,
        mime_types: Vec<String>,
    },
    Plan(Vec<PlanEntry>),
    UsageUpdate {
        used: Option<u64>,
        size: Option<u64>,
    },
    AvailableCommandsUpdate(Vec<AvailableCommand>),
    SessionInfoUpdate {
        title: Option<String>,
    },
    CurrentModeUpdate {
        current_mode_id: String,
    },
    ConfigOptionUpdate(Vec<SessionConfigOption>),
    Unknown,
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
            "user_message_chunk" => SessionUpdate::UserMessageChunk,
            "tool_call" => {
                let (_, diff_content, mime_types) = extract_tool_content(update.get("content"));
                SessionUpdate::ToolCall {
                    tool_call_id: str_field(update, "toolCallId").unwrap_or_default(),
                    title: resolve_tool_call_title(update).unwrap_or_else(|| "tool".to_string()),
                    kind: str_field(update, "kind"),
                    status: str_field(update, "status"),
                    raw_input: update.get("rawInput").cloned(),
                    raw_output: update.get("rawOutput").cloned(),
                    locations: extract_tool_locations(update.get("locations")),
                    diff_content,
                    mime_types,
                }
            }
            "tool_call_update" => {
                let (text_content, diff_content, mime_types) =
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
                    diff_content,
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
                    .map(|v| parse_config_options(v, "config_option_update"))
                    .unwrap_or_default();
                SessionUpdate::ConfigOptionUpdate(opts)
            }
            _ => SessionUpdate::Unknown,
        }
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
    update
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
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
) -> (Option<String>, Option<AcpDiffContent>, Vec<String>) {
    let Some(arr) = content.and_then(Value::as_array) else {
        return (None, None, Vec::new());
    };
    let mut parts = Vec::new();
    let mut diff_content = None;
    let mut mime_types = Vec::new();

    for item in arr {
        let item_type = item.get("type").and_then(Value::as_str);
        if item_type == Some("diff") {
            let path = str_field(item, "path").unwrap_or_else(|| "file".to_string());
            let old_text = str_field(item, "oldText");
            let new_text = str_field(item, "newText").unwrap_or_default();
            if diff_content.is_none() {
                diff_content = Some(AcpDiffContent {
                    path: path.clone(),
                    old_text,
                    new_text,
                });
            }
            parts.push(format!("[diff: {path}]"));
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
    (text, diff_content, mime_types)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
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
    #[serde(default)]
    pub session_id: Option<String>,
    pub tool_call: PermissionToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub session_id: Option<String>,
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

const MAX_RPC_ERROR_DATA_CHARS: usize = 240;

fn format_rpc_error_data(data: &Value) -> Option<String> {
    match data {
        Value::Null => None,
        Value::String(s) => {
            let clean = crate::sanitize::sanitize_single_line(s);
            (!clean.is_empty()).then(|| crate::util::truncate_chars(&clean, MAX_RPC_ERROR_DATA_CHARS))
        }
        other => {
            let serialized = serde_json::to_string(other).ok()?;
            let clean = crate::sanitize::sanitize_single_line(&serialized);
            (!clean.is_empty()).then(|| crate::util::truncate_chars(&clean, MAX_RPC_ERROR_DATA_CHARS))
        }
    }
}

#[derive(Debug, Clone)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl std::fmt::Display for JsonRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)?;
        if let Some(detail) = self.data.as_ref().and_then(format_rpc_error_data) {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

impl std::error::Error for JsonRpcError {}

#[derive(Debug, Clone)]
pub struct AcpRpcError {
    pub method: String,
    pub error: JsonRpcError,
}

impl std::fmt::Display for AcpRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed: {}", self.method, self.error)
    }
}

impl std::error::Error for AcpRpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

fn contains_auth_hint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("auth")
        || lower.contains("login")
        || lower.contains("log in")
        || lower.contains("sign in")
        || lower.contains("signin")
        || lower.contains("credential")
        || lower.contains("api key")
        || lower.contains("api_key")
}

fn json_value_has_auth_hint(val: &Value, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    match val {
        Value::String(s) => contains_auth_hint(s),
        Value::Array(arr) => arr
            .iter()
            .take(32)
            .any(|item| json_value_has_auth_hint(item, depth + 1)),
        Value::Object(map) => map.iter().take(32).any(|(k, v)| {
            (contains_auth_hint(k) && !matches!(v, Value::Bool(false) | Value::Null))
                || json_value_has_auth_hint(v, depth + 1)
        }),
        _ => false,
    }
}

/// Returns `true` when `err` represents an ACP `Authentication required` error.
pub fn is_auth_required_error(err: &anyhow::Error) -> bool {
    if let Some(rpc) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
    {
        if rpc.code == ACP_ERROR_AUTH_REQUIRED {
            return contains_auth_hint(&rpc.message)
                || rpc
                    .data
                    .as_ref()
                    .is_some_and(|d| json_value_has_auth_hint(d, 0));
        }
        return false;
    }
    err.to_string()
        .to_ascii_lowercase()
        .contains("authentication required")
}

/// Returns `true` when `err` represents an ACP `Resource not found` (`-32002`) error.
pub fn is_resource_not_found_error(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .is_some_and(|rpc| rpc.code == ACP_ERROR_RESOURCE_NOT_FOUND)
}

/// Returns `true` when `err` represents a JSON-RPC `Method not found` (`-32601`) error.
pub fn is_method_not_found_error(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .is_some_and(|rpc| rpc.code == JSON_RPC_METHOD_NOT_FOUND)
}

#[cfg(test)]
#[path = "../../tests/unit/acp_protocol.rs"]
mod tests;
