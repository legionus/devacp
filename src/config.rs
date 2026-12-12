// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sandbox::SandboxConfig;
use crate::keybindings::KeyBindings;
use crate::refs::{RefRepoConfig, validate_ref_name};
use crate::status_bar::StatusBarConfig;
use crate::theme::Theme;
use crate::toml_merge::merge_toml_tables;
use crate::util::xdg_path;
use crate::validate::{
    resolve_relative_path, validate_env_map, validate_identifier, validate_no_control_chars,
    validate_safe_token,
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentRuntime {
    #[default]
    Host,
    Podman,
    Ssh,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPreset {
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
            runtime: AgentRuntime::Host,
            image: None,
            host: None,
            command: command.into(),
            args,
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
                    return Err(anyhow!(
                        "Agent '{name}' with runtime = \"ssh\" cannot set podman fields"
                    ));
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
                    return Err(anyhow!(
                        "Agent '{name}' sets podman/ssh fields without runtime = \"podman\" or \"ssh\""
                    ));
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
    #[serde(default)]
    pub clipboard_command: Option<ClipboardCommand>,
    #[serde(default)]
    pub mcp: McpConfig,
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
    #[serde(default)]
    pub sandboxes: BTreeMap<String, SandboxConfig>,
    #[serde(default)]
    pub refs: BTreeMap<String, RefRepoConfig>,
}

fn default_agent_name() -> String {
    "agy".to_string()
}

/// Discover agent presets from directories in ascending precedence order.
/// Later directories replace presets with the same `name` wholesale (no field
/// merging). Duplicate `name=` within a single directory is an error, as are
/// unreadable or unparseable preset files.
pub fn discover_agent_presets(dirs: &[PathBuf]) -> Result<HashMap<String, AgentPreset>> {
    let mut catalog = HashMap::new();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("Failed to read agents directory: {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        entries.sort();

        let mut seen: HashMap<String, PathBuf> = HashMap::new();
        for path in entries {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read agent preset file: {}", path.display()))?;
            let file: AgentPresetFile = toml::from_str(&raw).with_context(|| {
                format!("Failed to parse agent preset file: {}", path.display())
            })?;
            validate_identifier(&file.name, &format!("agent preset name in {}", path.display()))?;
            if let Some(prev) = seen.insert(file.name.clone(), path.clone()) {
                return Err(anyhow!(
                    "Duplicate agent preset name '{}' in {} (also declared in {})",
                    file.name,
                    dir.display(),
                    prev.display()
                ));
            }
            file.preset.validate(&file.name)?;
            catalog.insert(file.name, file.preset);
        }
    }
    Ok(catalog)
}

/// Standard agents-directory search path in ascending precedence:
/// system `/usr/share/devacp/agents`, user `~/.config/devacp/agents`.
pub fn default_agent_preset_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/usr/share/devacp/agents")];
    if let Some(user) = xdg_path("XDG_CONFIG_HOME", &[".config"], &["devacp", "agents"]) {
        dirs.push(user);
    }
    dirs
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_agent: default_agent_name(),
            message_format: MessageFormat::default(),
            clipboard_command: None,
            mcp: McpConfig::default(),
            keybindings: KeyBindings::default(),
            theme: Theme::default(),
            theme_file: None,
            status_bar: StatusBarConfig::default(),
            sessions: SessionsConfig::default(),
            memory: MemoryConfig::default(),
            agents: HashMap::new(),
            default_sandbox: None,
            sandboxes: BTreeMap::new(),
            refs: BTreeMap::new(),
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

    /// Load the main config layers and attach discovered agent presets.
    /// `agents_dir` (from `--agents-dir` or `DEVACP_CONFIG_AGENTS_DIR`) is
    /// appended to the standard search path with the highest precedence.
    pub fn load_with_agents(
        explicit_path: Option<&Path>,
        repo_dir: Option<&Path>,
        agents_dir: Option<&Path>,
    ) -> Result<Self> {
        let mut cfg = Self::load_config_layers(explicit_path, repo_dir)?;
        let mut dirs = default_agent_preset_dirs();
        if let Some(dir) = agents_dir {
            dirs.push(dir.to_path_buf());
        }
        cfg.agents = discover_agent_presets(&dirs)?;
        Ok(cfg)
    }

    fn load_config_layers(explicit_path: Option<&Path>, repo_dir: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit_path {
            return Self::from_file(path);
        }

        let mut layers: Vec<PathBuf> = Vec::new();
        if let Some(xdg_path) = Self::xdg_config_path()
            && xdg_path.is_file()
        {
            layers.push(xdg_path);
        }

        let project_dir = match repo_dir {
            Some(p) if p.is_file() => p.parent().unwrap_or(p),
            Some(p) => p,
            None => Path::new("."),
        };
        for name in [".devacp.toml", "devacp.toml"] {
            let candidate = project_dir.join(name);
            if candidate.is_file() {
                layers.push(candidate);
            }
        }

        let layer_refs: Vec<&Path> = layers.iter().map(PathBuf::as_path).collect();
        Self::load_with_layers(&layer_refs)
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        Self::load_with_layers(&[path])
    }

    /// Load and merge configuration files in ascending precedence order.
    pub fn load_with_layers(paths: &[&Path]) -> Result<Self> {
        if paths.is_empty() {
            return Ok(Self::default());
        }

        let mut merged = toml::Table::new();
        for path in paths {
            let mut table = {
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Failed to read config file: {}", path.display()))?;
                toml::from_str::<toml::Table>(&raw)
                    .with_context(|| format!("Failed to parse TOML config: {}", path.display()))?
            };
            resolve_layer_paths(&mut table, path.parent());
            merge_toml_tables(&mut merged, table);
        }

        let mut parsed: AppConfig = toml::Value::Table(merged)
            .try_into()
            .with_context(|| {
                let last = paths.last().map(|p| p.display().to_string()).unwrap_or_default();
                format!("Failed to decode merged TOML config ({last})")
            })?;
        let display_path = paths.last().map(|p| p.display().to_string()).unwrap_or_default();
        parsed
            .keybindings
            .validate()
            .with_context(|| format!("Invalid keybindings in config: {display_path}"))?;

        for (name, sandbox_cfg) in &parsed.sandboxes {
            sandbox_cfg.validate(name)?;
        }
        if let Some(default_sandbox) = parsed.default_sandbox.as_deref()
            && !parsed.sandboxes.contains_key(default_sandbox)
        {
            return Err(anyhow!(
                "default_sandbox '{default_sandbox}' does not match any [sandboxes.<name>] entry"
            ));
        }
        for name in parsed.refs.keys() {
            validate_ref_name(name)?;
        }
        Self::apply_theme_file(&mut parsed, paths)?;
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

    pub fn resolve_sandbox(&self, cli_sandbox: Option<&str>) -> Result<Option<(String, Arc<SandboxConfig>)>> {
        let Some(name) = cli_sandbox.or(self.default_sandbox.as_deref()) else {
            return Ok(None);
        };
        let cfg = self.sandboxes.get(name).cloned().ok_or_else(|| {
            let mut available: Vec<&str> = self.sandboxes.keys().map(String::as_str).collect();
            available.sort_unstable();
            if available.is_empty() {
                anyhow!("Unknown sandbox '{name}'. No [sandboxes.*] are configured")
            } else {
                anyhow!(
                    "Unknown sandbox '{name}'. Available: {}",
                    available.join(", ")
                )
            }
        })?;
        Ok(Some((name.to_string(), Arc::new(cfg))))
    }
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

    if let Some(toml::Value::Table(sandboxes_tbl)) = table.get_mut("sandboxes") {
        for (_, entry) in sandboxes_tbl.iter_mut() {
            if let toml::Value::Table(sandbox_tbl) = entry {
                resolve_table_path_field(sandbox_tbl, "build_dir", base_dir);
                if let Some(toml::Value::Array(caches)) = sandbox_tbl.get_mut("cache_dirs") {
                    for cache in caches.iter_mut() {
                        if let toml::Value::Table(cache_tbl) = cache {
                            resolve_table_path_field(cache_tbl, "host", base_dir);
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
