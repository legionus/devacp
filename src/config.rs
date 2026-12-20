// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sandbox::{
    SandboxConfig, SandboxDriverKind, SandboxShell, validate_prepare_commands,
};
use crate::keybindings::KeyMap;
use crate::loop_guard::LoopGuardConfig;
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::commands::SlashCommandTable;
use crate::rc::parser::{eval_rc_file, eval_rc_str};
use crate::rc::DEFAULT_RC;
use crate::refs::{RefRepoConfig, RefRepoRegistry, validate_ref_name};
use crate::repo::RepoContext;
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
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

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub default_agent: String,
    pub message_format: MessageFormat,
    /// Maximum inline diff/content lines rendered for `repo_edit`,
    /// `repo_write_file`, and `repo_apply_patch` (`0` = show all lines).
    pub edit_preview_lines: usize,
    /// Maximum inline match lines rendered for `repo_search` (`0` = show all matches).
    pub search_preview_lines: usize,
    pub clipboard_command: Option<ClipboardCommand>,
    pub show_thoughts: bool,
    pub mcp: McpConfig,
    pub loop_guard: LoopGuardConfig,
    pub keymap: KeyMap,
    pub slash_commands: SlashCommandTable,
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
    pub refs: BTreeMap<String, RefRepoConfig>,
    pub projects: BTreeMap<String, ProjectConfig>,
}

pub const DEFAULT_EDIT_PREVIEW_LINES: usize = 8;
pub const DEFAULT_SEARCH_PREVIEW_LINES: usize = 6;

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
        let mut cfg = Self::empty_defaults();
        let mut stack = Vec::new();
        eval_rc_str(&mut cfg, DEFAULT_RC, "<default.rc>", None, &mut stack)
            .expect("built-in default.rc must be valid");
        cfg
    }
}

impl AppConfig {
    fn empty_defaults() -> Self {
        Self {
            default_agent: default_agent_name(),
            message_format: MessageFormat::default(),
            edit_preview_lines: DEFAULT_EDIT_PREVIEW_LINES,
            search_preview_lines: DEFAULT_SEARCH_PREVIEW_LINES,
            clipboard_command: None,
            show_thoughts: true,
            mcp: McpConfig::default(),
            loop_guard: LoopGuardConfig::default(),
            keymap: KeyMap::default(),
            slash_commands: SlashCommandTable::default(),
            theme: Theme::default(),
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

    /// Load configuration from an explicit path, or from the user XDG `devacprc`
    /// file (falling back to built-in defaults if absent). Repo-local config
    /// files and legacy `config.toml` are never loaded.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit_path {
            return Self::from_file(path);
        }
        if let Some(xdg_path) = Self::xdg_config_path()
            && xdg_path.is_file()
        {
            return Self::from_file(&xdg_path);
        }
        Ok(Self::default())
    }

    /// Load the main config and attach discovered agent, sandbox, and project
    /// presets. `agents_dir` / `sandboxes_dir` / `projects_dir` (from CLI flags
    /// or `DEVACP_CONFIG_*` env vars) are appended to the standard search paths
    /// with the highest precedence.
    pub fn load_with_presets(
        explicit_path: Option<&Path>,
        agents_dir: Option<&Path>,
        sandboxes_dir: Option<&Path>,
        projects_dir: Option<&Path>,
    ) -> Result<Self> {
        let cfg = Self::load(explicit_path)?;

        let mut agent_dirs = crate::presets::default_preset_dirs("agents");
        if let Some(dir) = agents_dir {
            agent_dirs.push(dir.to_path_buf());
        }
        let mut sandbox_dirs = crate::presets::default_preset_dirs("sandboxes");
        if let Some(dir) = sandboxes_dir {
            sandbox_dirs.push(dir.to_path_buf());
        }
        let mut project_dirs = crate::presets::default_preset_dirs("projects");
        if let Some(dir) = projects_dir {
            project_dirs.push(dir.to_path_buf());
        }
        Self::attach_presets(cfg, &agent_dirs, &sandbox_dirs, &project_dirs)
    }

    #[cfg(test)]
    pub fn load_isolated_with_presets(
        explicit_path: Option<&Path>,
        agents_dir: Option<&Path>,
        sandboxes_dir: Option<&Path>,
        projects_dir: Option<&Path>,
    ) -> Result<Self> {
        let cfg = match explicit_path {
            Some(path) => Self::from_file(path)?,
            None => Self::default(),
        };
        let agent_dirs: Vec<PathBuf> = agents_dir.map(Path::to_path_buf).into_iter().collect();
        let sandbox_dirs: Vec<PathBuf> = sandboxes_dir.map(Path::to_path_buf).into_iter().collect();
        let project_dirs: Vec<PathBuf> = projects_dir.map(Path::to_path_buf).into_iter().collect();
        Self::attach_presets(cfg, &agent_dirs, &sandbox_dirs, &project_dirs)
    }

    fn attach_presets(
        mut cfg: Self,
        agent_dirs: &[PathBuf],
        sandbox_dirs: &[PathBuf],
        project_dirs: &[PathBuf],
    ) -> Result<Self> {
        cfg.agents = discover_agent_presets(agent_dirs)?;
        cfg.sandboxes = discover_sandbox_presets(sandbox_dirs)?;
        let discovered_projects = discover_project_presets(project_dirs)?;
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

    pub fn from_file(path: &Path) -> Result<Self> {
        let mut parsed = Self::default();
        let mut stack = Vec::new();
        eval_rc_file(&mut parsed, path, &mut stack)?;
        parsed.validate(&path.display().to_string())?;
        Ok(parsed)
    }

    #[cfg(test)]
    pub fn from_rc_str(raw: &str, base_dir: Option<&Path>) -> Result<Self> {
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
        if let Some(shell) = self.interactive_shell.as_deref() {
            parse_command_words(shell, "interactive_shell")?;
        }
        validate_sandbox_allow_commands(&self.sandbox_allow_commands, "sandbox_allow_commands")?;
        Ok(())
    }

    fn xdg_config_path() -> Option<PathBuf> {
        xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", "devacprc"])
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

/// Simple shell-like word splitting supporting single/double quotes and backslash escapes.
pub fn split_shell_words(input: &str) -> Result<Vec<String>> {
    crate::rc::lexer::split_words(input)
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
