// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sandbox::{
    SandboxConfig, SandboxDriverKind, SandboxShell, validate_prepare_commands,
};
use crate::keybindings::KeyBindings;
use crate::loop_guard::LoopGuardConfig;
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::refs::{RefRepoConfig, RefRepoRegistry, validate_ref_name};
use crate::repo::RepoContext;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::toml_merge::merge_toml_tables;
use crate::util::xdg_path;
use crate::validate::{
    expand_tilde_path, resolve_relative_path, validate_env_map, validate_identifier,
    validate_no_control_chars, validate_safe_token,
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
pub enum MessageFormat {
    #[default]
    Markdown,
    Raw,
}

impl MessageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Raw => "raw",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "raw" | "plain" | "text" => Ok(Self::Raw),
            other => Err(anyhow!(
                "Invalid message format '{other}': expected 'markdown' or 'raw'"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentRuntime {
    #[default]
    Host,
    Podman,
    Ssh,
}

impl AgentRuntime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Podman => "podman",
            Self::Ssh => "ssh",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthDirMount {
    pub path: PathBuf,
    pub read_only: bool,
}

impl AuthDirMount {
    fn validate(&self, agent_name: &str) -> Result<()> {
        let label = format!("auth_dirs entry in agent '{agent_name}'");
        let raw = self
            .path
            .to_str()
            .ok_or_else(|| anyhow!("{label} must be valid UTF-8"))?;
        if raw.trim().is_empty() {
            return Err(anyhow!("{label} cannot be empty"));
        }
        validate_no_control_chars(raw, &label)?;
        if raw.contains(':') || raw.contains(',') {
            return Err(anyhow!(
                "{label} ('{raw}') must not contain ':' or ','"
            ));
        }
        if self.path.is_absolute() {
            return Err(anyhow!(
                "{label} ('{raw}') must be relative to the user's home directory"
            ));
        }

        let mut normal_comps: Vec<&str> = Vec::new();
        for comp in self.path.components() {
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

        const FORBIDDEN_TOP_DIRS: &[&str] =
            &[".ssh", ".gnupg", ".aws", ".kube", ".docker", ".git"];
        if FORBIDDEN_TOP_DIRS.contains(&normal_comps[0])
            || (normal_comps.len() >= 2
                && normal_comps[0] == ".config"
                && normal_comps[1] == "containers")
            || normal_comps.contains(&".git")
        {
            return Err(anyhow!(
                "{label} ('{raw}') points to a forbidden sensitive host directory"
            ));
        }

        Ok(())
    }
}

impl Serialize for AuthDirMount {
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

impl<'de> Deserialize<'de> for AuthDirMount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct AuthDirMountVisitor;

        impl<'de> Visitor<'de> for AuthDirMountVisitor {
            type Value = AuthDirMount;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a relative path string or { path, read_only } table")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(AuthDirMount {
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
                Ok(AuthDirMount { path, read_only })
            }
        }

        deserializer.deserialize_any(AuthDirMountVisitor)
    }
}

/// A single agent preset file discovered from an agents directory. The preset
/// name comes from the `name` field inside the file; the filename is free-form.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPresetFile {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(flatten)]
    pub preset: AgentPreset,
}

/// A single sandbox preset file discovered from a sandboxes directory. The
/// preset name comes from the `name` field inside the file; the filename is
/// free-form.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxPresetFile {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(flatten)]
    pub preset: SandboxConfig,
}

/// Trusted per-repository project profile (`[projects.<name>]` in user
/// `config.toml` or `~/.config/devacp/projects/*.toml`). Allows binding a
/// repository (and its linked git worktrees) to a sandbox, reference trees, and
/// project-specific `sandbox_prepare` setup commands without touching git files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectConfig {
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
    pub sandbox_prepare: Vec<String>,
    #[serde(default)]
    pub sandbox_allow_commands: Vec<Vec<String>>,
    #[serde(default)]
    pub refs: BTreeMap<String, RefRepoConfig>,
}

impl ProjectConfig {
    pub fn validate(&self, name: &str, sandboxes: &BTreeMap<String, SandboxConfig>) -> Result<()> {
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

        if let Some(sname) = self.sandbox.as_deref() {
            let cfg = sandboxes.get(sname).ok_or_else(|| {
                anyhow!("Project '{name}' references unknown sandbox '{sname}'")
            })?;
            if cfg.driver == SandboxDriverKind::Local
                && (!self.sandbox_prepare.is_empty() || self.sandbox_shell.is_some())
            {
                return Err(anyhow!(
                    "Project '{name}' sets sandbox_prepare/sandbox_shell on local sandbox '{sname}' (only podman/ssh allow prepare commands)"
                ));
            }
        }
        Ok(())
    }
}

/// A single project profile file discovered from `~/.config/devacp/projects/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectPresetFile {
    pub name: String,
    #[serde(flatten)]
    pub project: ProjectConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPreset {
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
    pub auth_dirs: Vec<AuthDirMount>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub message_format: Option<MessageFormat>,
}

impl AgentPreset {
    pub fn host(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            description: None,
            runtime: AgentRuntime::Host,
            image: None,
            host: None,
            command: command.into(),
            args,
            login_args: Vec::new(),
            env: HashMap::new(),
            auth_dirs: Vec::new(),
            network: None,
            message_format: None,
        }
    }

    pub fn validate(&self, name: &str) -> Result<()> {
        validate_no_control_chars(&self.command, &format!("command of agent '{name}'"))?;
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
                for dir in &self.auth_dirs {
                    dir.validate(name)?;
                }
            }
            AgentRuntime::Ssh => {
                if self.command.trim().is_empty() {
                    return Err(anyhow!("Agent '{name}' command cannot be empty"));
                }
                if self.image.is_some() || !self.auth_dirs.is_empty() || self.network.is_some() {
                    tracing::warn!(
                        "Agent '{name}' with runtime = \"ssh\" ignores podman fields (image, auth_dirs, network)"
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
                if self.image.is_some()
                    || !self.auth_dirs.is_empty()
                    || self.network.is_some()
                    || self.host.is_some()
                {
                    tracing::warn!(
                        "Agent '{name}' with runtime = \"host\" ignores podman/ssh fields (image, auth_dirs, network, host)"
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum McpTransportMode {
    #[default]
    Auto,
    Http,
    Stdio,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum McpAccessMode {
    #[default]
    #[value(name = "readonly")]
    ReadOnly,
    Edit,
}

impl McpAccessMode {
    pub fn as_short_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "ro",
            Self::Edit => "edit",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpConfig {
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
pub struct MemoryConfig {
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
pub struct SessionsConfig {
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
            max_search_matches: default_max_search_matches(),
            max_tree_entries: default_max_tree_entries(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ClipboardCommand {
    pub fn parse_str(raw: &str) -> Result<Self> {
        let (program, args) = parse_command_words(raw, "Clipboard command")?;
        Ok(Self { program, args })
    }

    pub fn from_parts(mut parts: Vec<String>) -> Result<Self> {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_agent_name")]
    pub default_agent: String,
    #[serde(default)]
    pub message_format: MessageFormat,
    /// Maximum inline diff/content lines rendered for `repo_edit`,
    /// `repo_write_file`, and `repo_apply_patch` (`0` = show all lines).
    #[serde(default = "default_edit_preview_lines")]
    pub edit_preview_lines: usize,
    /// Maximum inline match lines rendered for `repo_search` (`0` = show all matches).
    #[serde(default = "default_search_preview_lines")]
    pub search_preview_lines: usize,
    #[serde(default)]
    pub clipboard_command: Option<ClipboardCommand>,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub loop_guard: LoopGuardConfig,
    #[serde(default)]
    pub keybindings: KeyBindings,
    #[serde(default)]
    pub theme: Theme,
    /// Optional path to a separate `theme.toml` file. Relative paths are
    /// resolved against the directory of the config file that declares it.
    #[serde(default)]
    pub theme_file: Option<PathBuf>,
    #[serde(default)]
    pub status_bar: StatusBarConfig,
    #[serde(default)]
    pub sessions: SessionsConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    /// Agent presets discovered from agents directories (not part of the main config).
    #[serde(skip)]
    pub agents: HashMap<String, AgentPreset>,
    #[serde(default)]
    pub default_sandbox: Option<String>,
    /// Program (absolute path or name) of the shell started by `/shell` in the
    /// TUI and `devacp sandbox shell`. When unset, the guest's `$SHELL`
    /// (falling back to `/bin/sh`) is used.
    #[serde(default)]
    pub interactive_shell: Option<String>,
    #[serde(default)]
    pub sandbox_allow_commands: Vec<Vec<String>>,
    /// Sandbox presets discovered from sandboxes directories (not part of the main config).
    #[serde(skip)]
    pub sandboxes: BTreeMap<String, SandboxConfig>,
    #[serde(default)]
    pub refs: BTreeMap<String, RefRepoConfig>,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectConfig>,
}

pub const DEFAULT_EDIT_PREVIEW_LINES: usize = 8;
pub const DEFAULT_SEARCH_PREVIEW_LINES: usize = 6;

fn default_edit_preview_lines() -> usize {
    DEFAULT_EDIT_PREVIEW_LINES
}

fn default_search_preview_lines() -> usize {
    DEFAULT_SEARCH_PREVIEW_LINES
}

fn default_agent_name() -> String {
    "agy".to_string()
}

/// Discover agent presets from directories in ascending precedence order.
pub fn discover_agent_presets(dirs: &[PathBuf]) -> Result<HashMap<String, AgentPreset>> {
    crate::presets::discover_presets(dirs, "agent", |raw, _path| {
        let mut file: AgentPresetFile = toml::from_str(raw)?;
        file.preset.validate(&file.name)?;
        // Carry the file-level description into the preset so the TUI agent
        // picker can show it.
        file.preset.description = file.description.take();
        Ok((file.name, file.preset))
    })
}

/// Discover sandbox presets from directories in ascending precedence order.
pub fn discover_sandbox_presets(dirs: &[PathBuf]) -> Result<BTreeMap<String, SandboxConfig>> {
    let catalog = crate::presets::discover_presets(dirs, "sandbox", |raw, _path| {
        let mut file: SandboxPresetFile = toml::from_str(raw)?;
        file.preset.validate(&file.name)?;
        // Carry the file-level description into the preset so the TUI sandbox
        // picker can show it.
        file.preset.description = file.description.take();
        Ok((file.name, file.preset))
    })?;
    Ok(catalog.into_iter().collect())
}

/// Discover project profiles from directories in ascending precedence order.
pub fn discover_project_presets(dirs: &[PathBuf]) -> Result<BTreeMap<String, ProjectConfig>> {
    let catalog = crate::presets::discover_presets(dirs, "project", |raw, path| {
        let mut file: ProjectPresetFile = toml::from_str(raw)?;
        let base_dir = path.parent();
        file.project.path = resolve_relative_path(&file.project.path, base_dir);
        for ref_cfg in file.project.refs.values_mut() {
            ref_cfg.path = resolve_relative_path(&ref_cfg.path, base_dir);
        }
        Ok((file.name, file.project))
    })?;
    Ok(catalog.into_iter().collect())
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_agent: default_agent_name(),
            message_format: MessageFormat::default(),
            edit_preview_lines: DEFAULT_EDIT_PREVIEW_LINES,
            search_preview_lines: DEFAULT_SEARCH_PREVIEW_LINES,
            clipboard_command: None,
            mcp: McpConfig::default(),
            loop_guard: LoopGuardConfig::default(),
            keybindings: KeyBindings::default(),
            theme: Theme::default(),
            theme_file: None,
            status_bar: StatusBarConfig::default(),
            sessions: SessionsConfig::default(),
            memory: MemoryConfig::default(),
            agents: HashMap::new(),
            default_sandbox: None,
            interactive_shell: None,
            sandbox_allow_commands: Vec::new(),
            sandboxes: BTreeMap::new(),
            refs: BTreeMap::new(),
            projects: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// Load configuration from explicit path, or layer global XDG config with
    /// project `.devacp.toml` / `devacp.toml` in CWD. Agent presets are
    /// discovered separately via [`discover_agent_presets`].
    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        Self::load_for_repo(explicit_path, None)
    }

    /// Load configuration from explicit path, or layer global XDG config with
    /// project `.devacp.toml` and `devacp.toml` in `repo_dir` (or CWD if `None`).
    pub fn load_for_repo(explicit_path: Option<&Path>, repo_dir: Option<&Path>) -> Result<Self> {
        Self::load_config_layers(explicit_path, repo_dir)
    }

    /// Load the main config layers and attach discovered agent, sandbox, and
    /// project presets. `agents_dir` / `sandboxes_dir` / `projects_dir` (from CLI
    /// flags or `DEVACP_CONFIG_*` env vars) are appended to the standard search
    /// paths with the highest precedence.
    pub fn load_with_presets(
        explicit_path: Option<&Path>,
        repo_dir: Option<&Path>,
        agents_dir: Option<&Path>,
        sandboxes_dir: Option<&Path>,
        projects_dir: Option<&Path>,
    ) -> Result<Self> {
        let mut cfg = Self::load_config_layers(explicit_path, repo_dir)?;

        let mut agent_dirs = crate::presets::default_preset_dirs("agents");
        if let Some(dir) = agents_dir {
            agent_dirs.push(dir.to_path_buf());
        }
        cfg.agents = discover_agent_presets(&agent_dirs)?;

        let mut sandbox_dirs = crate::presets::default_preset_dirs("sandboxes");
        if let Some(dir) = sandboxes_dir {
            sandbox_dirs.push(dir.to_path_buf());
        }
        cfg.sandboxes = discover_sandbox_presets(&sandbox_dirs)?;

        let mut project_dirs = crate::presets::default_preset_dirs("projects");
        if let Some(dir) = projects_dir {
            project_dirs.push(dir.to_path_buf());
        }
        let discovered_projects = discover_project_presets(&project_dirs)?;
        cfg.projects.extend(discovered_projects);

        if let Some(default_sandbox) = cfg.default_sandbox.as_deref()
            && !cfg.sandboxes.contains_key(default_sandbox)
        {
            return Err(anyhow!(
                "default_sandbox '{default_sandbox}' does not match any discovered sandbox preset"
            ));
        }
        for (name, proj) in &cfg.projects {
            proj.validate(name, &cfg.sandboxes)?;
        }
        Ok(cfg)
    }

    fn load_config_layers(explicit_path: Option<&Path>, repo_dir: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit_path {
            return Self::from_file(path);
        }

        let mut layers: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(xdg_path) = Self::xdg_config_path()
            && xdg_path.is_file()
        {
            layers.push((xdg_path, false));
        }

        let project_dir = match repo_dir {
            Some(p) if p.is_file() => p.parent().unwrap_or(p),
            Some(p) => p,
            None => Path::new("."),
        };
        for name in [".devacp.toml", "devacp.toml"] {
            let candidate = project_dir.join(name);
            if candidate.is_file() {
                layers.push((candidate, true));
            }
        }

        let layer_refs: Vec<(&Path, bool)> = layers
            .iter()
            .map(|(p, repo_local)| (p.as_path(), *repo_local))
            .collect();
        Self::load_with_layers_tagged(&layer_refs)
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        Self::load_with_layers(&[path])
    }

    /// Load and merge configuration files in ascending precedence order.
    pub fn load_with_layers(paths: &[&Path]) -> Result<Self> {
        let tagged: Vec<(&Path, bool)> = paths.iter().map(|p| (*p, false)).collect();
        Self::load_with_layers_tagged(&tagged)
    }

    fn load_with_layers_tagged(paths: &[(&Path, bool)]) -> Result<Self> {
        if paths.is_empty() {
            return Ok(Self::default());
        }

        let mut merged = toml::Table::new();
        for (path, is_repo_local) in paths {
            let mut table = {
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Failed to read config file: {}", path.display()))?;
                toml::from_str::<toml::Table>(&raw)
                    .with_context(|| format!("Failed to parse TOML config: {}", path.display()))?
            };
            if *is_repo_local && table.contains_key("projects") {
                return Err(anyhow!(
                    "Repo-local config '{}' cannot define [projects]; move project bindings and sandbox_prepare to ~/.config/devacp/config.toml or ~/.config/devacp/projects/*.toml",
                    path.display()
                ));
            }
            if *is_repo_local && table.contains_key("sandbox_allow_commands") {
                return Err(anyhow!(
                    "Repo-local config '{}' cannot define sandbox_allow_commands; move allowlists to ~/.config/devacp/config.toml or ~/.config/devacp/projects/*.toml",
                    path.display()
                ));
            }
            resolve_layer_paths(&mut table, path.parent());
            merge_toml_tables(&mut merged, table);
        }

        let mut parsed: AppConfig = toml::Value::Table(merged)
            .try_into()
            .with_context(|| {
                let last = paths
                    .last()
                    .map(|(p, _)| p.display().to_string())
                    .unwrap_or_default();
                format!("Failed to decode merged TOML config ({last})")
            })?;
        let display_path = paths
            .last()
            .map(|(p, _)| p.display().to_string())
            .unwrap_or_default();
        parsed
            .keybindings
            .validate()
            .with_context(|| format!("Invalid keybindings in config: {display_path}"))?;
        parsed
            .loop_guard
            .validate()
            .with_context(|| format!("Invalid loop_guard config: {display_path}"))?;

        for name in parsed.refs.keys() {
            validate_ref_name(name)?;
        }
        if let Some(shell) = parsed.interactive_shell.as_deref() {
            parse_command_words(shell, "interactive_shell")?;
        }
        validate_sandbox_allow_commands(&parsed.sandbox_allow_commands, "sandbox_allow_commands")?;
        let plain_paths: Vec<&Path> = paths.iter().map(|(p, _)| *p).collect();
        Self::apply_theme_file(&mut parsed, &plain_paths)?;
        Ok(parsed)
    }

    /// Resolve and apply the theme file: explicit `theme_file` first, then
    /// auto-discovery next to the config layers (highest precedence first) or
    /// in the XDG config directory.
    fn apply_theme_file(parsed: &mut AppConfig, config_paths: &[&Path]) -> Result<()> {
        let last_base_dir = config_paths.last().and_then(|p| p.parent());

        if let Some(theme_file) = parsed.theme_file.as_ref() {
            let resolved = resolve_relative_path(theme_file, last_base_dir);
            let raw = std::fs::read_to_string(&resolved).with_context(|| {
                format!("Failed to read theme file: {}", resolved.display())
            })?;
            let theme: Theme = toml::from_str(&raw)
                .with_context(|| format!("Failed to parse theme file: {}", resolved.display()))?;
            parsed.theme = theme;
            return Ok(());
        }

        // Auto-discovery: theme.toml next to config layers (highest precedence first), then XDG.
        let mut candidates: Vec<PathBuf> = config_paths
            .iter()
            .rev()
            .filter_map(|p| p.parent().map(|dir| dir.join("theme.toml")))
            .collect();
        if let Some(xdg) = Self::xdg_theme_path() {
            candidates.push(xdg);
        }
        for candidate in candidates {
            if !candidate.is_file() {
                continue;
            }
            let raw = std::fs::read_to_string(&candidate)
                .with_context(|| format!("Failed to read theme file: {}", candidate.display()))?;
            let theme: Theme = toml::from_str(&raw)
                .with_context(|| format!("Failed to parse theme file: {}", candidate.display()))?;
            parsed.theme = theme;
            return Ok(());
        }

        Ok(())
    }

    fn xdg_config_path() -> Option<PathBuf> {
        xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", "config.toml"])
    }

    fn xdg_theme_path() -> Option<PathBuf> {
        xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", "theme.toml"])
    }

    #[cfg(test)]
    pub fn effective_message_format(&self, preset: &AgentPreset) -> MessageFormat {
        preset.message_format.unwrap_or(self.message_format)
    }

    pub fn resolve_agent(
        &self,
        agent_name: Option<&str>,
        agent_cmd: Option<&str>,
    ) -> Result<(String, AgentPreset)> {
        if let Some(cmd_str) = agent_cmd {
            let parts = split_shell_words(cmd_str)?;
            let (command, args) = parts
                .split_first()
                .ok_or_else(|| anyhow!("--agent-cmd cannot be empty"))?;
            return Ok((
                command.clone(),
                AgentPreset::host(command.clone(), args.to_vec()),
            ));
        }

        let name = agent_name.unwrap_or(&self.default_agent);
        let preset = self.agents.get(name).cloned().ok_or_else(|| {
            let mut available: Vec<&str> = self.agents.keys().map(|s| s.as_str()).collect();
            available.sort_unstable();
            if available.is_empty() {
                anyhow!(
                    "Unknown agent preset '{name}'. No agent presets found in the agents directories"
                )
            } else {
                anyhow!(
                    "Unknown agent preset '{}'. Available: {}",
                    name,
                    available.join(", ")
                )
            }
        })?;
        Ok((name.to_string(), preset))
    }

    #[cfg(test)]
    pub fn resolve_sandbox(&self, cli_sandbox: Option<&str>) -> Result<Option<(String, Arc<SandboxConfig>)>> {
        resolve_sandbox_for_repo(
            &self.sandboxes,
            &self.projects,
            self.default_sandbox.as_deref(),
            cli_sandbox,
            None,
        )
    }

    pub fn match_project(&self, repo: &RepoContext) -> Option<(&str, &ProjectConfig)> {
        match_project_in(&self.projects, repo)
    }

    pub fn resolve_effective_sandbox(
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

    pub fn resolve_effective_refs(
        &self,
        repo: Option<&RepoContext>,
        cli_refs: &[(String, PathBuf)],
    ) -> Result<RefRepoRegistry> {
        resolve_refs_for_repo(&self.refs, &self.projects, cli_refs, repo)
    }

    pub fn resolve_effective_agent(
        &self,
        cli_agent: Option<&str>,
        cli_agent_cmd: Option<&str>,
        repo: Option<&RepoContext>,
    ) -> Result<(String, AgentPreset)> {
        let project_agent = repo
            .and_then(|r| self.match_project(r))
            .and_then(|(_, p)| p.default_agent.as_deref());
        self.resolve_agent(cli_agent.or(project_agent), cli_agent_cmd)
    }

    pub fn resolve_effective_mcp_access(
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

    pub fn resolve_effective_message_format(&self, repo: Option<&RepoContext>) -> MessageFormat {
        repo.and_then(|r| self.match_project(r))
            .and_then(|(_, p)| p.message_format)
            .unwrap_or(self.message_format)
    }

    pub fn resolve_effective_sandbox_allow_commands(
        &self,
        repo: Option<&RepoContext>,
    ) -> Vec<Vec<String>> {
        resolve_sandbox_allow_commands_for_repo(&self.sandbox_allow_commands, &self.projects, repo)
    }
}

/// Merge global `sandbox_allow_commands` prefixes with any matching project
/// profile's entries, deduplicating while preserving order.
pub fn resolve_sandbox_allow_commands_for_repo(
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
pub fn match_project_in<'a>(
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
pub fn resolve_sandbox_for_repo(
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
            anyhow!("Unknown sandbox '{name}'. No sandbox presets found in the sandboxes directories")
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
pub fn resolve_refs_for_repo(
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

fn resolve_table_path_field(table: &mut toml::Table, field: &str, base_dir: Option<&Path>) {
    if let Some(toml::Value::String(raw)) = table.get_mut(field)
        && !raw.trim().is_empty()
    {
        let resolved = resolve_relative_path(Path::new(raw.as_str()), base_dir);
        *raw = resolved.to_string_lossy().into_owned();
    }
}

/// Resolve layer-local relative paths in a parsed TOML config table before merging
/// it with other layers.
fn resolve_layer_paths(table: &mut toml::Table, base_dir: Option<&Path>) {
    resolve_table_path_field(table, "theme_file", base_dir);

    if let Some(toml::Value::Table(refs_tbl)) = table.get_mut("refs") {
        for (_, entry) in refs_tbl.iter_mut() {
            if let toml::Value::Table(ref_tbl) = entry {
                resolve_table_path_field(ref_tbl, "path", base_dir);
            }
        }
    }

    if let Some(toml::Value::Table(projs_tbl)) = table.get_mut("projects") {
        for (_, entry) in projs_tbl.iter_mut() {
            if let toml::Value::Table(proj_tbl) = entry {
                resolve_table_path_field(proj_tbl, "path", base_dir);
                if let Some(toml::Value::Table(prefs_tbl)) = proj_tbl.get_mut("refs") {
                    for (_, rentry) in prefs_tbl.iter_mut() {
                        if let toml::Value::Table(rtbl) = rentry {
                            resolve_table_path_field(rtbl, "path", base_dir);
                        }
                    }
                }
            }
        }
    }
}

/// Simple shell-like word splitting supporting single/double quotes and backslash escapes.
pub fn split_shell_words(input: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escape {
            current.push(ch);
            escape = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escape = true,
                _ => current.push(ch),
            }
            has_token = true;
            continue;
        }

        match ch {
            '\\' => {
                escape = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    words.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }

    if escape || in_single || in_double {
        return Err(anyhow!("Unterminated quote or escape in command string"));
    }
    if has_token {
        words.push(current);
    }
    Ok(words)
}

/// Parse a command string into `(program, args)` while rejecting control characters and empty input.
pub fn parse_command_words(raw: &str, label: &str) -> Result<(String, Vec<String>)> {
    validate_no_control_chars(raw, label)?;
    let mut words = split_shell_words(raw.trim())?;
    if words.is_empty() || words[0].is_empty() {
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
