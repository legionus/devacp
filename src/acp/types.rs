// SPDX-License-Identifier: GPL-2.0-or-later

use crate::acp::elicitation::{ElicitationOutcome, ElicitationRequest};
use crate::sanitize::{sanitize_single_line, sanitize_terminal_text};
use crate::util::{truncate_chars, truncate_utf8_bytes};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use tokio::sync::oneshot;

/// ACP JSON-RPC error code: authentication is required before proceeding.
pub(crate) const ACP_ERROR_AUTH_REQUIRED: i64 = -32000;
/// ACP JSON-RPC error code: requested resource (e.g. session) was not found.
pub(crate) const ACP_ERROR_RESOURCE_NOT_FOUND: i64 = -32002;
/// ACP JSON-RPC error code: account quota or usage limit exceeded.
pub(crate) const ACP_ERROR_QUOTA_EXCEEDED: i64 = -32003;
/// ACP JSON-RPC error code: unsupported protocol version during `initialize`.
pub(crate) const ACP_ERROR_UNSUPPORTED_VERSION: i64 = -32022;
/// Standard JSON-RPC error code: requested method does not exist / is not supported.
pub(crate) const JSON_RPC_METHOD_NOT_FOUND: i64 = -32601;
/// LSP/ACP JSON-RPC error code: request cancelled by peer via `$/cancel_request`.
pub(crate) const JSON_RPC_REQUEST_CANCELLED: i64 = -32800;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct McpCapabilities {
    pub http: bool,
    pub sse: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PromptCapabilities {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionCapabilities {
    pub list: bool,
    pub fork: bool,
    pub resume: bool,
    pub close: bool,
    pub delete: bool,
    pub title: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentCapabilities {
    pub load_session: bool,
    pub mcp: McpCapabilities,
    pub prompt: PromptCapabilities,
    pub session: SessionCapabilities,
    pub quota: bool,
}

impl AgentCapabilities {
    pub(crate) fn summary_labels(&self) -> Vec<&'static str> {
        let checks = [
            (self.load_session, "loadSession"),
            (self.mcp.http, "mcp.http"),
            (self.mcp.sse, "mcp.sse"),
            (self.prompt.image, "prompt.image"),
            (self.prompt.audio, "prompt.audio"),
            (self.prompt.embedded_context, "prompt.embeddedContext"),
            (self.session.list, "session.list"),
            (self.session.fork, "session.fork"),
            (self.session.resume, "session.resume"),
            (self.session.close, "session.close"),
            (self.session.delete, "session.delete"),
            (self.session.title, "session.title"),
            (self.quota, "quota"),
        ];
        checks
            .into_iter()
            .filter_map(|(enabled, label)| enabled.then_some(label))
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum AuthMethodKind {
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
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal)
    }

    pub(crate) fn badge(&self) -> Option<String> {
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
pub(crate) struct AuthMethod {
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
pub(crate) enum AuthSelectionAction {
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

pub(crate) fn resolve_auth_action(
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

pub(crate) fn format_terminal_login_instruction(method_id: &str, agent_label: &str) -> String {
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
pub(crate) struct AgentInfo {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

impl AgentInfo {
    /// Preferred sanitized display name per ACP `Implementation`: uses `title`
    /// when non-empty after sanitization, otherwise falls back to `name`.
    pub(crate) fn display_name(&self) -> Option<String> {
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

#[derive(Debug, Clone)]
pub(crate) struct InitializeResult {
    pub protocol_version: u32,
    pub agent_info: Option<AgentInfo>,
    pub agent_capabilities: AgentCapabilities,
    pub auth_methods: Vec<AuthMethod>,
}

impl InitializeResult {
    pub(crate) fn supports_http_mcp(&self) -> bool {
        self.agent_capabilities.mcp.http
    }

    pub(crate) fn supports_load_session(&self) -> bool {
        self.agent_capabilities.load_session
    }

    pub(crate) fn supports_session_delete(&self) -> bool {
        self.agent_capabilities.session.delete
    }

    pub(crate) fn supports_session_close(&self) -> bool {
        self.agent_capabilities.session.close
    }

    pub(crate) fn supports_session_resume(&self) -> bool {
        self.agent_capabilities.session.resume
    }

    pub(crate) fn supports_session_title(&self) -> bool {
        self.agent_capabilities.session.title
    }

    pub(crate) fn supports_quota(&self) -> bool {
        self.agent_capabilities.quota
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpHttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpServerSpec {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
    },
    Http {
        name: String,
        url: String,
        headers: Vec<McpHttpHeader>,
    },
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelInfo {
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModeInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Discriminator for `SessionConfigOption.type` in the ACP wire protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ConfigOptionType {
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
pub(crate) enum ConfigOptionValue {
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
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            ConfigOptionValue::String(s) => Some(s),
            ConfigOptionValue::Bool(_) => None,
        }
    }

    /// Extract the value as a boolean, if it is one.
    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            ConfigOptionValue::Bool(b) => Some(*b),
            ConfigOptionValue::String(_) => None,
        }
    }
}

impl Serialize for ConfigOptionValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::String(s) => serializer.serialize_str(s),
            Self::Bool(b) => serializer.serialize_bool(*b),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionConfigOption {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub category: Option<String>,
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
    /// Human-readable option title for UI rendering, falling back to `id`.
    pub(crate) fn display_name(&self) -> &str {
        let name = self.name.trim();
        if !name.is_empty() { name } else { &self.id }
    }

    /// Flat iteration over select options, flattening `SessionConfigSelectGroup`s.
    pub(crate) fn select_options(&self) -> impl Iterator<Item = &SessionConfigSelectOption> {
        self.options.iter().flat_map(|entry| match entry {
            SessionConfigOptionEntry::Option(opt) => std::slice::from_ref(opt).iter(),
            SessionConfigOptionEntry::Group(group) => group.options.iter(),
        })
    }

    /// Whether this option is a boolean toggle.
    pub(crate) fn is_boolean(&self) -> bool {
        self.option_type == ConfigOptionType::Boolean
    }

    /// Extract selectable choices as `ModeInfo` entries.
    pub(crate) fn to_mode_infos(&self) -> Vec<ModeInfo> {
        self.select_options()
            .map(|c| ModeInfo {
                id: c.value.clone(),
                name: c.name.clone(),
                description: c.description.clone(),
            })
            .collect()
    }

    /// Extract selectable choices as `ModelInfo` entries.
    pub(crate) fn to_model_infos(&self) -> Vec<ModelInfo> {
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
pub(crate) fn find_select_config_option<'a>(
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
pub(crate) fn select_config_option_id<'a>(
    options: &'a [SessionConfigOption],
    category: &str,
) -> Option<&'a str> {
    find_select_config_option(options, category).map(|o| o.id.as_str())
}

/// A single selectable value of a `select`-type config option.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionConfigSelectOption {
    pub value: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub description: Option<String>,
}

/// A named group of select options (`SessionConfigSelectGroup` in the ACP spec).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionConfigSelectGroup {
    #[serde(default, deserialize_with = "deserialize_tolerant_opt_string")]
    pub group: Option<String>,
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
    pub(crate) fn display_name(&self) -> Option<&str> {
        let name = self.name.trim();
        if !name.is_empty() {
            return Some(name);
        }
        self.group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// One element of `SessionConfigOption.options`: either a flat option or a group.
#[derive(Debug, Clone)]
pub(crate) enum SessionConfigOptionEntry {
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

pub(crate) fn deserialize_config_options<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SessionConfigOption>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(parse_tolerant_vec(value, "session config options"))
}

/// Tolerant parse of a `configOptions` array: broken elements are skipped.
pub(crate) fn parse_config_options(value: &Value, context: &str) -> Vec<SessionConfigOption> {
    parse_tolerant_vec(value.clone(), context)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetSessionConfigOptionResult {
    #[serde(default, deserialize_with = "deserialize_config_options")]
    pub config_options: Vec<SessionConfigOption>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AvailableCommandInput {
    #[serde(default)]
    pub hint: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AvailableCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input: Option<AvailableCommandInput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionReplayFrom {
    Start,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionInitState {
    pub session_id: String,
    pub current_mode: String,
    pub available_modes: Vec<ModeInfo>,
    pub current_model: String,
    pub available_models: Vec<ModelInfo>,
    pub config_options: Vec<SessionConfigOption>,
    pub available_commands: Vec<AvailableCommand>,
}

pub(crate) fn parse_json_u64(v: &Value) -> Option<u64> {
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
pub(crate) struct PromptUsage {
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
    pub(crate) fn fallback_used_tokens(&self) -> Option<u64> {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub stop_reason: String,
    pub usage: Option<PromptUsage>,
}

/// Foreground session state reported by ACP v2 `session/update` (`state_update`).
#[derive(Debug, Clone)]
pub(crate) enum V2SessionState {
    Running,
    RequiresAction,
    Unknown,
    Idle {
        stop_reason: String,
        usage: Option<PromptUsage>,
        error: Option<JsonRpcError>,
    },
}

pub(crate) const MAX_PLAN_ENTRIES: usize = 500;
pub(crate) const MAX_PLAN_MARKDOWN_BYTES: usize = 256 * 1024;
pub(crate) const MAX_SESSION_PLANS: usize = 64;
const MAX_PLAN_ID_CHARS: usize = 128;
const MAX_PLAN_ENTRY_CHARS: usize = 1024;
const MAX_PLAN_STATUS_CHARS: usize = 64;
const MAX_PLAN_PATH_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PlanPriority {
    High,
    Medium,
    Low,
}

impl PlanPriority {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "med",
            Self::Low => "low",
        }
    }
}

fn deserialize_opt_plan_priority<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PlanPriority>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .map(str::trim)
        .and_then(|raw| match raw.to_ascii_lowercase().as_str() {
            "high" => Some(PlanPriority::High),
            "medium" | "med" => Some(PlanPriority::Medium),
            "low" => Some(PlanPriority::Low),
            _ => None,
        }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_plan_priority")]
    pub priority: Option<PlanPriority>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum PlanContent {
    Items {
        entries: Vec<PlanEntry>,
    },
    Markdown {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanUpdate {
    pub plan_id: String,
    pub content: PlanContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanState {
    pub plan_id: String,
    pub content: PlanContent,
    pub completed: bool,
}

pub(crate) fn normalize_plan_id(raw: &str) -> String {
    let clean = truncate_chars(sanitize_single_line(raw).trim(), MAX_PLAN_ID_CHARS);
    if clean.is_empty() {
        "default".to_string()
    } else {
        clean
    }
}

pub(crate) fn sanitize_plan_content(content: PlanContent) -> PlanContent {
    match content {
        PlanContent::Items { entries } => PlanContent::Items {
            entries: entries
                .into_iter()
                .take(MAX_PLAN_ENTRIES)
                .map(|e| PlanEntry {
                    content: truncate_chars(
                        &sanitize_single_line(&e.content),
                        MAX_PLAN_ENTRY_CHARS,
                    ),
                    status: e
                        .status
                        .as_deref()
                        .map(|s| truncate_chars(&sanitize_single_line(s), MAX_PLAN_STATUS_CHARS)),
                    priority: e.priority,
                })
                .collect(),
        },
        PlanContent::Markdown { content, path } => PlanContent::Markdown {
            content: truncate_utf8_bytes(
                &sanitize_terminal_text(&content),
                MAX_PLAN_MARKDOWN_BYTES,
            )
            .to_string(),
            path: path
                .as_deref()
                .map(|p| truncate_chars(sanitize_single_line(p).trim(), MAX_PLAN_PATH_CHARS))
                .filter(|p| !p.is_empty()),
        },
    }
}

fn is_empty_plan_content(content: &PlanContent) -> bool {
    match content {
        PlanContent::Items { entries } => entries.is_empty(),
        PlanContent::Markdown { content, path } => content.trim().is_empty() && path.is_none(),
    }
}

/// Apply a `PlanUpdate` into `plans`. Empty content marks an existing matching
/// plan as `completed` without wiping its entries/markdown so users can still
/// inspect it in the plan viewer modal. Returns `Some(plan_id)` when an active
/// plan was inserted or updated.
pub(crate) fn apply_plan_update(plans: &mut Vec<PlanState>, update: PlanUpdate) -> Option<String> {
    let plan_id = normalize_plan_id(&update.plan_id);
    let content = sanitize_plan_content(update.content);
    let existing = plans.iter_mut().find(|p| p.plan_id == plan_id);

    if is_empty_plan_content(&content) {
        if let Some(plan) = existing {
            plan.completed = true;
        }
        return None;
    }

    if let Some(plan) = existing {
        plan.content = content;
        plan.completed = false;
        return Some(plan_id);
    }

    while plans.len() >= MAX_SESSION_PLANS {
        let evict_idx = plans.iter().position(|p| p.completed).unwrap_or(0);
        plans.remove(evict_idx);
    }
    plans.push(PlanState {
        plan_id: plan_id.clone(),
        content,
        completed: false,
    });
    Some(plan_id)
}

/// Mark the plan matching `plan_id` as completed while keeping its content for
/// inspection in the plan viewer modal.
pub(crate) fn apply_plan_removed(plans: &mut [PlanState], plan_id: &str) {
    let norm = normalize_plan_id(plan_id);
    if let Some(plan) = plans.iter_mut().find(|p| p.plan_id == norm) {
        plan.completed = true;
    }
}

fn parse_markdown_checkbox_prefix(trimmed: &str) -> Option<(bool, &str)> {
    if let Some(rest) = trimmed
        .strip_prefix("- [x]")
        .or_else(|| trimmed.strip_prefix("- [X]"))
        .or_else(|| trimmed.strip_prefix("* [x]"))
        .or_else(|| trimmed.strip_prefix("* [X]"))
    {
        return Some((true, rest.trim()));
    }
    if let Some(rest) = trimmed
        .strip_prefix("- [ ]")
        .or_else(|| trimmed.strip_prefix("* [ ]"))
    {
        return Some((false, rest.trim()));
    }
    None
}

impl PlanState {
    pub(crate) fn progress_counts(&self) -> Option<(usize, usize)> {
        match &self.content {
            PlanContent::Items { entries } => {
                let done = entries
                    .iter()
                    .filter(|e| e.status.as_deref() == Some("completed"))
                    .count();
                Some((done, entries.len()))
            }
            PlanContent::Markdown { content, .. } => {
                let mut done = 0usize;
                let mut total = 0usize;
                for line in content.lines() {
                    if let Some((is_done, _)) = parse_markdown_checkbox_prefix(line.trim()) {
                        total += 1;
                        if is_done {
                            done += 1;
                        }
                    }
                }
                (total > 0).then_some((done, total))
            }
        }
    }

    pub(crate) fn display_title(&self) -> String {
        if let PlanContent::Markdown { path: Some(p), .. } = &self.content {
            let base = std::path::Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(p.as_str());
            return base.to_string();
        }
        if self.plan_id != "default" {
            self.plan_id.clone()
        } else {
            "Plan".to_string()
        }
    }

    pub(crate) fn current_step_preview(&self) -> Option<(Option<&'static str>, String)> {
        match &self.content {
            PlanContent::Items { entries } => {
                let entry = entries
                    .iter()
                    .find(|e| e.status.as_deref() == Some("in_progress"))
                    .or_else(|| {
                        entries
                            .iter()
                            .find(|e| e.status.as_deref() != Some("completed"))
                    })
                    .or_else(|| entries.last())?;
                let mark = match entry.status.as_deref() {
                    Some("completed") => "[x]",
                    Some("in_progress") => "[~]",
                    _ => "[ ]",
                };
                Some((Some(mark), entry.content.clone()))
            }
            PlanContent::Markdown { content, path } => {
                let mut first_non_empty: Option<String> = None;
                for line in content.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some((false, rest)) = parse_markdown_checkbox_prefix(trimmed)
                        && !rest.is_empty()
                    {
                        return Some((Some("[ ]"), rest.to_string()));
                    }
                    if first_non_empty.is_none() {
                        let stripped = trimmed.trim_start_matches('#').trim();
                        if !stripped.is_empty() {
                            first_non_empty = Some(stripped.to_string());
                        }
                    }
                }
                if let Some(line) = first_non_empty {
                    return Some((None, line));
                }
                path.as_deref().map(|p| {
                    let base = std::path::Path::new(p)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(p);
                    (None, base.to_string())
                })
            }
        }
    }

    pub(crate) fn copyable_text(&self) -> String {
        match &self.content {
            PlanContent::Items { entries } => entries
                .iter()
                .map(|e| {
                    let mark = match e.status.as_deref() {
                        Some("completed") => "[x]",
                        Some("in_progress") => "[~]",
                        _ => "[ ]",
                    };
                    match e.priority {
                        Some(p) => format!("{mark} [{}] {}", p.label(), e.content),
                        None => format!("{mark} {}", e.content),
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            PlanContent::Markdown { content, path } => {
                if let Some(p) = path {
                    format!("# {p}\n\n{content}")
                } else {
                    content.clone()
                }
            }
        }
    }
}

/// Format a monetary amount with a currency code or symbol.
pub(crate) fn format_currency_amount(amount: f64, currency: &str) -> String {
    let cur = crate::sanitize::sanitize_single_line(currency);
    let cur_trim = cur.trim();
    let formatted_amount = if amount > 0.0 && amount < 0.01 {
        format!("{amount:.4}")
    } else {
        format!("{amount:.2}")
    };
    if cur_trim.eq_ignore_ascii_case("USD") || cur_trim == "$" || cur_trim.is_empty() {
        format!("${formatted_amount}")
    } else {
        format!("{formatted_amount} {cur_trim}")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UsageCost {
    pub amount: f64,
    pub currency: String,
}

impl UsageCost {
    pub(crate) fn format_compact(&self) -> String {
        format_currency_amount(self.amount, &self.currency)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QuotaMeter {
    pub id: String,
    pub label: String,
    pub used_percent: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub unit: Option<String>,
    pub currency: Option<String>,
    pub window: Option<String>,
    pub resets_at: Option<String>,
    pub status: Option<String>,
}

impl QuotaMeter {
    pub(crate) fn effective_used_percent(&self) -> Option<f64> {
        if let Some(pct) = self.used_percent {
            return Some(pct.clamp(0.0, 100.0));
        }
        if let (Some(used), Some(limit)) = (self.used, self.limit)
            && limit > 0.0
        {
            return Some(((used / limit) * 100.0).clamp(0.0, 100.0));
        }
        if let (Some(remaining), Some(limit)) = (self.remaining, self.limit)
            && limit > 0.0
        {
            return Some((((limit - remaining) / limit) * 100.0).clamp(0.0, 100.0));
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QuotaPool {
    pub id: String,
    pub label: String,
    pub meters: Vec<QuotaMeter>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct QuotaSnapshot {
    pub pools: Vec<QuotaPool>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RateLimitInfo {
    pub kind: String,
    pub status: Option<String>,
    pub utilization: Option<f64>,
    pub resets_at: Option<String>,
    pub using_overage: Option<bool>,
    pub overage_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuotaExceededInfo {
    pub message: String,
    pub pool_id: Option<String>,
    pub meter_id: Option<String>,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PromptAnnotations {
    pub audience: Option<Vec<String>>,
    pub priority: Option<f64>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EmbeddedResourceContent {
    Text {
        uri: String,
        mime_type: Option<String>,
        text: String,
    },
    Blob {
        uri: String,
        mime_type: Option<String>,
        blob: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PromptBlock {
    Text {
        text: String,
        annotations: Option<PromptAnnotations>,
    },
    ResourceLink {
        name: String,
        uri: String,
        mime_type: Option<String>,
        title: Option<String>,
        description: Option<String>,
        size: Option<u64>,
        annotations: Option<PromptAnnotations>,
    },
    EmbeddedResource {
        resource: EmbeddedResourceContent,
        annotations: Option<PromptAnnotations>,
    },
    Image {
        data: String,
        mime_type: String,
        uri: Option<String>,
        annotations: Option<PromptAnnotations>,
    },
    Audio {
        data: String,
        mime_type: String,
        annotations: Option<PromptAnnotations>,
    },
}

impl PromptBlock {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            annotations: None,
        }
    }
}

/// Drop prompt content blocks whose types are not enabled in `caps`, returning
/// the kept blocks alongside human-readable drop reasons.
pub(crate) fn filter_prompt_blocks_for_capabilities(
    blocks: Vec<PromptBlock>,
    caps: &PromptCapabilities,
) -> (Vec<PromptBlock>, Vec<String>) {
    let mut kept = Vec::with_capacity(blocks.len());
    let mut dropped = Vec::new();
    for block in blocks {
        match &block {
            PromptBlock::Image { .. } if !caps.image => {
                dropped.push("image block skipped (agent lacks prompt.image)".to_string());
            }
            PromptBlock::Audio { .. } if !caps.audio => {
                dropped.push("audio block skipped (agent lacks prompt.audio)".to_string());
            }
            PromptBlock::EmbeddedResource { .. } if !caps.embedded_context => {
                dropped.push(
                    "embedded resource skipped (agent lacks prompt.embeddedContext)".to_string(),
                );
            }
            _ => kept.push(block),
        }
    }
    (kept, dropped)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolCallLocation {
    pub path: String,
    pub line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AcpDiffContent {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeSeverity {
    Info,
    Warning,
    Error,
    Other,
}

#[derive(Debug, Clone)]
pub(crate) enum SessionUpdate {
    AgentMessageChunk(String),
    AgentMessageChunkWithId {
        message_id: String,
        text: String,
    },
    AgentThoughtChunk(String),
    AgentThoughtChunkWithId {
        message_id: String,
        text: String,
    },
    AgentMessageUpsert {
        message_id: String,
        text: String,
    },
    AgentThoughtUpsert {
        message_id: String,
        text: String,
    },
    UserMessageChunk,
    UserMessageUpsert {
        message_id: String,
        text: String,
    },
    SessionNotice {
        title: String,
        severity: NoticeSeverity,
        description: Option<String>,
    },
    Compaction {
        status: Option<String>,
        summary: Option<String>,
        error: Option<String>,
    },
    ReplayComplete,
    ToolCall {
        tool_call_id: String,
        title: String,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        text_content: Option<String>,
        locations: Vec<ToolCallLocation>,
        diffs: Vec<AcpDiffContent>,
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
        diffs: Vec<AcpDiffContent>,
        mime_types: Vec<String>,
    },
    PlanUpdate(PlanUpdate),
    PlanRemoved {
        plan_id: String,
    },
    UsageUpdate {
        used: Option<u64>,
        size: Option<u64>,
        cost: Option<UsageCost>,
        rate_limits: Vec<RateLimitInfo>,
    },
    AvailableCommandsUpdate(Vec<AvailableCommand>),
    SessionInfoUpdate {
        /// `None` = absent from payload, `Some(None)` = explicit `null`, `Some(Some(s))` = string value.
        title: Option<Option<String>>,
        updated_at: Option<String>,
    },
    CurrentModeUpdate {
        current_mode_id: String,
    },
    ConfigOptionUpdate(Vec<SessionConfigOption>),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Unknown(String),
}

impl PermissionOptionKind {
    pub(crate) fn is_allow(&self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways)
    }

    pub(crate) fn is_reject(&self) -> bool {
        matches!(self, Self::RejectOnce | Self::RejectAlways)
    }

    pub(crate) fn marker(&self) -> &'static str {
        match self {
            Self::AllowOnce => "[+]",
            Self::AllowAlways => "[++]",
            Self::RejectOnce => "[x]",
            Self::RejectAlways => "[xx]",
            Self::Unknown(_) => "[*]",
        }
    }

    pub(crate) fn badge(&self) -> Option<String> {
        match self {
            Self::Unknown(raw) => {
                let clean = crate::sanitize::sanitize_single_line(raw);
                let trimmed = clean.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        }
    }
}

fn deserialize_opt_permission_option_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PermissionOptionKind>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value.as_str().map(str::trim) {
        None | Some("") => None,
        Some("allow_once") => Some(PermissionOptionKind::AllowOnce),
        Some("allow_always") => Some(PermissionOptionKind::AllowAlways),
        Some("reject_once") => Some(PermissionOptionKind::RejectOnce),
        Some("reject_always") => Some(PermissionOptionKind::RejectAlways),
        Some(other) => Some(PermissionOptionKind::Unknown(other.to_string())),
    })
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionOption {
    pub option_id: String,
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_opt_permission_option_kind")]
    pub kind: Option<PermissionOptionKind>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PermissionToolCall {
    pub tool_call_id: Option<String>,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub raw_input: Option<Value>,
    pub locations: Vec<ToolCallLocation>,
    pub text_content: Option<String>,
    pub diffs: Vec<AcpDiffContent>,
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionRequest {
    pub session_id: Option<String>,
    pub tool_call: PermissionToolCall,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone)]
pub(crate) enum PermissionOutcome {
    Selected(String),
    Cancelled,
}

#[derive(Debug)]
pub(crate) enum AcpEvent {
    SessionUpdate {
        session_id: Option<String>,
        update: SessionUpdate,
    },
    PermissionRequest {
        req: PermissionRequest,
        reply: oneshot::Sender<PermissionOutcome>,
    },
    ElicitationRequest {
        req: ElicitationRequest,
        reply: oneshot::Sender<ElicitationOutcome>,
    },
    ElicitationComplete {
        elicitation_id: String,
    },
    TurnFinished {
        session_id: String,
        result: anyhow::Result<TurnOutcome, String>,
    },
    AuthFinished {
        method_id: String,
        result: anyhow::Result<(), String>,
    },
    QuotaStatusUpdate(QuotaSnapshot),
    QuotaStatusResult(anyhow::Result<QuotaSnapshot, String>),
    QuotaExceeded(QuotaExceededInfo),
    RateLimitUpdate(Vec<RateLimitInfo>),
    StderrLine(String),
    AgentExited {
        reason: Option<String>,
    },
}

const MAX_RPC_ERROR_DATA_CHARS: usize = 240;

fn format_rpc_error_data(data: &Value) -> Option<String> {
    match data {
        Value::Null => None,
        Value::String(s) => {
            let clean = crate::sanitize::sanitize_single_line(s);
            (!clean.is_empty())
                .then(|| crate::util::truncate_chars(&clean, MAX_RPC_ERROR_DATA_CHARS))
        }
        other => {
            let serialized = serde_json::to_string(other).ok()?;
            let clean = crate::sanitize::sanitize_single_line(&serialized);
            (!clean.is_empty())
                .then(|| crate::util::truncate_chars(&clean, MAX_RPC_ERROR_DATA_CHARS))
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct JsonRpcError {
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
pub(crate) struct AcpRpcError {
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
pub(crate) fn is_auth_required_error(err: &anyhow::Error) -> bool {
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
pub(crate) fn is_resource_not_found_error(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .is_some_and(|rpc| rpc.code == ACP_ERROR_RESOURCE_NOT_FOUND)
}

/// Returns `true` when `err` represents a JSON-RPC `Method not found` (`-32601`) error.
pub(crate) fn is_method_not_found_error(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<JsonRpcError>())
        .is_some_and(|rpc| rpc.code == JSON_RPC_METHOD_NOT_FOUND)
}
