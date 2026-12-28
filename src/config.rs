// SPDX-License-Identifier: GPL-2.0-or-later

use crate::agents::build_config::AgentBuildConfig;
use crate::keybindings::KeyMap;
use crate::loop_guard::LoopGuardConfig;
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::DEFAULT_RC;
use crate::rc::commands::CommandTable;
use crate::rc::parser::{eval_rc_file, eval_rc_str};
use crate::refs::{RefRepoConfig, RefRepoRegistry, validate_ref_name};
use crate::repo::RepoContext;
use crate::sandbox::{
    PrepareStep, SandboxConfig, SandboxDriverKind, SandboxShell, validate_prepare_commands,
};
use crate::skills::SkillRegistry;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::util::xdg_path;
use crate::validate::{
    expand_tilde_path, is_valid_env_var_name, normalize_http_url, validate_env_map,
    validate_host_bind_path, validate_identifier, validate_no_control_chars, validate_safe_token,
    validate_temperature, validate_thinking_level,
};
use anyhow::{Context, Result, anyhow};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MessageFormat {
    #[default]
    Markdown,
    Raw,
}

impl MessageFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Raw => "raw",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "raw" | "plain" | "text" => Ok(Self::Raw),
            other => Err(anyhow!(
                "Invalid message format '{other}': expected 'markdown' or 'raw'"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PlanBannerMode {
    #[default]
    Compact,
    Expanded,
    Hidden,
}

impl PlanBannerMode {
    pub(crate) fn cycle(self) -> Self {
        match self {
            Self::Compact => Self::Expanded,
            Self::Expanded => Self::Hidden,
            Self::Hidden => Self::Compact,
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" => Ok(Self::Compact),
            "expanded" | "expand" => Ok(Self::Expanded),
            "hidden" | "hide" | "off" => Ok(Self::Hidden),
            other => Err(anyhow!(
                "Invalid plan banner mode '{other}': expected 'compact', 'expanded', or 'hidden'"
            )),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Expanded => "expanded",
            Self::Hidden => "hidden",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NotifyMode {
    #[default]
    Off,
    Bel,
    Osc9,
    Osc777,
}

impl NotifyMode {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Ok(Self::Off),
            "bel" | "bell" => Ok(Self::Bel),
            "osc9" => Ok(Self::Osc9),
            "osc777" => Ok(Self::Osc777),
            other => Err(anyhow!(
                "Invalid notify_mode '{other}': expected 'off', 'bel', 'osc9', or 'osc777'"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AgentRuntime {
    #[default]
    Host,
    Podman,
    Ssh,
    Ollama,
}

impl AgentRuntime {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Podman => "podman",
            Self::Ssh => "ssh",
            Self::Ollama => "ollama",
        }
    }
}

/// Configuration options specific to `runtime = "ollama"` agents launched via
/// the native `devacp-provider-ollama` ACP provider binary.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct OllamaAgentConfig {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub num_ctx: Option<u32>,
    #[serde(default)]
    pub thinking: Option<String>,
    #[serde(default)]
    pub keep_alive: Option<String>,
    #[serde(default)]
    pub temperature: Option<String>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub api_key_env: Option<String>,
}

impl OllamaAgentConfig {
    pub(crate) fn validate(&self, agent_name: &str) -> Result<()> {
        if let Some(url) = self.url.as_deref() {
            normalize_http_url(url, &format!("url of agent '{agent_name}'"))?;
        }
        if let Some(model) = self.model.as_deref() {
            if model.trim().is_empty() {
                return Err(anyhow!("model of agent '{agent_name}' cannot be empty"));
            }
            validate_no_control_chars(model, &format!("model of agent '{agent_name}'"))?;
        }
        if let Some(ctx) = self.num_ctx
            && ctx == 0
        {
            return Err(anyhow!("num_ctx of agent '{agent_name}' must be > 0"));
        }
        if let Some(steps) = self.max_steps
            && steps == 0
        {
            return Err(anyhow!("max_steps of agent '{agent_name}' must be > 0"));
        }
        if let Some(thinking) = self.thinking.as_deref() {
            validate_thinking_level(thinking)?;
        }
        if let Some(keep_alive) = self.keep_alive.as_deref() {
            validate_safe_token(keep_alive, &format!("keep_alive of agent '{agent_name}'"))?;
        }
        if let Some(temp_raw) = self.temperature.as_deref() {
            let parsed = temp_raw
                .trim()
                .parse::<f32>()
                .map_err(|_| anyhow!("Invalid temperature '{temp_raw}' in agent '{agent_name}'"))?;
            validate_temperature(parsed, &format!("temperature of agent '{agent_name}'"))?;
        }
        if let Some(var_name) = self.api_key_env.as_deref()
            && !is_valid_env_var_name(var_name)
        {
            return Err(anyhow!(
                "Invalid api_key_env variable name '{var_name}' in agent '{agent_name}'"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentDirMount {
    pub path: PathBuf,
    pub read_only: bool,
}

fn validate_home_relative_dir_path(path: &Path, label: &str) -> Result<()> {
    let raw = path
        .to_str()
        .ok_or_else(|| anyhow!("{label} must be valid UTF-8"))?;
    if raw.trim().is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    validate_no_control_chars(raw, label)?;
    if raw.contains(':') || raw.contains(',') {
        return Err(anyhow!("{label} ('{raw}') must not contain ':' or ','"));
    }
    if path.is_absolute() {
        return Err(anyhow!(
            "{label} ('{raw}') must be relative to the user's home directory"
        ));
    }

    let mut normal_comps: Vec<&str> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| anyhow!("{label} contains non-UTF-8 component"))?;
                normal_comps.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(anyhow!(
                    "{label} ('{raw}') must stay within the home directory without '..' or root components"
                ));
            }
        }
    }

    if normal_comps.is_empty() {
        return Err(anyhow!("{label} ('{raw}') cannot refer to '.'"));
    }

    const FORBIDDEN_TOP_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".kube", ".docker", ".git"];
    let first_forbidden = normal_comps
        .first()
        .is_some_and(|top| FORBIDDEN_TOP_DIRS.contains(top));
    let podman_config = matches!(normal_comps.as_slice(), [".config", "containers", ..]);
    if first_forbidden || podman_config || normal_comps.contains(&".git") {
        return Err(anyhow!(
            "{label} ('{raw}') points to a forbidden sensitive host directory"
        ));
    }

    Ok(())
}

impl AgentDirMount {
    fn validate(&self, agent_name: &str) -> Result<()> {
        validate_home_relative_dir_path(&self.path, &format!("dir entry in agent '{agent_name}'"))
    }
}

impl Serialize for AgentDirMount {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if !self.read_only {
            serializer.serialize_str(&self.path.to_string_lossy())
        } else {
            let mut map = serializer.serialize_map(Some(2))?;
            map.serialize_entry("path", &self.path)?;
            map.serialize_entry("read_only", &self.read_only)?;
            map.end()
        }
    }
}

impl<'de> Deserialize<'de> for AgentDirMount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct AgentDirMountVisitor;

        impl<'de> Visitor<'de> for AgentDirMountVisitor {
            type Value = AgentDirMount;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a relative path string or { path, read_only } table")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(AgentDirMount {
                    path: PathBuf::from(v),
                    read_only: false,
                })
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut path: Option<PathBuf> = None;
                let mut read_only = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "path" => {
                            if path.is_some() {
                                return Err(de::Error::duplicate_field("path"));
                            }
                            path = Some(map.next_value()?);
                        }
                        "read_only" => {
                            read_only = map.next_value()?;
                        }
                        other => {
                            return Err(de::Error::unknown_field(other, &["path", "read_only"]));
                        }
                    }
                }
                let path = path.ok_or_else(|| de::Error::missing_field("path"))?;
                Ok(AgentDirMount { path, read_only })
            }
        }

        deserializer.deserialize_any(AgentDirMountVisitor)
    }
}

/// Trusted per-repository project profile (`project <name> { ... }` in `devacprc`
/// or sourced `projects/*.rc`). Allows binding a repository (and its linked git
/// worktrees) to defaults, a sandbox, reference trees, and `prepare` commands.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ProjectConfig {
    pub path: PathBuf,
    #[serde(default)]
    pub default_agent: Option<String>,
    #[serde(default)]
    pub mcp_access: Option<McpAccessMode>,
    #[serde(default)]
    pub message_format: Option<MessageFormat>,
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default)]
    pub sandbox_shell: Option<SandboxShell>,
    #[serde(default)]
    pub commit_changes: Option<bool>,
    #[serde(default)]
    pub prepare_timeout_sec: Option<u64>,
    #[serde(default)]
    pub sandbox_prepare: Vec<PrepareStep>,
    #[serde(default)]
    pub sandbox_allow_commands: Vec<Vec<String>>,
    #[serde(default)]
    pub skills_dir: Option<PathBuf>,
    #[serde(default)]
    pub refs: BTreeMap<String, RefRepoConfig>,
}

impl ProjectConfig {
    pub(crate) fn validate(
        &self,
        name: &str,
        sandboxes: &BTreeMap<String, SandboxConfig>,
    ) -> Result<()> {
        validate_identifier(name, "Project name")?;
        let raw_path = self
            .path
            .to_str()
            .ok_or_else(|| anyhow!("Path of project '{name}' must be valid UTF-8"))?;
        if raw_path.trim().is_empty() {
            return Err(anyhow!("Path of project '{name}' cannot be empty"));
        }
        validate_no_control_chars(raw_path, &format!("path of project '{name}'"))?;

        if let Some(agent) = self.default_agent.as_deref() {
            validate_identifier(agent, &format!("default_agent of project '{name}'"))?;
        }

        if let Some(sh) = self.sandbox_shell.as_ref() {
            sh.validate(&format!("sandbox_shell of project '{name}'"))?;
        }
        validate_prepare_commands(
            &self.sandbox_prepare,
            &format!("sandbox_prepare of project '{name}'"),
        )?;
        validate_sandbox_allow_commands(
            &self.sandbox_allow_commands,
            &format!("sandbox_allow_commands of project '{name}'"),
        )?;
        for (ref_name, ref_cfg) in &self.refs {
            validate_ref_name(ref_name)?;
            if let Some(desc) = ref_cfg.description.as_deref() {
                validate_no_control_chars(desc, &format!("description of ref '{ref_name}'"))?;
            }
        }
        if let Some(skills_dir) = self.skills_dir.as_deref() {
            validate_host_bind_path(skills_dir, &format!("skills_dir of project '{name}'"))?;
        }

        if let Some(sname) = self.sandbox.as_deref() {
            let cfg = sandboxes
                .get(sname)
                .ok_or_else(|| anyhow!("Project '{name}' references unknown sandbox '{sname}'"))?;
            if cfg.driver == SandboxDriverKind::Local
                && (!self.sandbox_prepare.is_empty() || self.sandbox_shell.is_some())
            {
                return Err(anyhow!(
                    "Project '{name}' sets sandbox_prepare/sandbox_shell on local sandbox '{sname}' (only podman, ssh, or qemu allow prepare commands)"
                ));
            }
            if cfg.driver == SandboxDriverKind::Ssh
                && self.sandbox_prepare.iter().any(|s| s.user.is_root())
            {
                return Err(anyhow!(
                    "Project '{name}' sets 'prepare root' on SSH sandbox '{sname}' (SSH sandboxes only support 'prepare user')"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AgentPreset {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub runtime: AgentRuntime,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub login_args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub dirs: Vec<AgentDirMount>,
    #[serde(default)]
    pub skill_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub message_format: Option<MessageFormat>,
    #[serde(default)]
    pub acp_version: Option<u32>,
    #[serde(default)]
    pub ollama: OllamaAgentConfig,
}

impl AgentPreset {
    pub(crate) fn host(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            description: None,
            runtime: AgentRuntime::Host,
            image: None,
            host: None,
            command: command.into(),
            args,
            login_args: Vec::new(),
            env: HashMap::new(),
            dirs: Vec::new(),
            skill_dirs: Vec::new(),
            network: None,
            message_format: None,
            acp_version: None,
            ollama: OllamaAgentConfig::default(),
        }
    }

    pub(crate) fn validate(&self, name: &str) -> Result<()> {
        validate_no_control_chars(&self.command, &format!("command of agent '{name}'"))?;
        if let Some(ver) = self.acp_version
            && crate::acp::AcpVersion::from_u32(ver).is_none()
        {
            return Err(anyhow!(
                "Invalid acp_version '{ver}' for agent '{name}': expected 1 or 2"
            ));
        }
        for arg in &self.args {
            validate_no_control_chars(arg, &format!("argument of agent '{name}'"))?;
        }
        for arg in &self.login_args {
            validate_no_control_chars(arg, &format!("login argument of agent '{name}'"))?;
        }
        validate_env_map(&self.env, &format!("agent '{name}'"))?;

        match self.runtime {
            AgentRuntime::Podman => {
                if self.host.is_some() {
                    return Err(anyhow!(
                        "Agent '{name}' with runtime = \"podman\" cannot set SSH 'host'"
                    ));
                }
                let image = self.image.as_deref().ok_or_else(|| {
                    anyhow!("Agent '{name}' with runtime = \"podman\" must specify 'image'")
                })?;
                validate_safe_token(image, &format!("image of agent '{name}'"))?;
                if let Some(net) = self.network.as_deref() {
                    validate_safe_token(net, &format!("network of agent '{name}'"))?;
                }
                for dir in &self.dirs {
                    dir.validate(name)?;
                }
                for skill_dir in &self.skill_dirs {
                    validate_home_relative_dir_path(
                        skill_dir,
                        &format!("skill-dirs entry in agent '{name}'"),
                    )?;
                }
            }
            AgentRuntime::Ssh => {
                if self.command.trim().is_empty() {
                    return Err(anyhow!("Agent '{name}' command cannot be empty"));
                }
                if self.image.is_some()
                    || !self.dirs.is_empty()
                    || !self.skill_dirs.is_empty()
                    || self.network.is_some()
                {
                    tracing::warn!(
                        "Agent '{name}' with runtime = \"ssh\" ignores podman fields (image, dirs, skill_dirs, network)"
                    );
                }
                let host = self.host.as_deref().ok_or_else(|| {
                    anyhow!("Agent '{name}' with runtime = \"ssh\" must specify 'host'")
                })?;
                validate_safe_token(host, &format!("host of agent '{name}'"))?;
            }
            AgentRuntime::Host => {
                if self.command.trim().is_empty() {
                    return Err(anyhow!("Agent '{name}' command cannot be empty"));
                }
                for dir in &self.dirs {
                    dir.validate(name)?;
                }
                for skill_dir in &self.skill_dirs {
                    validate_home_relative_dir_path(
                        skill_dir,
                        &format!("skill-dirs entry in agent '{name}'"),
                    )?;
                }
                if self.image.is_some()
                    || self.network.is_some()
                    || self.host.is_some()
                    || !self.skill_dirs.is_empty()
                {
                    tracing::warn!(
                        "Agent '{name}' with runtime = \"host\" ignores podman/ssh fields (image, network, host, skill_dirs)"
                    );
                }
            }
            AgentRuntime::Ollama => {
                self.ollama.validate(name)?;
                if self.image.is_some()
                    || self.network.is_some()
                    || self.host.is_some()
                    || !self.dirs.is_empty()
                    || !self.skill_dirs.is_empty()
                {
                    tracing::warn!(
                        "Agent '{name}' with runtime = \"ollama\" ignores podman/ssh fields (image, network, host, dirs, skill_dirs)"
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum McpTransportMode {
    #[default]
    Auto,
    Http,
    Stdio,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum McpAccessMode {
    #[default]
    #[value(name = "readonly")]
    ReadOnly,
    Edit,
}

impl McpAccessMode {
    pub(crate) fn as_short_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "ro",
            Self::Edit => "edit",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum McpIsolateMode {
    Off,
    #[default]
    Auto,
    Podman,
}

impl McpIsolateMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Podman => "podman",
        }
    }

    pub(crate) fn parse_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            "podman" => Ok(Self::Podman),
            other => Err(anyhow!(
                "Invalid value '{other}' for option 'mcp_isolate': expected 'off', 'auto', or 'podman'"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct McpConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub transport: McpTransportMode,
    #[serde(default)]
    pub access: McpAccessMode,
    #[serde(default = "default_mcp_bind")]
    pub bind: String,
    #[serde(default)]
    pub advertise_url: Option<String>,
    #[serde(default)]
    pub isolate: McpIsolateMode,
    #[serde(default)]
    pub isolate_image: Option<String>,
    #[serde(default = "default_max_search_matches")]
    pub max_search_matches: usize,
    #[serde(default = "default_max_tree_entries")]
    pub max_tree_entries: usize,
}

fn default_true() -> bool {
    true
}

fn default_mcp_bind() -> String {
    "127.0.0.1:0".to_string()
}

fn default_max_search_matches() -> usize {
    50
}

fn default_max_tree_entries() -> usize {
    200
}

fn default_max_replay_bytes() -> usize {
    16 * 1024
}

fn default_max_memories_per_repo() -> usize {
    500
}

fn default_max_memory_bytes() -> usize {
    16 * 1024
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct MemoryConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_agent_write: bool,
    #[serde(default = "default_max_memories_per_repo")]
    pub max_memories_per_repo: usize,
    #[serde(default = "default_max_memory_bytes")]
    pub max_memory_bytes: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_agent_write: true,
            max_memories_per_repo: default_max_memories_per_repo(),
            max_memory_bytes: default_max_memory_bytes(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SessionsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub db_path: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub delete_agent_session_on_exit: bool,
    #[serde(default = "default_max_replay_bytes")]
    pub max_replay_bytes: usize,
}

impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            db_path: None,
            delete_agent_session_on_exit: true,
            max_replay_bytes: default_max_replay_bytes(),
        }
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            transport: McpTransportMode::Auto,
            access: McpAccessMode::ReadOnly,
            bind: default_mcp_bind(),
            advertise_url: None,
            isolate: McpIsolateMode::Auto,
            isolate_image: None,
            max_search_matches: default_max_search_matches(),
            max_tree_entries: default_max_tree_entries(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClipboardCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ClipboardCommand {
    pub(crate) fn parse_str(raw: &str) -> Result<Self> {
        let (program, args) = parse_command_words(raw, "Clipboard command")?;
        Ok(Self { program, args })
    }

    pub(crate) fn from_parts(mut parts: Vec<String>) -> Result<Self> {
        if parts.is_empty() {
            return Err(anyhow!("Clipboard command cannot be empty"));
        }
        for part in &parts {
            validate_no_control_chars(part, "Clipboard command")?;
        }
        let program = parts.remove(0);
        if program.trim().is_empty() {
            return Err(anyhow!("Clipboard command program cannot be empty"));
        }
        Ok(Self {
            program,
            args: parts,
        })
    }
}

impl Serialize for ClipboardCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if self.args.is_empty() {
            serializer.serialize_str(&self.program)
        } else {
            let mut parts = Vec::with_capacity(1 + self.args.len());
            parts.push(self.program.as_str());
            parts.extend(self.args.iter().map(String::as_str));
            parts.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for ClipboardCommand {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ClipboardCommandVisitor;

        impl<'de> Visitor<'de> for ClipboardCommandVisitor {
            type Value = ClipboardCommand;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a command string or non-empty list of command arguments")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                ClipboardCommand::parse_str(v).map_err(de::Error::custom)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut parts = Vec::new();
                while let Some(elem) = seq.next_element::<String>()? {
                    parts.push(elem);
                }
                ClipboardCommand::from_parts(parts).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(ClipboardCommandVisitor)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AppConfig {
    pub default_agent: Option<String>,
    pub message_format: MessageFormat,
    pub plan_banner_mode: PlanBannerMode,
    /// Maximum inline diff/content lines rendered for `repo_edit`
    /// (`edit`/`write`; `0` = show all lines).
    pub edit_preview_lines: usize,
    /// Maximum inline match lines rendered for `repo_search` (`0` = show all matches).
    pub search_preview_lines: usize,
    pub clipboard_command: Option<ClipboardCommand>,
    pub show_thoughts: bool,
    pub collapse_tools: bool,
    pub notify_mode: NotifyMode,
    pub window_title: bool,
    pub mouse: bool,
    pub mcp: McpConfig,
    pub loop_guard: LoopGuardConfig,
    pub keymap: KeyMap,
    pub commands: CommandTable,
    pub theme: Theme,
    pub status_bar: StatusBarConfig,
    pub sessions: SessionsConfig,
    pub memory: MemoryConfig,
    /// Agent presets discovered from agents directories (not part of the main config).
    pub agents: HashMap<String, AgentPreset>,
    pub default_sandbox: Option<String>,
    /// Program (absolute path or name) of the shell started by `/shell` in the
    /// TUI and `devacp sandbox shell`. When unset, the guest's `$SHELL`
    /// (falling back to `/bin/sh`) is used.
    pub interactive_shell: Option<String>,
    pub sandbox_allow_commands: Vec<Vec<String>>,
    /// Sandbox presets discovered from sandboxes directories (not part of the main config).
    pub sandboxes: BTreeMap<String, SandboxConfig>,
    pub skills_dir: Option<PathBuf>,
    pub refs: BTreeMap<String, RefRepoConfig>,
    pub projects: BTreeMap<String, ProjectConfig>,
    /// Customizable Podman build settings (`set container_*` / `set containerfiles_dir`).
    pub container_build: AgentBuildConfig,
    /// Path of the user-loaded `devacprc` file (if any).
    pub loaded_config_path: Option<PathBuf>,
    /// Glob `source` directives `(parent_dir, filename_pattern)` encountered during rc parsing.
    pub sourced_globs: Vec<(PathBuf, String)>,
}

pub(crate) const DEFAULT_EDIT_PREVIEW_LINES: usize = 8;
pub(crate) const DEFAULT_SEARCH_PREVIEW_LINES: usize = 6;

impl Default for AppConfig {
    fn default() -> Self {
        let mut cfg = Self::empty_defaults();
        let mut stack = Vec::new();
        #[expect(
            clippy::expect_used,
            reason = "DEFAULT_RC is a checked-in static config kept valid by config tests"
        )]
        eval_rc_str(&mut cfg, DEFAULT_RC, "<default.rc>", None, &mut stack)
            .expect("built-in default.rc must be valid");
        cfg
    }
}

impl AppConfig {
    fn empty_defaults() -> Self {
        Self {
            default_agent: None,
            message_format: MessageFormat::default(),
            plan_banner_mode: PlanBannerMode::default(),
            edit_preview_lines: DEFAULT_EDIT_PREVIEW_LINES,
            search_preview_lines: DEFAULT_SEARCH_PREVIEW_LINES,
            clipboard_command: None,
            show_thoughts: true,
            collapse_tools: false,
            notify_mode: NotifyMode::default(),
            window_title: true,
            mouse: true,
            mcp: McpConfig::default(),
            loop_guard: LoopGuardConfig::default(),
            keymap: KeyMap::default(),
            commands: CommandTable::default(),
            theme: Theme::default(),
            status_bar: StatusBarConfig::default(),
            sessions: SessionsConfig::default(),
            memory: MemoryConfig::default(),
            agents: HashMap::new(),
            default_sandbox: None,
            interactive_shell: None,
            sandbox_allow_commands: Vec::new(),
            sandboxes: BTreeMap::new(),
            skills_dir: None,
            refs: BTreeMap::new(),
            projects: BTreeMap::new(),
            container_build: AgentBuildConfig::default(),
            loaded_config_path: None,
            sourced_globs: Vec::new(),
        }
    }

    /// Load configuration from an explicit `devacprc` path, or from
    /// `/usr/share/devacp/devacprc` followed by `$XDG_CONFIG_HOME/devacp/devacprc`
    /// (falling back to built-in defaults if neither exists).
    pub(crate) fn load(explicit_path: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit_path {
            return Self::from_file(path);
        }
        let mut parsed = Self::default();
        let mut stack = Vec::new();
        let system_path = Path::new("/usr/share/devacp/devacprc");
        if system_path.is_file() {
            eval_rc_file(&mut parsed, system_path, &mut stack)?;
        }
        if let Some(xdg_path) = Self::xdg_config_path()
            && xdg_path.is_file()
        {
            eval_rc_file(&mut parsed, &xdg_path, &mut stack)?;
            parsed.loaded_config_path = Some(xdg_path);
        }
        parsed.validate("<default>")?;
        Ok(parsed)
    }

    pub(crate) fn from_file(path: &Path) -> Result<Self> {
        let mut parsed = Self::default();
        let mut stack = Vec::new();
        eval_rc_file(&mut parsed, path, &mut stack)?;
        parsed.loaded_config_path = Some(path.to_path_buf());
        parsed.validate(&path.display().to_string())?;
        Ok(parsed)
    }

    #[cfg(test)]
    pub(crate) fn from_rc_str(raw: &str, base_dir: Option<&Path>) -> Result<Self> {
        let mut parsed = Self::default();
        let mut stack = Vec::new();
        eval_rc_str(&mut parsed, raw, "<test>", base_dir, &mut stack)?;
        parsed.validate("<test>")?;
        Ok(parsed)
    }

    fn validate(&self, display_path: &str) -> Result<()> {
        self.loop_guard
            .validate()
            .with_context(|| format!("Invalid loop_guard config: {display_path}"))?;
        for name in self.refs.keys() {
            validate_ref_name(name)?;
        }
        if let Some(skills_dir) = self.skills_dir.as_deref() {
            validate_host_bind_path(skills_dir, "skills_dir")?;
        }
        if let Some(img) = self.mcp.isolate_image.as_deref() {
            crate::validate::validate_safe_token(img, "mcp_isolate_image")?;
        }
        if let Some(shell) = self.interactive_shell.as_deref() {
            parse_command_words(shell, "interactive_shell")?;
        }
        validate_sandbox_allow_commands(&self.sandbox_allow_commands, "sandbox_allow_commands")?;
        if let Some(default_sandbox) = self.default_sandbox.as_deref()
            && !self.sandboxes.contains_key(default_sandbox)
        {
            return Err(anyhow!(
                "default_sandbox '{default_sandbox}' does not match any defined sandbox preset"
            ));
        }
        self.container_build
            .validate()
            .with_context(|| format!("Invalid container build config: {display_path}"))?;
        for (name, proj) in &self.projects {
            proj.validate(name, &self.sandboxes)?;
        }
        Ok(())
    }

    pub(crate) fn xdg_config_path() -> Option<PathBuf> {
        xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", "devacprc"])
    }

    #[cfg(test)]
    pub(crate) fn effective_message_format(&self, preset: &AgentPreset) -> MessageFormat {
        preset.message_format.unwrap_or(self.message_format)
    }

    fn missing_agent_error(&self, requested: Option<&str>) -> anyhow::Error {
        let mut available: Vec<&str> = self.agents.keys().map(|s| s.as_str()).collect();
        available.sort_unstable();
        match (requested, available.is_empty()) {
            (Some(name), true) => anyhow!(
                "Unknown agent preset '{name}'. No agent presets configured; run 'devacp', 'devacp agent build <name>', or pass '--agent-cmd <cmd>'"
            ),
            (Some(name), false) => anyhow!(
                "Unknown agent preset '{name}'. Available: {}",
                available.join(", ")
            ),
            (None, true) => anyhow!(
                "No agent presets configured. Run 'devacp' to select/build an agent, 'devacp agent build <name>', or pass '--agent-cmd <cmd>'"
            ),
            (None, false) => anyhow!(
                "No default_agent configured. Pass '--agent <name>' (available: {})",
                available.join(", ")
            ),
        }
    }

    fn parse_ad_hoc_agent(cmd_str: &str) -> Result<(String, AgentPreset)> {
        let parts = split_shell_words(cmd_str)?;
        let (command, args) = parts
            .split_first()
            .ok_or_else(|| anyhow!("--agent-cmd cannot be empty"))?;
        Ok((
            command.clone(),
            AgentPreset::host(command.clone(), args.to_vec()),
        ))
    }

    pub(crate) fn resolve_agent(
        &self,
        agent_name: Option<&str>,
        agent_cmd: Option<&str>,
    ) -> Result<(String, AgentPreset)> {
        if let Some(cmd_str) = agent_cmd {
            return Self::parse_ad_hoc_agent(cmd_str);
        }

        if let Some(name) = agent_name {
            let preset = self
                .agents
                .get(name)
                .cloned()
                .ok_or_else(|| self.missing_agent_error(Some(name)))?;
            return Ok((name.to_string(), preset));
        }

        if let Some(default_name) = self.default_agent.as_deref()
            && let Some(preset) = self.agents.get(default_name).cloned()
        {
            return Ok((default_name.to_string(), preset));
        }

        if self.agents.len() == 1
            && let Some((name, preset)) = self.agents.iter().next()
        {
            return Ok((name.clone(), preset.clone()));
        }

        Err(self.missing_agent_error(self.default_agent.as_deref()))
    }

    pub(crate) fn try_resolve_effective_agent(
        &self,
        cli_agent: Option<&str>,
        cli_agent_cmd: Option<&str>,
        saved_agent: Option<&str>,
        repo: Option<&RepoContext>,
    ) -> Result<Option<(String, AgentPreset)>> {
        if let Some(cmd_str) = cli_agent_cmd {
            return Self::parse_ad_hoc_agent(cmd_str).map(Some);
        }
        if let Some(name) = cli_agent {
            let preset = self
                .agents
                .get(name)
                .cloned()
                .ok_or_else(|| self.missing_agent_error(Some(name)))?;
            return Ok(Some((name.to_string(), preset)));
        }

        let project_agent = repo
            .and_then(|r| self.match_project(r))
            .and_then(|(_, p)| p.default_agent.as_deref());

        for candidate in [saved_agent, project_agent, self.default_agent.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(preset) = self.agents.get(candidate).cloned() {
                return Ok(Some((candidate.to_string(), preset)));
            }
        }

        if self.agents.len() == 1
            && let Some((name, preset)) = self.agents.iter().next()
        {
            return Ok(Some((name.clone(), preset.clone())));
        }

        Ok(None)
    }

    pub(crate) fn match_project(&self, repo: &RepoContext) -> Option<(&str, &ProjectConfig)> {
        match_project_in(&self.projects, repo)
    }

    pub(crate) fn resolve_effective_sandbox(
        &self,
        cli_sandbox: Option<&str>,
        repo: Option<&RepoContext>,
    ) -> Result<Option<(String, Arc<SandboxConfig>)>> {
        resolve_sandbox_for_repo(
            &self.sandboxes,
            &self.projects,
            self.default_sandbox.as_deref(),
            cli_sandbox,
            repo,
        )
    }

    pub(crate) fn resolve_effective_refs(
        &self,
        repo: Option<&RepoContext>,
        cli_refs: &[(String, PathBuf)],
    ) -> Result<RefRepoRegistry> {
        resolve_refs_for_repo(&self.refs, &self.projects, cli_refs, repo)
    }

    pub(crate) fn resolve_effective_skills(
        &self,
        repo: Option<&RepoContext>,
    ) -> Result<SkillRegistry> {
        resolve_skills_for_repo(self.skills_dir.as_deref(), &self.projects, repo)
    }

    pub(crate) fn resolve_effective_agent(
        &self,
        cli_agent: Option<&str>,
        cli_agent_cmd: Option<&str>,
        repo: Option<&RepoContext>,
    ) -> Result<(String, AgentPreset)> {
        match self.try_resolve_effective_agent(cli_agent, cli_agent_cmd, None, repo)? {
            Some(found) => Ok(found),
            None => Err(self.missing_agent_error(self.default_agent.as_deref())),
        }
    }

    pub(crate) fn resolve_effective_mcp_access(
        &self,
        cli_access: Option<McpAccessMode>,
        repo: Option<&RepoContext>,
    ) -> McpAccessMode {
        cli_access
            .or_else(|| {
                repo.and_then(|r| self.match_project(r))
                    .and_then(|(_, p)| p.mcp_access)
            })
            .unwrap_or(self.mcp.access)
    }

    pub(crate) fn resolve_effective_message_format(
        &self,
        repo: Option<&RepoContext>,
    ) -> MessageFormat {
        repo.and_then(|r| self.match_project(r))
            .and_then(|(_, p)| p.message_format)
            .unwrap_or(self.message_format)
    }

    pub(crate) fn resolve_effective_sandbox_allow_commands(
        &self,
        repo: Option<&RepoContext>,
    ) -> Vec<Vec<String>> {
        resolve_sandbox_allow_commands_for_repo(&self.sandbox_allow_commands, &self.projects, repo)
    }
}

/// Merge global `sandbox_allow_commands` prefixes with any matching project
/// profile's entries, deduplicating while preserving order.
pub(crate) fn resolve_sandbox_allow_commands_for_repo(
    base: &[Vec<String>],
    projects: &BTreeMap<String, ProjectConfig>,
    repo: Option<&RepoContext>,
) -> Vec<Vec<String>> {
    let mut merged = Vec::new();
    for entry in base {
        if !merged.contains(entry) {
            merged.push(entry.clone());
        }
    }
    if let Some((_, proj)) = repo.and_then(|r| match_project_in(projects, r)) {
        for entry in &proj.sandbox_allow_commands {
            if !merged.contains(entry) {
                merged.push(entry.clone());
            }
        }
    }
    merged
}

fn normalize_match_path(path: &Path) -> PathBuf {
    let expanded = expand_tilde_path(path);
    std::fs::canonicalize(&expanded).unwrap_or(expanded)
}

/// Match `repo` (exact `repo.root` first, then `repo.common_root` for linked
/// git worktrees) against configured project profiles.
pub(crate) fn match_project_in<'a>(
    projects: &'a BTreeMap<String, ProjectConfig>,
    repo: &RepoContext,
) -> Option<(&'a str, &'a ProjectConfig)> {
    let root_norm = normalize_match_path(&repo.root);
    if let Some((name, cfg)) = projects
        .iter()
        .find(|(_, p)| normalize_match_path(&p.path) == root_norm)
    {
        return Some((name.as_str(), cfg));
    }
    if let Some(common) = repo.common_root.as_deref() {
        let common_norm = normalize_match_path(common);
        if let Some((name, cfg)) = projects
            .iter()
            .find(|(_, p)| normalize_match_path(&p.path) == common_norm)
        {
            return Some((name.as_str(), cfg));
        }
    }
    None
}

/// Resolve the active sandbox preset and apply any matching project's
/// `sandbox_prepare` / `sandbox_shell` / `commit_changes` overrides.
pub(crate) fn resolve_sandbox_for_repo(
    sandboxes: &BTreeMap<String, SandboxConfig>,
    projects: &BTreeMap<String, ProjectConfig>,
    default_sandbox: Option<&str>,
    cli_sandbox: Option<&str>,
    repo: Option<&RepoContext>,
) -> Result<Option<(String, Arc<SandboxConfig>)>> {
    let matched = repo.and_then(|r| match_project_in(projects, r));
    let Some(name) = cli_sandbox
        .or_else(|| matched.and_then(|(_, p)| p.sandbox.as_deref()))
        .or(default_sandbox)
    else {
        return Ok(None);
    };
    let base = sandboxes.get(name).ok_or_else(|| {
        let mut available: Vec<&str> = sandboxes.keys().map(String::as_str).collect();
        available.sort_unstable();
        if available.is_empty() {
            anyhow!(
                "Unknown sandbox '{name}'. No sandbox presets found in the sandboxes directories"
            )
        } else {
            anyhow!(
                "Unknown sandbox '{name}'. Available: {}",
                available.join(", ")
            )
        }
    })?;

    let effective = if let Some((_, proj)) = matched {
        base.with_prepare_overrides(
            name,
            &proj.sandbox_prepare,
            proj.sandbox_shell.as_ref(),
            proj.commit_changes,
            proj.prepare_timeout_sec,
        )?
    } else {
        base.clone()
    };
    Ok(Some((name.to_string(), Arc::new(effective))))
}

/// Build the read-only reference registry merging base `[refs.*]`, any matching
/// project's `refs`, and `--ref` CLI overrides.
pub(crate) fn resolve_refs_for_repo(
    base_refs: &BTreeMap<String, RefRepoConfig>,
    projects: &BTreeMap<String, ProjectConfig>,
    cli_refs: &[(String, PathBuf)],
    repo: Option<&RepoContext>,
) -> Result<RefRepoRegistry> {
    let mut merged = base_refs.clone();
    if let Some((_, proj)) = repo.and_then(|r| match_project_in(projects, r)) {
        for (name, cfg) in &proj.refs {
            merged.insert(name.clone(), cfg.clone());
        }
    }
    RefRepoRegistry::build(&merged, cli_refs)
}

/// Resolve the effective `skills_dir` (project override taking precedence over
/// global config) and discover its validated read-only skills registry.
pub(crate) fn resolve_skills_for_repo(
    base_skills_dir: Option<&Path>,
    projects: &BTreeMap<String, ProjectConfig>,
    repo: Option<&RepoContext>,
) -> Result<SkillRegistry> {
    let effective = repo
        .and_then(|r| match_project_in(projects, r))
        .and_then(|(_, proj)| proj.skills_dir.as_deref())
        .or(base_skills_dir);
    SkillRegistry::discover(effective)
}

/// Check whether `target_path` is matched by any recorded glob `source` directive.
pub(crate) fn globs_match_path(sourced_globs: &[(PathBuf, String)], target_path: &Path) -> bool {
    let Some(file_name) = target_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let target_parent = target_path
        .parent()
        .map(normalize_match_path)
        .unwrap_or_else(|| PathBuf::from("."));
    sourced_globs.iter().any(|(parent, pattern)| {
        normalize_match_path(parent) == target_parent
            && crate::rc::parser::wildcard_match(pattern, file_name)
    })
}

/// Simple shell-like word splitting supporting single/double quotes and backslash escapes.
pub(crate) fn split_shell_words(input: &str) -> Result<Vec<String>> {
    crate::rc::lexer::split_words(input)
}

/// Parse a command string into `(program, args)` while rejecting control characters and empty input.
pub(crate) fn parse_command_words(raw: &str, label: &str) -> Result<(String, Vec<String>)> {
    validate_no_control_chars(raw, label)?;
    let mut words = split_shell_words(raw.trim())?;
    if words.first().is_none_or(String::is_empty) {
        return Err(anyhow!("{label} is empty"));
    }
    let program = words.remove(0);
    validate_no_control_chars(&program, label)?;
    for arg in &words {
        validate_no_control_chars(arg, label)?;
    }
    Ok((program, words))
}

#[cfg(test)]
#[path = "../tests/unit/config.rs"]
mod tests;
